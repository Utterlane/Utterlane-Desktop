//! Best-effort local captions on the source frame clock. Only the capture writer publishes recognized text, after a successful journal commit. This worker never owns the recorder or opens a microphone.

use crate::transcription::EngineSelection;
use local_asr::{AsrError, Cancellation, CrispAsr, DecodeProgress, RecordingPriority};
use std::{
    io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};
use utterlane_audio_input::InputFormat;

const WORDLESS_WINDOW: &str = "Engine returned no text for this window.";
const QUIET_PEAK: u16 = 256;
const DEFAULT_QUIET_JOIN_MS: u16 = 250;
const SHORT_QUIET_JOIN_MS: u16 = 150;
/// Bound the live-proven quiet seams carried into the Stop proof. Exceeding it disables local seam repair and keeps the existing conservative path.
pub(super) const MAX_SAFE_SEAMS: usize = 1024;

mod final_decode;
pub(crate) mod final_stream;
mod owned_live;
mod owned_seam;
mod owned_windows;
mod normalization;
mod preprocessing;
pub(crate) use owned_live::OwnedLive;
pub(crate) use final_decode::RepairWindow;
pub use final_decode::StoppedLiveCoverage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivePhase {
    /// Checking the selected executable and local GGUF, independently of microphone readiness.
    Preparing,
    /// Accepting windows. The CLI loads weights for each recognition call; this does not claim a model is resident.
    Ready,
    Recognizing,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSegment {
    pub start_frame: u64,
    pub end_frame: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRange {
    pub start_frame: u64,
    pub end_frame: u64,
    pub reason: &'static str,
}

#[derive(Debug, Clone)]
pub struct LiveStatus {
    pub phase: LivePhase,
    /// True until the owned decoder exits. The capture finalizer joins it after native device release.
    pub worker_running: bool,
    pub latest: Option<LiveSegment>,
    /// Replaceable preview of the current window. Only `latest` and its coverage were committed.
    pub tentative: Option<LiveSegment>,
    pub committed_segments: u64,
    pub captured_frames: u64,
    /// Source sample rate of the first accepted block. Zero until capture reports a format.
    pub sample_rate: u32,
    /// Total covered frames, not the end of the latest segment: windows may have been skipped between commits.
    pub committed_frames: u64,
    /// Smoothed wall-clock inference cost per input frame, excluding idle time and tentative drafts.
    pub decode_seconds_per_frame: Option<f64>,
    pub skipped_frames: u64,
    /// Includes the current partial window, backlog, active inference and results not yet committed.
    pub pending_frames: u64,
    pub last_skipped: Option<SkippedRange>,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
struct SafeSeams {
    frames: Vec<u64>,
    overflow: bool,
}

const MAX_WINDOW_RECEIPTS: usize = 4096;

#[derive(Debug, Default)]
struct ReceiptLedger {
    receipts: Vec<final_decode::WindowCommitReceipt>,
    overflow: bool,
}

#[derive(Clone, Debug)]
pub struct LiveMonitor(Arc<MonitorState>);

#[derive(Clone, Copy, Debug)]
pub struct FinishingEstimate {
    pub work: DecodeProgress,
    pub remaining: Duration,
    pub full_decode: Duration,
}

#[derive(Debug)]
struct MonitorState {
    status: Mutex<LiveStatus>,
    draft_seconds_per_frame: Mutex<Option<f64>>,
    selection: Option<EngineSelection>,
    recording_priority: Option<RecordingPriority>,
    preview_enabled: AtomicBool,
    last_commit_quiet: AtomicBool,
    /// Once a committed join crosses continuous speech, keep only the prefix preceding that join.
    unsafe_join: AtomicBool,
    quiet_prefix: std::sync::atomic::AtomicU64,
    /// Independently quiet live joins proven on the original PCM. Bounded; overflow forces the full-source fallback.
    safe_seams: Mutex<SafeSeams>,
    timestamp_owned: AtomicBool,
    timestamp_eof: AtomicBool,
    timestamp_cancel: Mutex<Option<Cancellation>>,
    timed_inputs: Mutex<Option<crate::transcription::SpeechInputs>>,
    /// Bounded local-only join and safe-seam counters for diagnostics.
    join_diagnostics: Mutex<crate::finalization::LiveJoinDiagnostics>,
    /// Set when the timed worker could not supply trusted timestamps.
    timing_unavailable: AtomicBool,
    /// Forward per-window commit contracts, bounded in count.
    window_receipts: Mutex<ReceiptLedger>,
    /// Frozen boundary-ownership choice for this take.
    join_mode: Mutex<crate::settings::LiveJoinMode>,
}

impl LiveMonitor {
    fn new(selection: Option<&EngineSelection>) -> Self {
        Self::with_recording_priority(selection, None)
    }

    fn for_recording(selection: &EngineSelection) -> Self {
        Self::with_recording_priority(Some(selection), Some(RecordingPriority::default()))
    }

    fn with_recording_priority(
        selection: Option<&EngineSelection>,
        recording_priority: Option<RecordingPriority>,
    ) -> Self {
        Self(Arc::new(MonitorState {
            selection: selection.cloned(),
            recording_priority,
            preview_enabled: AtomicBool::new(false),
            last_commit_quiet: AtomicBool::new(true),
            unsafe_join: AtomicBool::new(false),
            quiet_prefix: Default::default(),
            safe_seams: Mutex::new(SafeSeams::default()),
            timestamp_owned: AtomicBool::new(false),
            timestamp_eof: AtomicBool::new(false),
            timestamp_cancel: Mutex::new(None),
            timed_inputs: Mutex::new(None),
            join_diagnostics: Mutex::new(crate::finalization::LiveJoinDiagnostics::default()),
            timing_unavailable: AtomicBool::new(false),
            window_receipts: Mutex::new(ReceiptLedger::default()),
            join_mode: Mutex::new(crate::settings::LiveJoinMode::DesktopBoundarySafe),
            draft_seconds_per_frame: Mutex::new(None),
            status: Mutex::new(LiveStatus {
                phase: LivePhase::Preparing,
                worker_running: true,
                latest: None,
                tentative: None,
                committed_segments: 0,
                captured_frames: 0,
                sample_rate: 0,
                committed_frames: 0,
                decode_seconds_per_frame: None,
                skipped_frames: 0,
                pending_frames: 0,
                last_skipped: None,
                error: None,
            }),
        }))
    }

    pub(crate) fn input_closed(&self) {
        if let Some(priority) = &self.0.recording_priority {
            priority.input_closed();
        }
    }

    fn state(&self) -> MutexGuard<'_, LiveStatus> {
        self.0.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn follows_saved_audio(&self) -> bool {
        self.0.timestamp_owned.load(Ordering::Relaxed)
    }

    pub fn cancel_saved_audio_drain(&self) {
        if let Some(cancel) = self.0.timestamp_cancel.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            cancel.cancel();
        }
    }

    /// Safe to retain after Stop. The lock covers only counters and the latest caption, never audio I/O or inference.
    pub fn snapshot(&self) -> LiveStatus {
        let mut snapshot = self.state().clone();
        snapshot.pending_frames =
            snapshot.captured_frames - snapshot.committed_frames - snapshot.skipped_frames;
        snapshot
    }

    pub fn stop_estimate(&self) -> Option<(DecodeProgress, Duration)> {
        let status = self.state();
        let completed = self.reusable_frames(&status)?;
        let total = status.captured_frames;
        let remaining = Duration::try_from_secs_f64(
            status.decode_seconds_per_frame? * (total - completed) as f64
        ).ok()?;
        Some((DecodeProgress { completed, total }, remaining))
    }

    /// Keep a live inference rate even if the estimates must account for redoing work. A draft can measure speed but cannot attest to saved text coverage.
    pub fn finishing_estimate(&self, reuse_live: bool) -> Option<FinishingEstimate> {
        let status = self.state();
        let total = status.captured_frames;
        let rate = status.decode_seconds_per_frame.or_else(|| {
            *self.0.draft_seconds_per_frame.lock().unwrap_or_else(|e| e.into_inner())
        })?;
        if total == 0 { return None; }
        let completed = if reuse_live { self.reusable_frames(&status).unwrap_or(0) } else { 0 };
        Some(FinishingEstimate {
            work: DecodeProgress { completed, total },
            remaining: Duration::try_from_secs_f64(rate * (total - completed) as f64).ok()?,
            full_decode: Duration::try_from_secs_f64(rate * total as f64).ok()?,
        })
    }

    pub fn speech_context(&self, requested_full_decode: bool) -> crate::finalization::LiveSpeechContext {
        let status = self.state();
        let seconds_per_frame = status.decode_seconds_per_frame.or_else(|| {
            *self.0.draft_seconds_per_frame.lock().unwrap_or_else(|e| e.into_inner())
        });
        let measured_audio_per_wall = seconds_per_frame
            .filter(|cost| cost.is_finite() && *cost > 0.0 && status.sample_rate > 0)
            .map(|cost| 1.0 / (cost * f64::from(status.sample_rate)));
        crate::finalization::LiveSpeechContext {
            requested_full_decode,
            had_live_result: status.latest.is_some() || status.tentative.is_some(),
            unsafe_join: self.0.unsafe_join.load(Ordering::Relaxed),
            worker_or_timing_failure: status.error.is_some()
                || self.0.timing_unavailable.load(Ordering::Relaxed),
            measured_audio_per_wall,
            join_diagnostics: self.diagnostics(),
        }
    }

    pub(crate) fn set_join_mode(&self, mode: crate::settings::LiveJoinMode) {
        *self.0.join_mode.lock().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    pub(crate) fn join_mode(&self) -> crate::settings::LiveJoinMode {
        *self.0.join_mode.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Local-only numeric snapshot; never includes transcript, audio or path data.
    pub fn diagnostics(&self) -> crate::finalization::LiveJoinDiagnostics {
        *self.0.join_diagnostics.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update_diagnostics(&self, update: impl FnOnce(&mut crate::finalization::LiveJoinDiagnostics)) {
        update(&mut self.0.join_diagnostics.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn record_join_attempt(&self) {
        self.update_diagnostics(|diagnostics| {
            diagnostics.join_attempts = diagnostics.join_attempts.saturating_add(1);
        });
    }

    fn record_join_conflict(&self, cause: owned_seam::JoinConflictCause) {
        use owned_seam::JoinConflictCause;
        self.update_diagnostics(|diagnostics| {
            diagnostics.join_conflicts = diagnostics.join_conflicts.saturating_add(1);
            match cause {
                JoinConflictCause::NoSharedWord => {
                    diagnostics.join_conflict_no_shared =
                        diagnostics.join_conflict_no_shared.saturating_add(1);
                }
                JoinConflictCause::AmbiguousRepeat => {
                    diagnostics.join_conflict_ambiguous_repeat = diagnostics
                        .join_conflict_ambiguous_repeat
                        .saturating_add(1);
                }
            }
        });
    }

    fn record_safe_seam_candidate(&self) {
        self.update_diagnostics(|diagnostics| {
            diagnostics.safe_seam_candidates = diagnostics.safe_seam_candidates.saturating_add(1);
        });
    }

    fn record_safe_seam_rejection(&self, reason: owned_seam::SafeSeamRejection) {
        use owned_seam::SafeSeamRejection;
        self.update_diagnostics(|diagnostics| match reason {
            SafeSeamRejection::Timing => {
                diagnostics.safe_seam_rejected_timing =
                    diagnostics.safe_seam_rejected_timing.saturating_add(1);
            }
            SafeSeamRejection::Pcm => {
                diagnostics.safe_seam_rejected_pcm =
                    diagnostics.safe_seam_rejected_pcm.saturating_add(1);
            }
            SafeSeamRejection::Words => {
                diagnostics.safe_seam_rejected_words =
                    diagnostics.safe_seam_rejected_words.saturating_add(1);
            }
        });
    }

    fn record_safe_seam_recorded(&self) {
        self.update_diagnostics(|diagnostics| {
            diagnostics.safe_seams_recorded = diagnostics.safe_seams_recorded.saturating_add(1);
        });
    }

    pub(super) fn note_timing_unavailable(&self) {
        self.0.timing_unavailable.store(true, Ordering::Relaxed);
    }

    fn record_window_receipt(&self, receipt: final_decode::WindowCommitReceipt) {
        let mut ledger = self
            .0
            .window_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if ledger.overflow {
            return;
        }
        if ledger.receipts.len() == MAX_WINDOW_RECEIPTS {
            ledger.overflow = true;
            return;
        }
        ledger.receipts.push(receipt);
    }

    fn window_receipts(&self) -> Option<Vec<final_decode::WindowCommitReceipt>> {
        let ledger = self
            .0
            .window_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (!ledger.overflow).then(|| ledger.receipts.clone())
    }

    /// Sum reusable receipt-owned frames under the ledger lock without cloning
    /// the full receipt list on each estimate update.
    fn reusable_receipt_frames(&self) -> Option<u64> {
        let ledger = self
            .0
            .window_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if ledger.overflow || ledger.receipts.is_empty() {
            return None;
        }
        ledger
            .receipts
            .iter()
            .try_fold(0u64, |total, receipt| {
                receipt
                    .end_frame
                    .checked_sub(receipt.start_frame)
                    .and_then(|frames| total.checked_add(frames))
            })
            .filter(|&frames| frames > 0)
    }

    fn record_safe_seam(&self, frame: u64) -> bool {
        let mut seams = self.0.safe_seams.lock().unwrap_or_else(|e| e.into_inner());
        if seams.overflow || frame == 0 || seams.frames.last().is_some_and(|last| frame <= *last) {
            return false;
        }
        if seams.frames.len() == MAX_SAFE_SEAMS {
            seams.overflow = true;
            drop(seams);
            self.update_diagnostics(|diagnostics| diagnostics.safe_seam_ledger_overflow = true);
            return false;
        }
        seams.frames.push(frame);
        drop(seams);
        self.record_safe_seam_recorded();
        true
    }

    fn safe_seams(&self) -> Option<Vec<u64>> {
        let seams = self.0.safe_seams.lock().unwrap_or_else(|e| e.into_inner());
        // Overflow retains the first bounded seam set. Keeping a useful prefix
        // of quiet seams is safer than discarding the whole ledger; later gaps
        // still have to pass normal journal and guard validation.
        Some(seams.frames.clone())
    }

    fn reusable_frames(&self, status: &LiveStatus) -> Option<u64> {
        let completed = status.committed_frames;
        let total = status.captured_frames;
        if completed == 0 || total < completed || status.error.is_some() {
            return None;
        }
        if self.0.timestamp_owned.load(Ordering::Relaxed) {
            // Sealed per-window commit receipts are reusable outside any local
            // unresolved span, even after a join conflict or skipped gap.
            if let Some(reusable) = self.reusable_receipt_frames()
                && reusable <= total
            {
                return Some(reusable);
            }
            let unsafe_join = self.0.unsafe_join.load(Ordering::Relaxed);
            let no_gaps = status.skipped_frames == 0 && !unsafe_join;
            if no_gaps && completed == total {
                return Some(completed);
            }
            // Without receipts, a partial or sparse timed take is reusable only
            // up to a proven independently quiet boundary; covered-frame sums
            // across skipped gaps or a disputed join are not a reusable prefix.
            let safe = self.0.quiet_prefix.load(Ordering::Relaxed);
            return (safe > 0 && safe <= completed).then_some(safe);
        }
        if completed == total && !self.0.unsafe_join.load(Ordering::Relaxed)
            && status.latest.as_ref().is_some_and(|segment| segment.end_frame == completed)
        {
            return Some(completed);
        }
        let safe = self.0.quiet_prefix.load(Ordering::Relaxed);
        (safe > 0).then_some(safe)
    }

    fn measure_draft(&self, frames: u64, elapsed: Duration) {
        let mut rate = self.0.draft_seconds_per_frame.lock().unwrap_or_else(|e| e.into_inner());
        Self::update_rate(&mut rate, frames, elapsed);
    }

    fn measure_decode(&self, frames: u64, elapsed: Duration) {
        Self::update_rate(&mut self.state().decode_seconds_per_frame, frames, elapsed);
    }

    fn update_rate(rate: &mut Option<f64>, frames: u64, elapsed: Duration) {
        if frames == 0 || elapsed.is_zero() {
            return;
        }
        let sample = elapsed.as_secs_f64() / frames as f64;
        *rate = Some(rate.map_or(sample, |prior| prior * 0.8 + sample * 0.2));
    }

    pub(crate) fn has_wordless_decode(&self) -> bool {
        let status = self.state();
        status.phase == LivePhase::Ready
            && status.last_skipped.as_ref().is_some_and(|skip| {
                skip.reason == WORDLESS_WINDOW
                    && status.latest.as_ref().is_none_or(|caption| skip.end_frame > caption.end_frame)
            })
    }

    fn stage(&self, next: LivePhase) -> bool {
        let mut s = self.state();
        if matches!(s.phase, LivePhase::Failed | LivePhase::Stopped) {
            return false;
        }
        s.phase = next;
        true
    }

    fn fail(&self, error: String) {
        let mut s = self.state();
        if !matches!(s.phase, LivePhase::Stopped | LivePhase::Failed) {
            s.error = Some(error);
            s.phase = LivePhase::Failed;
        }
    }

    fn skip(&self, start: u64, end: u64, reason: &'static str) {
        let mut s = self.state();
        s.skipped_frames += end - start;
        s.last_skipped = Some(SkippedRange {
            start_frame: start,
            end_frame: end,
            reason,
        });
    }

    fn settle(&self, stopped: bool) {
        let mut s = self.state();
        if stopped {
            s.phase = LivePhase::Stopped;
        }
        let last_end = s.latest.as_ref().map_or(0, |caption| caption.end_frame);
        if last_end < s.captured_frames && s.skipped_frames < s.captured_frames - s.committed_frames
        {
            s.last_skipped = Some(SkippedRange {
                start_frame: last_end,
                end_frame: s.captured_frames,
                reason: if stopped {
                    "Capture ended before remaining captions were committed."
                } else {
                    "Live recognition is unavailable."
                },
            });
        }
        s.skipped_frames = s.captured_frames - s.committed_frames;
    }
}

struct Window {
    format: InputFormat,
    start: u64,
    end: u64,
    pcm: Vec<i16>,
    preview: bool,
}

enum Outcome {
    Recognized(LiveSegment, bool),
    Skipped(u64, u64, &'static str),
    Preview(Option<LiveSegment>),
}

pub(crate) struct Live {
    pub(crate) monitor: LiveMonitor,
    sender: Option<SyncSender<Window>>,
    results: Option<Receiver<Outcome>>,
    cancellation: Cancellation,
    worker: Option<thread::JoinHandle<()>>,
    partial: Vec<i16>,
    quiet_frames: usize,
    has_signal: bool,
    draft: Arc<Mutex<Option<Window>>>,
    preview_pending: bool,
    previewed_frames: usize,
    submitted_end: u64,
}

impl Live {
    pub(crate) fn start(selection: EngineSelection) -> Self {
        let monitor = LiveMonitor::new(Some(&selection));
        Self::start_with_monitor(selection, monitor, Cancellation::default(), None)
    }

    pub(crate) fn start_recording(selection: EngineSelection) -> Self {
        let monitor = LiveMonitor::for_recording(&selection);
        Self::start_with_monitor(selection, monitor, Cancellation::default(), None)
    }

    fn start_with_monitor(
        selection: EngineSelection,
        monitor: LiveMonitor,
        cancellation: Cancellation,
        prepared: Option<CrispAsr>,
    ) -> Self {
        // Shorter windows arrive more often. Cover brief CPU stalls without retaining an unbounded queue.
        let (sender, work) = mpsc::sync_channel(3);
        let (send_result, results) = mpsc::sync_channel(2);
        let observer = monitor.clone();
        let draft = Arc::new(Mutex::new(None));
        let worker_draft = Arc::clone(&draft);
        let decoder = cancellation.clone();
        // Even probing the selected CLI is asynchronous. Failure to start this optional worker never vetoes the recording.
        let worker = thread::Builder::new()
            .name("utterlane-live-asr".into())
            .spawn(move || {
                struct Exited<'a>(&'a LiveMonitor);
                impl Drop for Exited<'_> {
                    fn drop(&mut self) {
                        self.0.state().worker_running = false;
                    }
                }
                let _exited = Exited(&observer);
                // Keep the channels alive until the specific error is published; a concurrent drain must not replace it with a generic disconnection.
                if let Err(e) = recognize(selection, &work, &worker_draft, &send_result, &observer, &decoder, prepared)
                    && decoder.check().is_ok()
                {
                    observer.fail(e.to_string());
                }
            });
        let worker = worker
            .map_err(|e| {
                monitor.fail(format!("Start live recognition worker: {e}"));
                monitor.state().worker_running = false;
            })
            .ok();
        Self {
            monitor,
            sender: Some(sender),
            results: Some(results),
            cancellation,
            worker,
            partial: Vec::new(),
            quiet_frames: 0,
            has_signal: false,
            draft,
            preview_pending: false,
            previewed_frames: 0,
            submitted_end: 0,
        }
    }

    /// Called only after all supplied frames have been journaled. Neither feeding windows nor observing results waits for model work.
    pub(crate) fn offer(&mut self, format: InputFormat, end: u64, pcm: &[i16]) {
        let mut status = self.monitor.state();
        status.captured_frames = end;
        status.sample_rate = format.sample_rate;
        drop(status);
        if self.sender.is_none() {
            self.monitor.settle(false);
            return;
        }
        let channels = usize::from(format.channels);
        let hz = format.sample_rate as usize;
        // Require enough speech context before cutting. Always bound duration and bytes.
        let hard_cap = hz.saturating_mul(12).min(1_048_576 / channels).max(1);
        let min_frames = hz.saturating_mul(3);
        let silence = hz.saturating_mul(usize::from(SHORT_QUIET_JOIN_MS)).div_ceil(1000).max(1);
        let start_of_block = end - (pcm.len() / channels) as u64;
        let mut copied = 0;
        let mut frames = self.partial.len() / channels;
        for (i, frame) in pcm.chunks_exact(channels).enumerate() {
            frames += 1;
            let peak = frame.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            self.has_signal |= peak != 0;
            self.quiet_frames = if peak <= QUIET_PEAK {
                self.quiet_frames + 1
            } else {
                0
            };
            if frames >= hard_cap || (frames >= min_frames && self.quiet_frames >= silence) {
                let frame_end = start_of_block + i as u64 + 1;
                let boundary = (i + 1) * channels;
                self.partial.extend_from_slice(&pcm[copied..boundary]);
                copied = boundary;
                let start = frame_end - frames as u64;
                if self.has_signal {
                    let window = Window {
                        format,
                        start,
                        end: frame_end,
                        pcm: std::mem::take(&mut self.partial),
                        preview: false,
                    };
                    // A draft has a separate replaceable slot and cannot consume the durable queue.
                    if self.draft.lock().unwrap_or_else(|e| e.into_inner()).take().is_some() {
                        self.preview_pending = false;
                    }
                    match self.sender.as_ref().unwrap().try_send(window) {
                        Ok(()) => self.submitted_end = frame_end,
                        Err(e) => {
                            let (window, why) = match e {
                            TrySendError::Full(w) => (
                                w,
                                "Live recognition backlog full; saved audio remains available.",
                            ),
                            TrySendError::Disconnected(w) => {
                                (w, "Live recognition worker unavailable.")
                            }
                            };
                            self.partial = window.pcm;
                            self.monitor.skip(start, frame_end, why);
                        }
                    }
                } else {
                    self.monitor.skip(
                        start,
                        frame_end,
                        "Digital silence; window was not submitted.",
                    );
                }
                self.partial.clear();
                self.quiet_frames = 0;
                self.has_signal = false;
                self.previewed_frames = 0;
                frames = 0;
            }
        }
        self.partial.extend_from_slice(&pcm[copied..]);
        // Draft cadence is independent of durable cuts.
        let draft_interval = hz.saturating_mul(3);
        if self.monitor.0.preview_enabled.load(Ordering::Relaxed)
            && draft_interval > 0 && !self.preview_pending && self.has_signal
            && frames.saturating_sub(self.previewed_frames) >= draft_interval
            // Near the hard cut, save the decoder for the impending durable window rather than run two nearly identical passes.
            && frames.saturating_add(hz.saturating_mul(2)) < hard_cap
        {
            self.previewed_frames = frames;
            // A bounded tail keeps repeated tentative decoding inexpensive; the committed request still sees the whole window.
            let context = frames.min(hz.saturating_mul(4));
            let first_sample = self.partial.len() - context * channels;
            let preview = Window {
                format,
                start: end - context as u64,
                end,
                pcm: self.partial[first_sample..].to_vec(),
                preview: true,
            };
            *self.draft.lock().unwrap_or_else(|e| e.into_inner()) = Some(preview);
            self.preview_pending = true;
        }
    }

    pub(crate) fn drain(&mut self, mut commit: impl FnMut(&LiveSegment) -> io::Result<()>) {
        if self.sender.is_none() {
            return;
        }
        loop {
            match self.results.as_ref().unwrap().try_recv() {
                Ok(Outcome::Recognized(segment, ends_quietly)) => {
                    if let Err(e) = commit(&segment) {
                        self.monitor
                            .fail(format!("Could not commit live text to the journal: {e}"));
                        self.disable();
                        break;
                    }
                    let mut s = self.monitor.state();
                    if !self.monitor.0.last_commit_quiet.swap(ends_quietly, Ordering::Relaxed) {
                        self.monitor.0.unsafe_join.store(true, Ordering::Relaxed);
                    }
                    if ends_quietly && segment.start_frame == s.committed_frames
                        && !self.monitor.0.unsafe_join.load(Ordering::Relaxed)
                    {
                        self.monitor.0.quiet_prefix.store(segment.end_frame, Ordering::Relaxed);
                    }
                    s.committed_segments += 1;
                    s.committed_frames += segment.end_frame - segment.start_frame;
                    if s.tentative.as_ref().is_some_and(|preview| preview.end_frame <= segment.end_frame) {
                        s.tentative = None;
                    }
                    s.latest = Some(segment);
                }
                Ok(Outcome::Preview(preview)) => {
                    self.preview_pending = false;
                    if let Some(preview) = preview {
                        let mut state = self.monitor.state();
                        if state.latest.as_ref().is_none_or(|saved| saved.end_frame < preview.end_frame) {
                            state.tentative = Some(preview);
                        }
                    }
                }
                Ok(Outcome::Skipped(start, end, why)) => self.monitor.skip(start, end, why),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.cancellation.check().is_ok() {
                        self.monitor.fail("Live recognition worker exited.".into());
                    }
                    self.disable();
                    break;
                }
            }
        }
    }

    pub(crate) fn can_drain_live_prefix(&self) -> bool {
        if self.sender.is_none() || !self.monitor.0.preview_enabled.load(Ordering::Relaxed) {
            return false;
        }
        let status = self.monitor.state();
        status.skipped_frames == 0
            && !self.monitor.0.unsafe_join.load(Ordering::Relaxed)
            && status.worker_running
            && status.error.is_none()
            && status.committed_frames < self.submitted_end
    }

    fn disable(&mut self) {
        self.sender = None;
        self.cancellation.cancel();
        self.results.take();
        self.partial.clear();
        self.monitor.settle(false);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.monitor.settle(true);
        // A decoder can be blocked waiting for a window, sending a finished caption, writing PCM, or waiting on the native process. Release each before joining.
        self.sender.take();
        self.results.take();
        self.cancellation.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn recognize(
    selection: EngineSelection,
    windows: &Receiver<Window>,
    drafts: &Mutex<Option<Window>>,
    results: &SyncSender<Outcome>,
    monitor: &LiveMonitor,
    cancellation: &Cancellation,
    prepared: Option<CrispAsr>,
) -> Result<(), AsrError> {
    if cancellation.check().is_err() {
        return Ok(());
    }
    let engine = match prepared {
        Some(engine) => engine,
        None => {
            let engine = CrispAsr::new_with_cancellation(&selection.executable, &selection.model, cancellation.clone())?
                .with_resources(selection.resources.threads, selection.resources.processors);
            match selection.language {
                Some(language) => engine.with_language(&language)?,
                None => engine,
            }
        }
    }
    .for_recording(monitor.0.recording_priority.clone());
    let resident = engine.has_resident_session();
    monitor.0.preview_enabled.store(resident, Ordering::Relaxed);
    if !monitor.stage(LivePhase::Ready) {
        return Ok(());
    }
    loop {
        // Wait for durable work first. The timeout is only the maximum delay before checking the optional single draft slot.
        let window = match windows.recv_timeout(Duration::from_millis(20)) {
            Ok(window) => window,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let Some(draft) = drafts.lock().unwrap_or_else(|e| e.into_inner()).take() else { continue };
                draft
            }
        };
        if !monitor.stage(LivePhase::Recognizing) {
            break;
        }
        let started = Instant::now();
        let decoded = if window.preview {
            engine.draft_pcm16(&window.pcm, window.format.sample_rate, window.format.channels)
        } else {
            engine.transcribe_pcm16(&window.pcm, window.format.sample_rate, window.format.channels)
        };
        if decoded.is_ok() || matches!(decoded, Err(AsrError::NoTranscript)) {
            if window.preview {
                monitor.measure_draft(window.end - window.start, started.elapsed());
            } else {
                monitor.measure_decode(window.end - window.start, started.elapsed());
            }
        }
        let segment = |text| LiveSegment { start_frame: window.start, end_frame: window.end, text };
        let outcome = if window.preview {
            Outcome::Preview(decoded.ok().map(segment))
        } else {
            match decoded {
                Ok(text) => {
                    let samples = (u64::from(window.format.sample_rate) * u64::from(SHORT_QUIET_JOIN_MS))
                        .div_ceil(1000) as usize;
                    let samples = samples
                        .saturating_mul(usize::from(window.format.channels));
                    let quiet = window.pcm.len().checked_sub(samples).is_some_and(|start| {
                        window.pcm[start..].iter().all(|sample| sample.unsigned_abs() <= QUIET_PEAK)
                    });
                    Outcome::Recognized(segment(text), quiet)
                }
                Err(AsrError::NoTranscript) => Outcome::Skipped(window.start, window.end, WORDLESS_WINDOW),
                Err(AsrError::Io("Start live speech CLI", e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    Outcome::Skipped(window.start, window.end, "Another live inference is still running.")
                }
                Err(e) => return Err(e),
            }
        };
        if results.send(outcome).is_err() || !monitor.stage(LivePhase::Ready) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_untimed_recognition_cuts_at_the_validated_short_pause() {
        let format = InputFormat { sample_rate: 1000, channels: 1 };
        let (sender, windows) = mpsc::sync_channel(3);
        let (_reply, results) = mpsc::sync_channel(2);
        let mut live = Live {
            monitor: LiveMonitor::new(None),
            sender: Some(sender),
            results: Some(results),
            cancellation: Cancellation::default(),
            worker: None,
            partial: Vec::new(),
            quiet_frames: 0,
            has_signal: false,
            draft: Arc::new(Mutex::new(None)),
            preview_pending: false,
            previewed_frames: 0,
            submitted_end: 0,
        };
        live.offer(format, 3000, &[900; 3000]);
        live.offer(format, 3150, &[0; 150]);
        let window = windows.try_recv().expect("the ordinary fallback must use the short pause");
        assert_eq!((window.start, window.end), (0, 3150));
    }

    #[test]
    fn a_measured_draft_can_estimate_a_full_pass_without_claiming_completed_work() {
        let monitor = LiveMonitor::new(None);
        monitor.state().captured_frames = 80;
        monitor.measure_draft(32, Duration::from_secs(2));
        let estimate = monitor.finishing_estimate(true).unwrap();
        assert_eq!(estimate.work, DecodeProgress { completed: 0, total: 80 });
        assert_eq!(estimate.remaining, Duration::from_secs(5));
        assert_eq!(estimate.full_decode, Duration::from_secs(5));
    }

    #[test]
    fn first_replay_eta_normalizes_live_decode_throughput_by_sample_rate() {
        use crate::finalization::{SavedSpeechPass, SpeechPassKind, SpeechPassProgress};
        for (sample_rate, frames) in [(16_000u32, 16_000u64), (48_000u32, 48_000u64)] {
            let (sender, _windows) = mpsc::sync_channel(1);
            let (_reply, results) = mpsc::sync_channel(2);
            let monitor = LiveMonitor::new(None);
            let mut live = Live {
                monitor: monitor.clone(),
                sender: Some(sender),
                results: Some(results),
                cancellation: Cancellation::default(),
                worker: None,
                partial: Vec::new(),
                quiet_frames: 0,
                has_signal: false,
                draft: Arc::new(Mutex::new(None)),
                preview_pending: false,
                previewed_frames: 0,
                submitted_end: 0,
            };
            // Exercise the production capture format handoff, then record one real-time second
            // of decoder input (all frames included) completing in 0.5 s of wall time.
            live.offer(InputFormat { sample_rate, channels: 1 }, 1, &[1_000]);
            monitor.measure_decode(frames, Duration::from_millis(500));
            let context = monitor.speech_context(false);
            let measured = context
                .measured_audio_per_wall
                .expect("a measured live decode supplies the replay ETA seed");
            assert!(
                (measured - 2.0).abs() < 1e-9,
                "sample_rate {sample_rate} produced {measured} audio-seconds per wall-second"
            );
            let pass = SpeechPassProgress::new(SavedSpeechPass {
                kind: SpeechPassKind::UnsafeJoin,
                frames,
                sample_rate,
                measured_audio_per_wall: Some(measured),
                reused_suffix_frames: 0,
            });
            let projection = pass.projection();
            assert_eq!(projection.kind, SpeechPassKind::UnsafeJoin);
            assert_eq!(projection.fraction, 0.0);
            let remaining = projection
                .remaining
                .expect("the first replay pass has a measured ETA before its first sample");
            assert!(
                (remaining.as_secs_f64() - 0.5).abs() < 1e-9,
                "sample_rate {sample_rate} expected 0.5 s remaining, got {remaining:?}"
            );
        }
    }

    #[test]
    fn fallback_drafts_do_not_commit_or_replace_the_original_pcm_window() {
        let (tx, windows) = mpsc::sync_channel(1);
        let (reply, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(None);
        monitor.0.preview_enabled.store(true, Ordering::Relaxed);
        let mut live = Live {
            monitor: monitor.clone(),
            sender: Some(tx),
            results: Some(results),
            cancellation: Cancellation::default(),
            worker: None,
            partial: Vec::new(),
            quiet_frames: 0,
            has_signal: false,
            draft: Arc::new(Mutex::new(None)),
            preview_pending: false,
            previewed_frames: 0,
            submitted_end: 0,
        };
        let format = InputFormat { sample_rate: 10, channels: 1 };
        live.offer(format, 29, &[1_000; 29]);
        assert!(windows.try_recv().is_err());
        assert!(live.draft.lock().unwrap().is_none());
        live.offer(format, 30, &[1_000]);
        assert!(windows.try_recv().is_err());
        let draft = live.draft.lock().unwrap().take().unwrap();
        assert!(draft.preview);
        assert_eq!((draft.start, draft.end, draft.pcm.len()), (0, 30, 30));
        reply.send(Outcome::Preview(Some(LiveSegment {
            start_frame: 0, end_frame: 30, text: "Draft words".into(),
        }))).unwrap();
        live.drain(|_| panic!("draft captions are never persisted"));
        let state = monitor.snapshot();
        assert_eq!(state.tentative.unwrap().text, "Draft words");
        assert_eq!((state.committed_frames, state.pending_frames), (0, 30));
        live.offer(format, 32, &[0; 2]);
        let commit = windows.try_recv().unwrap();
        assert!(!commit.preview);
        assert_eq!(&commit.pcm[..30], &[1_000; 30]);
        assert_eq!(&commit.pcm[30..], &[0; 2]);
        live.offer(format, 33, &[1_000]);
        assert!(live.can_drain_live_prefix(), "an audible tail does not make the queued prefix obsolete");
    }

    #[test]
    fn stalled_consumer_skips_only_live_work_and_never_joins_on_drop() {
        // Keep the worker's input channel full. No recognizer, real or simulated, supplies a transcript in this test.
        let (tx, rx) = mpsc::sync_channel(1);
        let (_replies, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(None);
        let mut live = Live {
            monitor: monitor.clone(),
            sender: Some(tx),
            results: Some(results),
            cancellation: Cancellation::default(),
            worker: None,
            partial: Vec::new(),
            quiet_frames: 0,
            has_signal: false,
            draft: Arc::new(Mutex::new(None)),
            preview_pending: false,
            previewed_frames: 0,
            submitted_end: 0,
        };
        let format = InputFormat {
            sample_rate: 10,
            channels: 2,
        };
        let pcm = vec![1000i16; 725 * 2];
        live.offer(format, 725, &pcm);
        let snapshot = monitor.snapshot();
        assert_eq!(
            (snapshot.pending_frames, snapshot.skipped_frames),
            (125, 600)
        );
        let last = snapshot.last_skipped.unwrap();
        assert_eq!((last.start_frame, last.end_frame), (600, 720));
        // A ready queue must not gate closure or report any uncommitted text.
        drop(live);
        let stopped = monitor.snapshot();
        assert_eq!(stopped.phase, LivePhase::Stopped);
        assert_eq!((stopped.pending_frames, stopped.skipped_frames), (0, 725));
        assert!(stopped.latest.is_none());
        let only = rx.try_recv().unwrap();
        assert_eq!((only.start, only.end), (0, 120));
        assert_eq!(only.pcm, &pcm[..240]);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn safe_seam_ledger_overflow_retains_the_first_bounded_seam_set() {
        let monitor = LiveMonitor::new(None);
        for index in 1..=(MAX_SAFE_SEAMS as u64 + 25) {
            monitor.record_safe_seam(index * 10);
        }
        let retained = monitor
            .safe_seams()
            .expect("overflow keeps the useful bounded seam set instead of discarding all");
        assert_eq!(retained.len(), MAX_SAFE_SEAMS);
        assert_eq!(retained.first(), Some(&10));
        assert_eq!(retained.last(), Some(&(MAX_SAFE_SEAMS as u64 * 10)));
        let diagnostics = monitor.diagnostics();
        assert!(diagnostics.safe_seam_ledger_overflow);
        assert_eq!(diagnostics.safe_seams_recorded, MAX_SAFE_SEAMS as u64);
    }

    #[test]
    fn sparse_timed_commits_are_not_reported_as_reusable_without_a_proven_prefix() {
        let monitor = LiveMonitor::new(None);
        monitor.0.timestamp_owned.store(true, Ordering::Relaxed);
        monitor.measure_decode(100, Duration::from_secs(1));
        {
            let mut status = monitor.state();
            status.sample_rate = 100;
            status.captured_frames = 1_000;
            status.committed_frames = 700;
            status.skipped_frames = 300;
            status.committed_segments = 2;
        }
        let estimate = monitor
            .finishing_estimate(true)
            .expect("the live rate still estimates the remaining work");
        assert_eq!(
            estimate.work.completed, 0,
            "sparse covered-frame sums are not a reusable prefix without a proof"
        );
        assert_eq!(estimate.work.total, 1_000);
        assert_eq!(estimate.remaining, Duration::from_secs(10));
        assert_eq!(monitor.stop_estimate().map(|(work, _)| work.completed), None);

        // Once an earlier contiguous quiet boundary was proven, only that
        // absolute prefix is reusable; the sparse suffix after the gap is not.
        monitor.0.quiet_prefix.store(300, Ordering::Relaxed);
        assert_eq!(
            monitor.finishing_estimate(true).unwrap().work.completed,
            300
        );
        assert_eq!(monitor.stop_estimate().unwrap().0.completed, 300);

        // An unsafe join with the same covered-frame sum never becomes reusable.
        monitor.0.unsafe_join.store(true, Ordering::Relaxed);
        monitor.0.quiet_prefix.store(0, Ordering::Relaxed);
        assert_eq!(monitor.finishing_estimate(true).unwrap().work.completed, 0);
    }

    #[test]
    fn incomplete_timed_prefix_without_a_quiet_boundary_is_not_reusable() {
        let monitor = LiveMonitor::new(None);
        monitor.0.timestamp_owned.store(true, Ordering::Relaxed);
        monitor.measure_decode(100, Duration::from_secs(1));
        {
            let mut status = monitor.state();
            status.sample_rate = 100;
            status.captured_frames = 1_000;
            status.committed_frames = 600;
            status.committed_segments = 1;
        }
        assert_eq!(
            monitor.finishing_estimate(true).unwrap().work.completed,
            0,
            "a partial timed prefix without an independently quiet boundary is not reusable yet"
        );
        monitor.0.timestamp_eof.store(true, Ordering::Relaxed);
        monitor.0.quiet_prefix.store(600, Ordering::Relaxed);
        assert_eq!(
            monitor.finishing_estimate(true).unwrap().work.completed,
            600
        );
    }

    #[test]
    fn a_committed_nonquiet_join_cannot_seed_a_tail_only_estimate() {
        let (sender, _windows) = mpsc::sync_channel(1);
        let (reply, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(None);
        let mut live = Live {
            monitor: monitor.clone(),
            sender: Some(sender),
            results: Some(results),
            cancellation: Cancellation::default(),
            worker: None,
            partial: Vec::new(),
            quiet_frames: 0,
            has_signal: false,
            draft: Arc::new(Mutex::new(None)),
            preview_pending: false,
            previewed_frames: 0,
            submitted_end: 20,
        };
        monitor.state().captured_frames = 10;
        monitor.measure_decode(20, Duration::from_secs(2));
        reply.send(Outcome::Recognized(LiveSegment {
            start_frame: 0, end_frame: 10, text: "First".into(),
        }, false)).unwrap();
        live.drain(|_| Ok(()));
        assert!(monitor.stop_estimate().is_some());

        monitor.state().captured_frames = 25;
        assert!(monitor.stop_estimate().is_none());
        reply.send(Outcome::Recognized(LiveSegment {
            start_frame: 10, end_frame: 20, text: "Second".into(),
        }, true)).unwrap();
        live.drain(|_| Ok(()));
        assert!(monitor.stop_estimate().is_none());
    }
}
