//! Best-effort local captions on the source frame clock. Only the capture writer publishes recognized text, after a successful journal commit. This worker never owns the recorder or opens a microphone.

use crate::transcription::EngineSelection;
use local_asr::{AsrError, Cancellation, CrispAsr};
use std::{
    io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread,
};
use utterlane_audio_input::InputFormat;

const WORDLESS_WINDOW: &str = "Engine returned no text for this window.";

mod final_decode;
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
    pub committed_segments: u64,
    pub captured_frames: u64,
    /// Total covered frames, not the end of the latest segment: windows may have been skipped between commits.
    pub committed_frames: u64,
    pub skipped_frames: u64,
    /// Includes the current partial window, backlog, active inference and results not yet committed.
    pub pending_frames: u64,
    pub last_skipped: Option<SkippedRange>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LiveMonitor(Arc<MonitorState>);

#[derive(Debug)]
struct MonitorState {
    status: Mutex<LiveStatus>,
    selection: Option<EngineSelection>,
    /// On the same frame clock as the journal; updated by the sole audio consumer before Stop completes.
    last_nonzero_end: AtomicU64,
}

impl LiveMonitor {
    fn new(selection: Option<&EngineSelection>) -> Self {
        Self(Arc::new(MonitorState {
            selection: selection.cloned(),
            last_nonzero_end: AtomicU64::new(0),
            status: Mutex::new(LiveStatus {
                phase: LivePhase::Preparing,
                worker_running: true,
                latest: None,
                committed_segments: 0,
                captured_frames: 0,
                committed_frames: 0,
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

    /// Safe to retain after Stop. The lock covers only counters and the latest caption, never audio I/O or inference.
    pub fn snapshot(&self) -> LiveStatus {
        let mut snapshot = self.state().clone();
        snapshot.pending_frames =
            snapshot.captured_frames - snapshot.committed_frames - snapshot.skipped_frames;
        snapshot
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
}

enum Outcome {
    Recognized(LiveSegment),
    Skipped(u64, u64, &'static str),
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
}

impl Live {
    pub(crate) fn start(selection: EngineSelection) -> Self {
        let (sender, work) = mpsc::sync_channel(1);
        let (send_result, results) = mpsc::sync_channel(2);
        let monitor = LiveMonitor::new(Some(&selection));
        let observer = monitor.clone();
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
                if let Err(e) = recognize(selection, &work, &send_result, &observer, decoder) {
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
        // Prefer a 550 ms quiet boundary after at least two seconds. Bound duration AND bytes, including on high-rate multichannel inputs.
        let hard_cap = hz.saturating_mul(12).min(1_048_576 / channels).max(1);
        let min_frames = hz.saturating_mul(2);
        let silence = hz.saturating_mul(55).div_ceil(100).max(1);
        let start_of_block = end - (pcm.len() / channels) as u64;
        let mut copied = 0;
        let mut last_nonzero = None;
        let mut frames = self.partial.len() / channels;
        for (i, frame) in pcm.chunks_exact(channels).enumerate() {
            frames += 1;
            let peak = frame.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            self.has_signal |= peak != 0;
            if peak != 0 {
                last_nonzero = Some(start_of_block + i as u64 + 1);
            }
            self.quiet_frames = if peak <= 256 {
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
                    };
                    if let Err(e) = self.sender.as_ref().unwrap().try_send(window) {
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
                frames = 0;
            }
        }
        self.partial.extend_from_slice(&pcm[copied..]);
        if let Some(end) = last_nonzero {
            self.monitor
                .0
                .last_nonzero_end
                .store(end, Ordering::Relaxed);
        }
    }

    pub(crate) fn drain(&mut self, mut commit: impl FnMut(&LiveSegment) -> io::Result<()>) {
        if self.sender.is_none() {
            return;
        }
        loop {
            match self.results.as_ref().unwrap().try_recv() {
                Ok(Outcome::Recognized(segment)) => {
                    if let Err(e) = commit(&segment) {
                        self.monitor
                            .fail(format!("Could not commit live text to the journal: {e}"));
                        self.disable();
                        break;
                    }
                    let mut s = self.monitor.state();
                    s.committed_segments += 1;
                    s.committed_frames += segment.end_frame - segment.start_frame;
                    s.latest = Some(segment);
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
    results: &SyncSender<Outcome>,
    monitor: &LiveMonitor,
    cancellation: Cancellation,
) -> Result<(), AsrError> {
    let mut engine =
        CrispAsr::new_with_cancellation(&selection.executable, &selection.model, cancellation)?;
    if let Some(language) = selection.language {
        engine = engine.with_language(&language)?;
    }
    if !monitor.stage(LivePhase::Ready) {
        return Ok(());
    }
    for window in windows {
        // A new capture does not wait for the preceding finalizer to reap its decoder.
        static LIVE_ENGINE: Mutex<()> = Mutex::new(());
        let _slot = match LIVE_ENGINE.try_lock() {
            Ok(slot) => slot,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if results
                    .send(Outcome::Skipped(
                        window.start,
                        window.end,
                        "Another live inference is still running.",
                    ))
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
        let outcome = match engine.transcribe_pcm16(
            &window.pcm,
            window.format.sample_rate,
            window.format.channels,
        ) {
            Ok(text) => Outcome::Recognized(LiveSegment {
                start_frame: window.start,
                end_frame: window.end,
                text,
            }),
            Err(AsrError::NoTranscript) => Outcome::Skipped(
                window.start,
                window.end,
                WORDLESS_WINDOW,
            ),
            Err(e) => return Err(e),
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
}
