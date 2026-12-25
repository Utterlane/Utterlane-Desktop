//! Desktop's live capture integration for Mobile's standard streaming pipeline.
//!
//! Capture remains independent of recognition: the journal writer accepts
//! audio, and a dedicated worker follows the durable PCM (like Mobile's
//! `RecordingPipeline` reader) and feeds `TranscriptionSession`. Committed
//! segments return through a channel to the sole journal writer. At Stop the
//! follower reaches EOF, the session decodes only the pending tail window once,
//! and the worker exits before the journal is sealed.

use crate::{
    live_speakers::{SpeakerFeed, SpeakerWord},
    settings::LiveJoinMode,
    transcription::{
        backend::{CrispBackend, decode_window},
        corrections::StreamingCorrections,
        session::{CommittedSegment, TranscriptionSession},
        EngineSelection, RecognitionBackend, StreamingOptions, Word,
    },
};
use capture_store::PcmFollower;
use local_asr::Cancellation;
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use utterlane_audio_input::InputFormat;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LivePhase {
    #[default]
    Preparing,
    Ready,
    Recognizing,
    Failed,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSegment {
    pub start_frame: u64,
    pub end_frame: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedRange {
    pub start_frame: u64,
    pub end_frame: u64,
    pub reason: &'static str,
}

/// Live recognition status for HUD, Home preview and diagnostics. Frames are
/// on the recognition's 16 kHz clock; `pending_frames` is captured audio not yet
/// covered by a finished window (the tail decoded once at Stop).
#[derive(Clone, Debug)]
pub struct LiveStatus {
    pub phase: LivePhase,
    pub worker_running: bool,
    pub latest: Option<LiveSegment>,
    pub tentative: Option<LiveSegment>,
    pub committed_segments: u64,
    pub captured_frames: u64,
    pub sample_rate: u32,
    pub committed_frames: u64,
    pub processed_frames: u64,
    pub decode_seconds_per_frame: Option<f64>,
    pub skipped_frames: u64,
    pub pending_frames: u64,
    pub last_skipped: Option<SkippedRange>,
    pub error: Option<String>,
}

impl Default for LiveStatus {
    fn default() -> Self {
        Self {
            phase: LivePhase::Preparing,
            worker_running: false,
            latest: None,
            tentative: None,
            committed_segments: 0,
            captured_frames: 0,
            sample_rate: 16_000,
            committed_frames: 0,
            processed_frames: 0,
            decode_seconds_per_frame: None,
            skipped_frames: 0,
            pending_frames: 0,
            last_skipped: None,
            error: None,
        }
    }
}

struct MonitorState {
    status: Mutex<LiveStatus>,
}

/// Cheap clonable handle shared by the journal writer, the recognition worker
/// and the controller. Snapshots never wait for inference.
#[derive(Clone)]
pub struct LiveMonitor(Arc<MonitorState>);

impl LiveMonitor {
    fn new() -> Self {
        Self(Arc::new(MonitorState {
            status: Mutex::new(LiveStatus::default()),
        }))
    }

    pub fn snapshot(&self) -> LiveStatus {
        self.0
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// User-visible degradation warning when live recognition skipped audio or
    /// failed after the session started. The warning never authorizes a replay.
    pub fn warning(&self) -> Option<String> {
        let status = self.snapshot();
        let mut detail = Vec::new();
        if let Some(error) = &status.error {
            detail.push(format!("Live recognition failed: {error}"));
        }
        if status.skipped_frames > 0 {
            detail.push(format!(
                "Live recognition skipped {} audio frames",
                status.skipped_frames
            ));
        }
        if detail.is_empty() {
            return None;
        }
        Some(format!(
            "{}. Committed words were kept without replaying saved audio.",
            detail.join("; ")
        ))
    }

    pub fn has_wordless_decode(&self) -> bool {
        // The standard windowed pipeline commits only complete windows; it does
        // not run a separate wordless decoder mode.
        false
    }

    fn update(&self, update: impl FnOnce(&mut LiveStatus)) {
        let mut status = self
            .0
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        update(&mut status);
    }

    fn phase(&self, phase: LivePhase, running: bool) {
        self.update(|status| {
            status.phase = phase;
            status.worker_running = running;
            if phase == LivePhase::Ready {
                status.error = None;
            }
        });
    }

    pub(crate) fn captured(&self, frames: u64) {
        self.update(|status| {
            status.captured_frames = status.captured_frames.max(frames);
            status.pending_frames = status
                .captured_frames
                .saturating_sub(status.processed_frames);
        });
    }

    fn processed(&self, frames: u64, elapsed_ms: u64, window_frames: u64) {
        self.update(|status| {
            status.processed_frames = status.processed_frames.max(frames);
            status.committed_frames = status.committed_frames.max(frames);
            status.pending_frames = status
                .captured_frames
                .saturating_sub(status.processed_frames);
            if window_frames > 0 && elapsed_ms > 0 {
                let rate = window_frames as f64 / (elapsed_ms as f64 / 1000.0);
                if rate.is_finite() && rate > 0.0 {
                    status.decode_seconds_per_frame =
                        Some(1.0 / (rate * 16_000.0));
                }
            }
            if status.phase != LivePhase::Failed && status.phase != LivePhase::Stopped {
                status.phase = LivePhase::Recognizing;
            }
        });
    }

    pub(crate) fn committed(&self, segment: &LiveSegment) {
        self.update(|status| {
            status.committed_segments = status.committed_segments.saturating_add(1);
            status.committed_frames = status.committed_frames.max(segment.end_frame);
            status.latest = Some(segment.clone());
            if status.phase != LivePhase::Failed && status.phase != LivePhase::Stopped {
                status.phase = LivePhase::Recognizing;
            }
        });
    }

    fn finished(&self) {
        self.update(|status| {
            status.phase = LivePhase::Stopped;
            status.worker_running = false;
            status.pending_frames = 0;
            status.tentative = None;
        });
    }

    fn failed(&self, error: String) {
        self.update(|status| {
            status.phase = LivePhase::Failed;
            status.worker_running = false;
            status.error = Some(error);
        });
    }

    pub(crate) fn skipped(&self, start_frame: u64, end_frame: u64) {
        let end_frame = end_frame.max(start_frame);
        self.update(|status| {
            status.skipped_frames = status
                .skipped_frames
                .saturating_add(end_frame.saturating_sub(start_frame));
            status.last_skipped = Some(SkippedRange {
                start_frame,
                end_frame,
                reason: "Boundary join disagreement; skipped this window without replay.",
            });
        });
    }
}

pub(crate) struct LiveCapture {
    selection: EngineSelection,
    monitor: LiveMonitor,
    committed_rx: Option<Receiver<CommittedSegment>>,
    done_rx: Option<Receiver<Result<(), String>>>,
    worker: Option<JoinHandle<()>>,
    cancellation: Cancellation,
    join_mode: LiveJoinMode,
    started: bool,
    fixture: bool,
}

impl LiveCapture {
    pub(crate) fn new(selection: EngineSelection) -> Self {
        Self {
            selection,
            monitor: LiveMonitor::new(),
            committed_rx: None,
            done_rx: None,
            worker: None,
            cancellation: Cancellation::default(),
            join_mode: LiveJoinMode::default(),
            started: false,
            fixture: false,
        }
    }

    pub(crate) fn set_join_mode(&mut self, mode: LiveJoinMode) {
        if !self.started {
            self.join_mode = mode;
        }
    }

    pub(crate) fn fixture(selection: EngineSelection) -> Self {
        let mut capture = Self::new(selection);
        capture.fixture = true;
        capture.monitor.phase(LivePhase::Ready, false);
        capture
    }

    pub(crate) fn monitor(&self) -> LiveMonitor {
        self.monitor.clone()
    }

    /// Start the recognition worker on the first committed PCM block. The
    /// follower reads durable journal bytes, so capture never blocks on ASR.
    pub(crate) fn start(&mut self, follower: PcmFollower, format: InputFormat) {
        if self.started || self.fixture {
            return;
        }
        self.started = true;
        let (segment_tx, segment_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        self.committed_rx = Some(segment_rx);
        self.done_rx = Some(done_rx);
        let selection = self.selection.clone();
        let join_mode = self.join_mode;
        let monitor = self.monitor.clone();
        let cancellation = self.cancellation.clone();
        let worker_monitor = monitor.clone();
        let spawned = thread::Builder::new()
            .name("utterlane-live-asr".into())
            .spawn(move || {
                let result = run_worker(
                    &selection,
                    &worker_monitor,
                    &cancellation,
                    follower,
                    format,
                    join_mode,
                    segment_tx,
                );
                if let Err(error) = &result
                    && !cancellation.check().is_err()
                {
                    worker_monitor.failed(error.clone());
                }
                let _ = done_tx.send(result);
            });
        match spawned {
            Ok(worker) => {
                self.monitor.phase(LivePhase::Preparing, true);
                self.worker = Some(worker);
            }
            Err(error) => {
                self.monitor.failed(format!("Could not start live recognition: {error}"));
            }
        }
    }

    pub(crate) fn drain(&mut self) -> Vec<CommittedSegment> {
        let mut segments = Vec::new();
        if let Some(receiver) = &self.committed_rx {
            while let Ok(segment) = receiver.try_recv() {
                segments.push(segment);
            }
        }
        segments
    }

    /// Wait for EOF processing (including the single pending-tail decode),
    /// committing every segment as it arrives. A recognition failure degrades
    /// only live text; capture and the journal still finish normally.
    pub(crate) fn finish_and_wait(
        &mut self,
        mut commit: impl FnMut(CommittedSegment) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let Some(done_rx) = self.done_rx.take() else {
            for segment in self.drain() {
                commit(segment)?;
            }
            return Ok(());
        };
        let mut worker_result = None;
        loop {
            for segment in self.drain() {
                commit(segment)?;
            }
            match done_rx.try_recv() {
                Ok(result) => {
                    worker_result = Some(result);
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    if self.worker.is_some() {
                        self.monitor
                            .failed("Live recognition worker stopped unexpectedly.".into());
                    }
                    break;
                }
                Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(2)),
            }
        }
        for segment in self.drain() {
            commit(segment)?;
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(Err(error)) = worker_result
            && self.cancellation.check().is_ok()
        {
            self.monitor.failed(error);
        }
        Ok(())
    }

    pub(crate) fn cancel(&mut self) {
        self.cancellation.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
            self.monitor.finished();
        }
    }
}

impl Drop for LiveCapture {
    fn drop(&mut self) {
        if self.started && self.worker.is_some() {
            self.cancel();
        } else {
            self.cancellation.cancel();
        }
    }
}

fn run_worker(
    selection: &EngineSelection,
    monitor: &LiveMonitor,
    cancellation: &Cancellation,
    mut follower: PcmFollower,
    format: InputFormat,
    join_mode: LiveJoinMode,
    segment_tx: Sender<CommittedSegment>,
) -> Result<(), String> {
    monitor.phase(LivePhase::Preparing, true);
    let mut backend = CrispBackend::new(selection, cancellation.clone(), true)?;
    cancellation.check().map_err(|error| error.to_string())?;
    backend.prepare()?;
    monitor.phase(LivePhase::Ready, true);
    let options = StreamingOptions::default();
    let owned_audio_only = !backend.supports_overlap_timings();
    let priority = backend.recording_priority();
    let corrections = StreamingCorrections::empty();
    let decode_options = options.clone();
    let processed_monitor = monitor.clone();
    let skipped_monitor = monitor.clone();
    let session = TranscriptionSession::new(
        options,
        corrections,
        move |window| {
            decode_window(&mut backend, window, owned_audio_only, &decode_options)
                .map_err(|error| error)
        },
        move |segment| {
            let _ = segment_tx.send(segment);
            Ok(())
        },
    )?
    .with_join_mode(join_mode)
    .with_skipped_observer(move |start, end| {
        skipped_monitor.skipped(start, end);
    })
    .with_processed_observer(move |frames, elapsed_ms| {
        let window_frames = frames.saturating_sub(
            processed_monitor
                .snapshot()
                .committed_frames
                .min(frames),
        );
        processed_monitor.processed(frames, elapsed_ms, window_frames);
    });
    let mut session = session;
    let channels = usize::from(format.channels.max(1));
    let frame_bytes = channels * 2;
    let mut buffer = vec![0u8; 3200 * frame_bytes];
    let mut resampler = Resampler::default();
    loop {
        if cancellation.check().is_err() {
            return Ok(());
        }
        match follower
            .read_ready(&mut buffer)
            .map_err(|error| error.to_string())?
        {
            Some(0) => break,
            Some(read) => {
                if read % 2 != 0 {
                    return Err("Live follower returned an odd PCM byte count.".into());
                }
                let samples: Vec<i16> = buffer[..read]
                    .chunks_exact(2)
                    .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
                    .collect();
                let mono = resampler.accept(format, &samples);
                if !mono.is_empty() {
                    session.accept(&mono).map_err(|error| error.to_string())?;
                }
            }
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
    let tail = resampler.finish();
    if !tail.is_empty() {
        session.accept(&tail).map_err(|error| error.to_string())?;
    }
    // Only the pending owned tail is decoded here, once. No replay of earlier
    // audio and no second post-Stop pass exists in this pipeline.
    session.finish().map_err(|error| error.to_string())?;
    session.close();
    if let Some(priority) = priority {
        priority.input_closed();
    }
    monitor.finished();
    Ok(())
}

/// Mobile's phase-preserving linear converter, using integer source coordinates
/// so a long take does not accumulate drift. Targets 16 kHz mono recognition.
#[derive(Default)]
pub(crate) struct Resampler {
    frames: u64,
    next: u64,
    previous: i32,
    step: u64,
}

const RATE: u64 = 16_000;

impl Resampler {
    pub(crate) fn accept(&mut self, format: InputFormat, pcm: &[i16]) -> Vec<i16> {
        let channels = usize::from(format.channels.max(1));
        let step = u64::from(format.sample_rate).max(1);
        self.step = step;
        let capacity = ((pcm.len() / channels) as u64 * RATE).div_ceil(step);
        let mut out = Vec::with_capacity(capacity as usize);
        for frame in pcm.chunks_exact(channels) {
            let current =
                frame.iter().map(|&sample| i32::from(sample)).sum::<i32>() / channels as i32;
            if self.frames == 0 {
                self.previous = current;
            }
            let current_at = self.frames * RATE;
            while self.next <= current_at {
                let delta = (current_at - self.next) as i64;
                let sample =
                    i64::from(current) * RATE as i64 + i64::from(self.previous - current) * delta;
                out.push((sample / RATE as i64) as i16);
                self.next += step;
            }
            self.previous = current;
            self.frames += 1;
        }
        out
    }

    pub(crate) fn finish(&mut self) -> Vec<i16> {
        let mut tail = Vec::new();
        while self.next < self.frames * RATE {
            tail.push(self.previous as i16);
            self.next += self.step;
        }
        tail
    }
}

/// Convert a committed session segment's owned words into speaker-clock words.
/// The first and last word are trimmed like Mobile's `speaker_words`.
pub(crate) fn speaker_words_for_segment(words: &[Word]) -> Vec<SpeakerWord> {
    let ms = |frame: i64| (frame.max(0) as u64).saturating_mul(1000) / RATE;
    let mut result: Vec<SpeakerWord> = words
        .iter()
        .map(|word| {
            let start_ms = ms(word.start);
            let end_ms = ms(word.end).max(start_ms.saturating_add(1));
            SpeakerWord {
                start_ms,
                end_ms,
                text: word.text.clone(),
                journal_boundary: 0,
            }
        })
        .collect();
    if let Some(first) = result.first_mut() {
        first.text = first.text.trim_start().to_owned();
    }
    if let Some(last) = result.last_mut() {
        last.text = last.text.trim_end().to_owned();
    }
    result.retain(|word| !word.text.is_empty());
    result
}

#[allow(dead_code)]
fn _keep_speaker_feed(_: &SpeakerFeed) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn selection() -> EngineSelection {
        EngineSelection {
            executable: PathBuf::from("unused-engine"),
            model: PathBuf::from("unused-model.gguf"),
            language: None,
            resources: Default::default(),
        }
    }

    #[test]
    fn live_join_mode_is_snapshotted_before_worker_start() {
        let mut capture = LiveCapture::new(selection());
        assert_eq!(capture.join_mode, LiveJoinMode::DesktopBoundarySafe);
        capture.set_join_mode(LiveJoinMode::MobileTimestamp);
        assert_eq!(capture.join_mode, LiveJoinMode::MobileTimestamp);
        capture.started = true;
        capture.set_join_mode(LiveJoinMode::DesktopBoundarySafe);
        assert_eq!(
            capture.join_mode,
            LiveJoinMode::MobileTimestamp,
            "an active worker keeps the mode chosen at startup"
        );
    }

    #[test]
    fn skipped_boundary_window_warns_without_authorizing_replay() {
        let monitor = LiveMonitor::new();
        monitor.skipped(160, 320);
        assert_eq!(monitor.snapshot().skipped_frames, 160);
        let warning = monitor.warning().expect("skipped boundary must warn");
        assert!(warning.contains("skipped 160 audio frames"), "{warning}");
        assert!(warning.contains("without replaying saved audio"), "{warning}");
    }
}
