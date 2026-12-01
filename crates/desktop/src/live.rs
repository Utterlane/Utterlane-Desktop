//! Best-effort local captions on the source frame clock. Only the capture writer publishes recognized text, after a successful journal commit. This worker never owns the recorder or opens a microphone.

use crate::transcription::EngineSelection;
use local_asr::{AsrError, Cancellation, CrispAsr, DecodeProgress};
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

#[derive(Clone, Copy, Debug)]
struct LiveTuning {
    short_pauses: bool,
    draft_ms: u16,
}

impl Default for LiveTuning {
    fn default() -> Self {
        Self { short_pauses: false, draft_ms: 1000 }
    }
}

impl LiveTuning {
    fn from_environment() -> Self {
        let draft_ms = match std::env::var("UTTERLANE_LIVE_DRAFT_MS").as_deref() {
            Ok("0") => 0,
            Ok("3000") => 3000,
            _ => 1000,
        };
        Self {
            short_pauses: std::env::var("UTTERLANE_LIVE_TRIAL").as_deref() == Ok("short-pauses"),
            draft_ms,
        }
    }

    fn quiet_join_ms(self) -> u16 {
        if self.short_pauses { SHORT_QUIET_JOIN_MS } else { DEFAULT_QUIET_JOIN_MS }
    }
}

mod final_decode;
pub(crate) mod final_stream;
mod owned_live;
mod owned_seam;
mod owned_windows;
pub(crate) use owned_live::OwnedLive;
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
    tuning: LiveTuning,
    preview_enabled: AtomicBool,
    last_commit_quiet: AtomicBool,
    /// Once a committed join crosses continuous speech, keep only the prefix preceding that join.
    unsafe_join: AtomicBool,
    quiet_prefix: std::sync::atomic::AtomicU64,
    timestamp_owned: AtomicBool,
    timestamp_eof: AtomicBool,
    timestamp_cancel: Mutex<Option<Cancellation>>,
}

impl LiveMonitor {
    fn new(selection: Option<&EngineSelection>, tuning: LiveTuning) -> Self {
        Self(Arc::new(MonitorState {
            selection: selection.cloned(),
            tuning,
            preview_enabled: AtomicBool::new(false),
            last_commit_quiet: AtomicBool::new(true),
            unsafe_join: AtomicBool::new(false),
            quiet_prefix: Default::default(),
            timestamp_owned: AtomicBool::new(false),
            timestamp_eof: AtomicBool::new(false),
            timestamp_cancel: Mutex::new(None),
            draft_seconds_per_frame: Mutex::new(None),
            status: Mutex::new(LiveStatus {
                phase: LivePhase::Preparing,
                worker_running: true,
                latest: None,
                tentative: None,
                committed_segments: 0,
                captured_frames: 0,
                committed_frames: 0,
                decode_seconds_per_frame: None,
                skipped_frames: 0,
                pending_frames: 0,
                last_skipped: None,
                error: None,
            }),
        }))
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

    fn reusable_frames(&self, status: &LiveStatus) -> Option<u64> {
        let completed = status.committed_frames;
        let total = status.captured_frames;
        if completed == 0 || total < completed || status.error.is_some() {
            return None;
        }
        if self.0.timestamp_owned.load(Ordering::Relaxed) {
            return Some(completed);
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
        let tuning = LiveTuning::from_environment();
        // Shorter windows arrive more often. Absorb a brief CPU stall before falling back to the saved PCM.
        let (sender, work) = mpsc::sync_channel(if tuning.short_pauses { 3 } else { 1 });
        let (send_result, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(Some(&selection), tuning);
        let observer = monitor.clone();
        let draft = Arc::new(Mutex::new(None));
        let worker_draft = Arc::clone(&draft);
        let cancellation = Cancellation::default();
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
                if let Err(e) = recognize(selection, &work, &worker_draft, &send_result, &observer, decoder) {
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
        self.monitor.state().captured_frames = end;
        if self.sender.is_none() {
            self.monitor.settle(false);
            return;
        }
        let channels = usize::from(format.channels);
        let hz = format.sample_rate as usize;
        // The trial admits shorter pauses but requires enough speech context before cutting. Always bound duration and bytes.
        let hard_cap = hz.saturating_mul(12).min(1_048_576 / channels).max(1);
        let tuning = self.monitor.0.tuning;
        let (minimum_seconds, quiet_ms) = if tuning.short_pauses { (3, SHORT_QUIET_JOIN_MS) } else { (2, 550) };
        let min_frames = hz.saturating_mul(minimum_seconds);
        let silence = hz.saturating_mul(usize::from(quiet_ms)).div_ceil(1000).max(1);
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
        // Draft cadence is independent of durable cuts. Turning drafts off still lets resident work drain at Stop.
        let draft_interval = hz.saturating_mul(usize::from(tuning.draft_ms)).div_ceil(1000);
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
                    self.monitor.fail("Live recognition worker exited.".into());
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
    cancellation: Cancellation,
) -> Result<(), AsrError> {
    let mut engine =
        CrispAsr::new_with_cancellation(&selection.executable, &selection.model, cancellation)?
            .with_resources(selection.resources.threads, selection.resources.processors);
    if let Some(language) = selection.language {
        engine = engine.with_language(&language)?;
    }
    monitor.0.preview_enabled.store(engine.has_resident_session(), Ordering::Relaxed);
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
        // A new capture does not wait for the preceding finalizer to reap its decoder.
        static LIVE_ENGINE: Mutex<()> = Mutex::new(());
        let _slot = match LIVE_ENGINE.try_lock() {
            Ok(slot) => slot,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if results
                    .send(if window.preview { Outcome::Preview(None) } else { Outcome::Skipped(
                        window.start,
                        window.end,
                        "Another live inference is still running.",
                    )})
                    .is_err()
                {
                    break;
                }
                continue;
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
                    let samples = (u64::from(window.format.sample_rate) * u64::from(monitor.0.tuning.quiet_join_ms()))
                        .div_ceil(1000) as usize;
                    let samples = samples
                        .saturating_mul(usize::from(window.format.channels));
                    let quiet = window.pcm.len().checked_sub(samples).is_some_and(|start| {
                        window.pcm[start..].iter().all(|sample| sample.unsigned_abs() <= QUIET_PEAK)
                    });
                    Outcome::Recognized(segment(text), quiet)
                }
                Err(AsrError::NoTranscript) => Outcome::Skipped(window.start, window.end, WORDLESS_WINDOW),
                Err(e) => return Err(e),
            }
        };
        drop(_slot);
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
    fn short_pause_trial_commits_where_the_default_keeps_waiting() {
        let format = InputFormat { sample_rate: 1000, channels: 1 };
        let speech = [900; 3000];
        let gap = [0; 150];
        for (tuning, expects_window) in [
            (LiveTuning::default(), false),
            (LiveTuning { short_pauses: true, draft_ms: 0 }, true),
        ] {
            let (sender, windows) = mpsc::sync_channel(1);
            let (_reply, results) = mpsc::sync_channel(2);
            let mut live = Live {
                monitor: LiveMonitor::new(None, tuning),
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
            live.monitor.0.preview_enabled.store(true, Ordering::Relaxed);
            live.offer(format, 3000, &speech);
            if expects_window {
                assert!(live.draft.lock().unwrap().is_none(), "disabled drafts must not enqueue inference");
            }
            live.offer(format, 3150, &gap);
            assert_eq!(windows.try_recv().ok().map(|w| (w.start, w.end)), expects_window.then_some((0, 3150)));
        }
    }

    #[test]
    fn a_measured_draft_can_estimate_a_full_pass_without_claiming_completed_work() {
        let monitor = LiveMonitor::new(None, LiveTuning::default());
        monitor.state().captured_frames = 80;
        monitor.measure_draft(32, Duration::from_secs(2));
        let estimate = monitor.finishing_estimate(true).unwrap();
        assert_eq!(estimate.work, DecodeProgress { completed: 0, total: 80 });
        assert_eq!(estimate.remaining, Duration::from_secs(5));
        assert_eq!(estimate.full_decode, Duration::from_secs(5));
    }

    #[test]
    fn one_second_drafts_do_not_commit_or_replace_the_original_pcm_window() {
        let (tx, windows) = mpsc::sync_channel(1);
        let (reply, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(None, LiveTuning::default());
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
        live.offer(format, 9, &[1_000; 9]);
        assert!(windows.try_recv().is_err());
        live.offer(format, 10, &[1_000]);
        assert!(windows.try_recv().is_err());
        let draft = live.draft.lock().unwrap().take().unwrap();
        assert!(draft.preview);
        assert_eq!((draft.start, draft.end, draft.pcm.len()), (0, 10, 10));
        reply.send(Outcome::Preview(Some(LiveSegment {
            start_frame: 0, end_frame: 10, text: "Draft words".into(),
        }))).unwrap();
        live.drain(|_| panic!("draft captions are never persisted"));
        let state = monitor.snapshot();
        assert_eq!(state.tentative.unwrap().text, "Draft words");
        assert_eq!((state.committed_frames, state.pending_frames), (0, 10));
        live.offer(format, 20, &[0; 10]);
        let commit = windows.try_recv().unwrap();
        assert!(!commit.preview);
        assert_eq!(&commit.pcm[..10], &[1_000; 10]);
        assert_eq!(&commit.pcm[10..], &[0; 10]);
        live.offer(format, 21, &[1_000]);
        assert!(live.can_drain_live_prefix(), "an audible tail does not make the queued prefix obsolete");
    }

    #[test]
    fn stalled_consumer_skips_only_live_work_and_never_joins_on_drop() {
        // Keep the worker's input channel full. No recognizer, real or simulated, supplies a transcript in this test.
        let (tx, rx) = mpsc::sync_channel(1);
        let (_replies, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(None, LiveTuning::default());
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
    fn a_committed_nonquiet_join_cannot_seed_a_tail_only_estimate() {
        let (sender, _windows) = mpsc::sync_channel(1);
        let (reply, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(None, LiveTuning::default());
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
