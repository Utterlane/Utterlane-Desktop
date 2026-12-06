pub mod backend;
mod preview;
pub use preview::SpeakerActivity;

use self::backend::{Backend, Capabilities, Delivery, Factory};
use self::preview::{ActivityFilter, Presentation};
use crate::{
    finalization::{RateEstimate, SPEAKER_AUDIO_PER_WALL_SEED},
    recording::tracks::release::{Stamp, journal_path, part_stamps},
    speaker_timeline::{InitialSpeaker, SpeakerTimeline},
};
use capture_store::{PcmFollower, Record, Store};
use local_asr::{
    Cancellation, SpeakerSegment, TimedWord,
    speaker_stream::{MAX_SPEAKER_PUSH, SPEAKER_CHANNELS},
};
use std::{
    collections::VecDeque,
    io,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use utterlane_audio_input::InputFormat;

const RATE: u64 = 16_000;
const HISTORY: usize = 4000; // At least three recognition windows, plus attribution lookahead.
const LOOKAHEAD_MS: u64 = 300;
const BRIDGE_LOOKAHEAD_MS: u64 = 1000;
pub(crate) const MAX_INFERRED_WORD_MS: u64 = 400;

pub(crate) struct SpeakerWord {
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) text: String,
    pub(crate) journal_boundary: u64,
}

enum Request {
    Source(PcmFollower, InputFormat),
    #[cfg(test)]
    Audio(Vec<i16>),
    Words(Vec<SpeakerWord>),
    Draft(Vec<SpeakerWord>),
    End,
}

static SPEAKER_SLOT: Mutex<()> = Mutex::new(());
const LIVE_CALL_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Default)]
struct WorkerState {
    failed: AtomicBool,
    word_gap: AtomicBool,
    deadline: Mutex<Option<Instant>>,
}

/// Live speaker progress shared with the finishing projection. Audio frames are counted in the
/// follower's 16 kHz mono clock, which has the same duration as the source audio.
struct SpeakerMetrics {
    consumed_frames: AtomicU64,
    processed_frames: AtomicU64,
    rate: Mutex<RateEstimate>,
}

impl SpeakerMetrics {
    fn new() -> Self {
        Self {
            consumed_frames: AtomicU64::new(0),
            processed_frames: AtomicU64::new(0),
            rate: Mutex::new(RateEstimate::new(SPEAKER_AUDIO_PER_WALL_SEED)),
        }
    }

    fn observe(&self, audio: Duration, elapsed: Duration) {
        self.rate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .observe(audio, elapsed);
    }

    fn snapshot(&self) -> SpeakerProgressSnapshot {
        SpeakerProgressSnapshot {
            consumed_frames: self.consumed_frames.load(Ordering::Acquire),
            processed_frames: self.processed_frames.load(Ordering::Acquire),
            skipped_frames: 0,
            audio_per_wall: self
                .rate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .audio_per_wall(),
        }
    }
}

/// A cheap snapshot suitable for the one-second finishing projection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeakerProgressSnapshot {
    /// Source-clock frames read by the follower, including blocks still being pushed.
    pub consumed_frames: u64,
    /// 16 kHz mono frames the worker has accepted for attribution.
    pub processed_frames: u64,
    /// 16 kHz frames the adaptive schedule deliberately skipped. They are the only live audio a
    /// later speaker pass must revisit. The fixed schedule reports zero.
    pub skipped_frames: u64,
    pub audio_per_wall: f64,
}

impl WorkerState {
    fn call<T>(&self, timeout: Duration, run: impl FnOnce() -> T) -> T {
        *self.deadline.lock().unwrap() = Some(Instant::now() + timeout);
        let result = run();
        *self.deadline.lock().unwrap() = None;
        result
    }

    fn unavailable(&self, cancel: &Cancellation) -> bool {
        if self.deadline.try_lock().is_ok_and(|deadline| deadline.is_some_and(|end| Instant::now() >= end)) {
            self.failed.store(true, Ordering::Release);
            cancel.request();
        }
        self.failed.load(Ordering::Acquire)
    }
}

/// A separate optional worker; the capture and recognition writers never wait on this queue.
pub struct CaptureSpeakers {
    requests: SyncSender<Request>,
    cancel: Cancellation,
    #[cfg(test)]
    resampler: Resampler,
    #[cfg(test)]
    source_end: u64,
    finished: bool,
    committed: Arc<AtomicU64>,
    state: Arc<WorkerState>,
    speech_busy: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(crate) struct SpeakerWords {
    requests: SyncSender<Request>,
    committed: Arc<AtomicU64>,
    speech_busy: Arc<AtomicBool>,
    state: Arc<WorkerState>,
}

pub(crate) struct SpeechPriority<'a>(&'a AtomicBool);

impl Drop for SpeechPriority<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct LiveSpeakerResult {
    result: Receiver<io::Result<Vec<SpeakerSegment>>>,
    cancel: Cancellation,
    proof: LiveSpeakerProof,
    worker: Option<thread::JoinHandle<()>>,
    model: PathBuf,
    presentation: Arc<Presentation>,
    committed: Arc<AtomicU64>,
    state: Arc<WorkerState>,
    metrics: Arc<SpeakerMetrics>,
}

#[derive(Clone, Debug)]
pub struct LiveSpeakerCaption {
    pub speaker: Option<u8>,
    pub text: String,
    pub provisional: bool,
    journal_boundary: u64,
}

/// Set only by the job that publishes new text for this take.
#[derive(Clone, Debug)]
pub struct LiveSpeakerProof {
    job_id: String,
    published: Arc<AtomicBool>,
    replay: Arc<Mutex<ReplayEvidence>>,
}

impl LiveSpeakerProof {
    pub(crate) fn matches(&self, job_id: &str) -> bool {
        self.job_id == job_id
    }

    pub(crate) fn published(&self, job_id: &str) {
        if self.matches(job_id) {
            self.published.store(true, Ordering::Release);
        }
    }

    pub(crate) fn publish_replay(&self, replay: ReplayEvidence) {
        if !matches!(replay, ReplayEvidence::Unchecked) {
            *self
                .replay
                .lock()
                .expect("replay evidence slot is not poisoned") = replay;
        }
    }
}

#[derive(Debug, Default)]
pub(crate) enum ReplayEvidence {
    #[default]
    Unchecked,
    Timed(ReplayWords),
    Legacy(SpeakerSource),
    SourceChanged,
}

pub(crate) fn changed_source() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "The recorded audio changed after speech recognition.",
    )
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SpeakerSource {
    journal: Stamp,
    parts: Vec<Stamp>,
}

impl SpeakerSource {
    pub(crate) fn read(root: &Path, id: &str) -> io::Result<Self> {
        let parts = part_stamps(root, id)?;
        Ok(Self {
            journal: Stamp::read(&journal_path(root, id))?,
            parts,
        })
    }

    pub(crate) fn check(&self, root: &Path, id: &str) -> io::Result<()> {
        if &Self::read(root, id)? != self {
            return Err(changed_source());
        }
        Ok(())
    }
}

pub(crate) struct ReplayWords {
    pub(crate) source: SpeakerSource,
    pub(crate) words: Vec<TimedWord>,
}

impl std::fmt::Debug for ReplayWords {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReplayWords")
            .field("word_count", &self.words.len())
            .finish_non_exhaustive()
    }
}

impl Drop for LiveSpeakerResult {
    fn drop(&mut self) {
        self.cancel.request();
    }
}

impl LiveSpeakerResult {
    #[cfg(any(test, feature = "controller-test-fixtures"))]
    pub(crate) fn without_worker_for_test(id: &str) -> Self {
        let (_send, result) = mpsc::channel();
        Self {
            result,
            cancel: Cancellation::default(),
            proof: LiveSpeakerProof {
                job_id: id.into(),
                published: Arc::new(AtomicBool::new(false)),
                replay: Arc::default(),
            },
            worker: None,
            model: PathBuf::new(),
            presentation: Arc::default(),
            committed: Arc::default(),
            state: Arc::default(),
            metrics: Arc::new(SpeakerMetrics::new()),
        }
    }

    #[cfg(feature = "controller-test-fixtures")]
    pub fn timed_label_fixture(id: &str) -> Self {
        let fixture = Self::without_worker_for_test(id);
        fixture.proof.published(id);
        fixture
    }

    /// Only settled attribution from already-committed words. Never wait for speaker inference or queue text for the UI.
    pub fn caption(&self) -> Option<LiveSpeakerCaption> {
        if self.unavailable() || self.word_labels_unavailable() {
            return None;
        }
        self.presentation.caption(self.committed.load(Ordering::Acquire))
    }

    pub fn activity(&self) -> SpeakerActivity {
        if self.unavailable() {
            SpeakerActivity::Unavailable
        } else {
            self.presentation.activity()
        }
    }

    pub fn word_labels_unavailable(&self) -> bool {
        self.state.word_gap.load(Ordering::Acquire)
    }

    pub fn unavailable(&self) -> bool {
        self.state.unavailable(&self.cancel)
    }

    pub fn proof(&self) -> LiveSpeakerProof {
        self.proof.clone()
    }

    /// Cheap live progress for the finishing estimate. It never waits for the speaker worker.
    pub fn progress(&self) -> SpeakerProgressSnapshot {
        self.metrics.snapshot()
    }

    pub(crate) fn owns_transcript(&self, id: &str) -> bool {
        self.proof.matches(id) && self.proof.published.load(Ordering::Acquire)
    }

    pub(crate) fn take_replay(&self, id: &str) -> ReplayEvidence {
        if !self.proof.matches(id) {
            return ReplayEvidence::Unchecked;
        }
        let mut replay = self
            .proof
            .replay
            .lock()
            .expect("replay evidence slot is not poisoned");
        std::mem::take(&mut *replay)
    }

    pub(crate) fn fresh_take_source(&self, id: &str) -> io::Result<(bool, Option<SpeakerSource>)> {
        if self.owns_transcript(id) {
            return Ok((false, None));
        }
        if !self.proof.matches(id) {
            return Ok((true, None));
        }
        match &*self.proof.replay.lock().unwrap() {
            ReplayEvidence::Timed(_) => Ok((false, None)),
            ReplayEvidence::Legacy(source) => Ok((true, Some(source.clone()))),
            ReplayEvidence::SourceChanged => Err(changed_source()),
            ReplayEvidence::Unchecked => Ok((true, None)),
        }
    }

    pub(crate) fn label_replay(
        self,
        root: &Path,
        take: &str,
        replay: ReplayWords,
        cancel: &Cancellation,
        progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        let model = self.model.clone();
        self.cancel.request();
        // Only the optional finalization worker waits here. A new stream
        // cannot open until the old worker has reaped its process and released the slot.
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.worker.as_ref().is_some_and(|worker| !worker.is_finished()) {
            cancel.check()?;
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "The live speaker worker did not release its slot."));
            }
            if !matches!(self.result.recv_timeout(Duration::from_millis(25)), Err(RecvTimeoutError::Timeout)) {
                break;
            }
        }
        cancel.check()?;
        replay.label(root, take, &model, cancel, progress)
    }

    pub fn cancel(mut self) {
        self.request_cancel();
        // A non-cooperative Rust backend cannot be force-killed. It continues
        // to own the slot, but no caller waits for it.
        if let Some(worker) = self.worker.take().filter(|worker| worker.is_finished()) {
            let _ = worker.join();
        }
    }

    pub fn request_cancel(&self) {
        self.cancel.request();
    }

    /// Only call after input is stopped on the shutdown path. Completion is
    /// sent after the backend and its process have been dropped.
    pub fn wait_for_shutdown(self, deadline: Instant) -> bool {
        self.request_cancel();
        self.result.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok()
            || self.worker.as_ref().is_none_or(|worker| worker.is_finished())
    }

    #[cfg(test)]
    pub(crate) fn wait(self, cancel: &Cancellation) -> io::Result<Vec<SpeakerSegment>> {
        self.wait_observed(cancel, None)
    }

    /// Wait for the worker's final labels while optionally reporting its processed 16 kHz
    /// frames. The observer runs on the waiting finalization thread, never on capture or ASR.
    pub(crate) fn wait_observed(
        self,
        cancel: &Cancellation,
        observe: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        let result = loop {
            if self.unavailable() {
                break Err(unavailable());
            }
            if let Err(error) = cancel.check() {
                break Err(error);
            }
            match self.result.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Disconnected) => break Err(unavailable()),
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(observe) = observe {
                        observe(self.metrics.snapshot().processed_frames, 0);
                    }
                }
            }
        };
        if let Some(observe) = observe {
            observe(self.metrics.snapshot().processed_frames, 0);
        }
        self.cancel();
        result
    }
}

#[cfg(test)]
#[test]
fn pending_speaker_text_is_not_visible_before_its_journal_commit() {
    let result = LiveSpeakerResult::without_worker_for_test("take-pending");
    result.presentation.publish_accepted(LiveSpeakerCaption {
        speaker: Some(2),
        text: "pending words".into(),
        journal_boundary: 320,
        provisional: false,
    });
    assert!(result.caption().is_none());
    result.committed.store(319, Ordering::Release);
    assert!(result.caption().is_none());
    result.committed.store(320, Ordering::Release);
    assert_eq!(result.caption().unwrap().text, "pending words");
}

impl CaptureSpeakers {
    pub fn start(take_id: &str, model: PathBuf) -> Option<(Self, LiveSpeakerResult)> {
        Self::start_with(take_id, model, backend::selected()?, LIVE_CALL_TIMEOUT)
    }

    pub fn start_with(
        take_id: &str,
        model: PathBuf,
        factory: impl Factory + 'static,
        timeout: Duration,
    ) -> Option<(Self, LiveSpeakerResult)> {
        let (requests, receive) = mpsc::sync_channel(8);
        let (send, result) = mpsc::channel();
        let cancel = Cancellation::default();
        let worker_cancel = cancel.clone();
        let worker_model = model.clone();
        let presentation = Arc::<Presentation>::default();
        let worker_presentation = Arc::clone(&presentation);
        let committed = Arc::new(AtomicU64::new(0));
        let speech_busy = Arc::new(AtomicBool::new(false));
        let worker_priority = Arc::clone(&speech_busy);
        let state = Arc::<WorkerState>::default();
        let worker_state = Arc::clone(&state);
        let metrics = Arc::new(SpeakerMetrics::new());
        let worker_metrics = Arc::clone(&metrics);
        let worker = thread::Builder::new()
            .name("utterlane-live-speakers".into())
            .spawn(move || {
                let result = panic::catch_unwind(AssertUnwindSafe(|| {
                    run(&factory, &worker_model, receive, worker_cancel, worker_presentation, &worker_state, &worker_priority, &worker_metrics, timeout)
                })).unwrap_or_else(|_| Err(unavailable()));
                if result.is_err() {
                    worker_state.failed.store(true, Ordering::Release);
                }
                let _ = send.send(result);
            })
            .ok()?;
        Some((
            Self {
                requests,
                cancel: cancel.clone(),
                #[cfg(test)]
                resampler: Resampler::default(),
                #[cfg(test)]
                source_end: 0,
                finished: false,
                committed: Arc::clone(&committed),
                state: Arc::clone(&state),
                speech_busy,
            },
            LiveSpeakerResult {
                result,
                cancel,
                worker: Some(worker),
                model,
                presentation,
                committed,
                state,
                metrics,
                proof: LiveSpeakerProof {
                    job_id: format!("take-{take_id}"),
                    published: Arc::new(AtomicBool::new(false)),
                    replay: Arc::default(),
                },
            },
        ))
    }

    pub(crate) fn word_output(&self) -> SpeakerWords {
        SpeakerWords {
            requests: self.requests.clone(), committed: Arc::clone(&self.committed), speech_busy: Arc::clone(&self.speech_busy),
            state: Arc::clone(&self.state),
        }
    }

    pub(crate) fn follow(&self, reader: PcmFollower, format: InputFormat) {
        if self.requests.try_send(Request::Source(reader, format)).is_err() {
            self.state.failed.store(true, Ordering::Release);
            self.cancel.request();
        }
    }

    /// ASR reads back context to reconcile words; Sortformer already owns that history.
    #[cfg(test)]
    pub(crate) fn audio(&mut self, first: u64, format: InputFormat, pcm: &[i16]) -> bool {
        if self.state.unavailable(&self.cancel) {
            return false;
        }
        let channels = usize::from(format.channels);
        let end = first + (pcm.len() / channels) as u64;
        if !(first..=end).contains(&self.source_end) {
            return false;
        }
        let offset = (self.source_end - first) as usize * channels;
        self.source_end = end;
        let fresh = self.resampler.accept(format, &pcm[offset..]);
        fresh.is_empty() || self.requests.try_send(Request::Audio(fresh)).is_ok()
    }

    pub(crate) fn finish(mut self) {
        #[cfg(test)]
        {
        let tail = self.resampler.finish();
        if !tail.is_empty() && self.requests.try_send(Request::Audio(tail)).is_err() {
            return;
        }
        }
        self.finished = self.requests.try_send(Request::End).is_ok();
    }
}

impl SpeakerWords {
    pub(crate) fn prioritize_speech(&self) -> SpeechPriority<'_> {
        self.speech_busy.store(true, Ordering::Release);
        SpeechPriority(&self.speech_busy)
    }

    pub(crate) fn committed(&self, end: u64) {
        self.committed.store(end, Ordering::Release);
    }

    pub(crate) fn words(&self, words: Vec<SpeakerWord>) -> bool {
        let queued = words.is_empty() || (words.len() <= 2048 && self.requests.try_send(Request::Words(words)).is_ok());
        if !queued {
            self.state.word_gap.store(true, Ordering::Release);
        }
        queued
    }

    pub(crate) fn draft(&self, words: Vec<SpeakerWord>) {
        if !words.is_empty() {
            let _ = self.requests.try_send(Request::Draft(words));
        }
    }
}

impl Drop for CaptureSpeakers {
    fn drop(&mut self) {
        if !self.finished {
            self.state.failed.store(true, Ordering::Release);
            self.cancel.request();
        }
    }
}

fn unavailable() -> io::Error {
    io::Error::other("Incremental speaker evidence is unavailable.")
}

fn run(
    factory: &dyn Factory,
    model: &Path,
    receive: Receiver<Request>,
    cancel: Cancellation,
    presentation: Arc<Presentation>,
    state: &WorkerState,
    speech_busy: &AtomicBool,
    metrics: &SpeakerMetrics,
    timeout: Duration,
) -> io::Result<Vec<SpeakerSegment>> {
    let admission = Instant::now() + Duration::from_secs(1);
    let _slot = loop {
        cancel.check()?;
        match speaker_slot() {
            Ok(slot) => break slot,
            Err(error) if Instant::now() >= admission => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    };
    let (capabilities, mut stream) = state.call(timeout, || {
        let capabilities = factory.capabilities();
        if capabilities.delivery != Delivery::Streaming {
            return Err(unavailable());
        }
        factory.start(model, cancel.clone()).map(|stream| (capabilities, stream))
    })?;
    let mut attribution = Attribution { presentation: Some(presentation), ..Attribution::default() };
    let mut source = None;
    let mut ended = false;
    let outcome = (|| loop {
        cancel.check()?;
        match receive.recv_timeout(Duration::from_millis(10)) {
            Ok(Request::Source(reader, format)) => source = Some(AudioFollower::new(reader, format, metrics)),
            #[cfg(test)]
            Ok(Request::Audio(pcm)) => {
                let audio = Duration::from_secs_f64(pcm.len() as f64 / RATE as f64);
                let started = Instant::now();
                let result = state.call(timeout, || attribution.push(&mut *stream, capabilities, &pcm))?;
                metrics.consumed_frames.fetch_add(pcm.len() as u64, Ordering::AcqRel);
                metrics.processed_frames.fetch_add(pcm.len() as u64, Ordering::AcqRel);
                metrics.observe(audio, started.elapsed());
                result
            }
            Ok(Request::Words(words)) => {
                if words.len() > 2048 - attribution.pending.len() {
                    return Err(unavailable());
                }
                attribution.pending.extend(words);
                attribution.drain(false)?;
            }
            Ok(Request::Draft(words)) => {
                attribution.draft = Some(words);
                attribution.drain(false)?;
            }
            Ok(Request::End) => ended = true,
            Err(RecvTimeoutError::Timeout) => {
                let ready = state.call(timeout, || stream.poll());
                if !ready.is_empty() {
                    attribution.append(ready, attribution.accepted, capabilities.live_lag_frames)?;
                    attribution.drain(false)?;
                }
            }
            Err(RecvTimeoutError::Disconnected) if ended => {}
            Err(RecvTimeoutError::Disconnected) => return Err(unavailable()),
        }
        if !speech_busy.load(Ordering::Acquire)
            && let Some(audio) = &mut source
            && !state.call(timeout, || audio.read(&mut attribution, &mut *stream, capabilities))?
        {
            source = None;
        }
        if ended && source.is_none() {
            if state.word_gap.load(Ordering::Acquire) {
                return Err(io::Error::other("Speaker word updates were incomplete."));
            }
            return state.call(timeout, || attribution.finish(&mut *stream, capabilities));
        }
    })();
    if outcome.is_err() {
        state.failed.store(true, Ordering::Release);
        stream.cancel();
    }
    outcome
}

struct AudioFollower<'a> {
    reader: PcmFollower,
    format: InputFormat,
    bytes: Vec<u8>,
    pcm: Vec<i16>,
    carry: usize,
    resampler: Resampler,
    metrics: &'a SpeakerMetrics,
}

impl<'a> AudioFollower<'a> {
    fn new(reader: PcmFollower, format: InputFormat, metrics: &'a SpeakerMetrics) -> Self {
        let frame_bytes = usize::from(format.channels) * 2;
        let frames = (format.sample_rate as usize / 50).max(1).min((64 * 1024 / frame_bytes).max(1));
        Self { reader, format, bytes: vec![0; frames * frame_bytes], pcm: Vec::new(), carry: 0, resampler: Resampler::default(), metrics }
    }

    fn read(&mut self, attribution: &mut Attribution, stream: &mut dyn Backend, capabilities: Capabilities) -> io::Result<bool> {
        let Some(count) = self.reader.read_ready(&mut self.bytes[self.carry..])? else {
            return Ok(true);
        };
        if count == 0 {
            if self.carry != 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            attribution.push(stream, capabilities, &self.resampler.finish())?;
            return Ok(false);
        }
        let end = self.carry + count;
        let frame_bytes = usize::from(self.format.channels) * 2;
        let aligned = end - end % frame_bytes;
        self.metrics
            .consumed_frames
            .fetch_add((aligned / frame_bytes) as u64, Ordering::AcqRel);
        self.pcm.clear();
        self.pcm.extend(self.bytes[..aligned].chunks_exact(2).map(|p| i16::from_le_bytes([p[0], p[1]])));
        let mono = self.resampler.accept(self.format, &self.pcm);
        if !mono.is_empty() {
            // The arrival wait is not processing time. Time only the push/poll work this window
            // actually costs, so a quiet source does not look like a slow speaker stage.
            let started = Instant::now();
            attribution.push(stream, capabilities, &mono)?;
            let elapsed = started.elapsed();
            self.metrics
                .processed_frames
                .fetch_add(mono.len() as u64, Ordering::AcqRel);
            self.metrics
                .observe(Duration::from_secs_f64(mono.len() as f64 / RATE as f64), elapsed);
        }
        self.bytes.copy_within(aligned..end, 0);
        self.carry = end - aligned;
        Ok(true)
    }
}

fn speaker_slot() -> io::Result<std::sync::MutexGuard<'static, ()>> {
    match SPEAKER_SLOT.try_lock() {
        Ok(slot) => Ok(slot),
        Err(std::sync::TryLockError::Poisoned(slot)) => Ok(slot.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => Err(unavailable()),
    }
}

impl ReplayWords {
    fn label(
        self,
        root: &Path,
        take: &str,
        model: &Path,
        cancel: &Cancellation,
        progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.source.check(root, take)?;
        let mut recovered = Store::open(root)?.recover(take)?;
        let summary = recovered.summary();
        let format = InputFormat {
            sample_rate: summary.format.sample_rate,
            channels: summary.format.channels,
        };
        let mut attribution = Attribution::default();
        let words = speaker_words(&self.words, 0, summary.frames, format.sample_rate);
        // Only enqueue words near the current audio. Far-future words must not force the rolling attributor to evict early, unresolved words.
        let mut words = words.into_iter().peekable();
        let _slot = speaker_slot()?;
        let factory = backend::selected().ok_or_else(unavailable)?;
        let capabilities = factory.capabilities();
        let mut stream = factory.start(model, cancel.clone())?;
        let mut resampler = Resampler::default();
        let mut buffered = Vec::new();
        let frame_bytes = u64::from(summary.format.channels) * 2;
        let total_frames = summary.frames;
        let mut completed_frames = 0;
        recovered.visit(|record| {
            cancel.check()?;
            if let Record::Pcm(bytes) = record {
                completed_frames = (completed_frames + bytes.len() as u64 / frame_bytes).min(total_frames);
                let pcm: Vec<_> = bytes
                    .chunks_exact(2)
                    .map(|p| i16::from_le_bytes([p[0], p[1]]))
                    .collect();
                buffered.extend(resampler.accept(format, &pcm));
                let full = buffered.len() / MAX_SPEAKER_PUSH * MAX_SPEAKER_PUSH;
                push_replay(&mut attribution, &mut *stream, capabilities, &buffered[..full], &mut words)?;
                buffered.drain(..full);
                if let Some(progress) = progress {
                    progress(completed_frames, total_frames);
                }
            }
            Ok(())
        })?;
        buffered.extend(resampler.finish());
        push_replay(&mut attribution, &mut *stream, capabilities, &buffered, &mut words)?;
        if let Some(progress) = progress {
            progress(total_frames, total_frames);
        }
        attribution.pending.extend(words);
        let spans = attribution.finish(&mut *stream, capabilities)?;
        self.source.check(root, take)?;
        Ok(spans)
    }
}

fn push_replay(
    attribution: &mut Attribution,
    stream: &mut (dyn Backend + Send),
    capabilities: Capabilities,
    pcm: &[i16],
    words: &mut std::iter::Peekable<impl Iterator<Item = SpeakerWord>>,
) -> io::Result<()> {
    for block in pcm.chunks(MAX_SPEAKER_PUSH) {
        let end_ms = (attribution.accepted + block.len() as u64) / 16;
        while words.peek().is_some_and(|word| word.start_ms < end_ms) {
            attribution.pending.push_back(words.next().unwrap());
        }
        attribution.push(stream, capabilities, block)?;
    }
    Ok(())
}

pub(crate) fn label_import_pcm(
    model: &Path,
    cancel: &Cancellation,
    format: InputFormat,
    frames: u64,
    words: &[TimedWord],
    progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
    input: impl FnOnce(&mut (dyn FnMut(&[i16]) -> io::Result<()> + Send)) -> io::Result<()>,
) -> io::Result<Vec<SpeakerSegment>> {
    let _slot = speaker_slot()?;
    let factory = backend::selected().ok_or_else(unavailable)?;
    let capabilities = factory.capabilities();
    let mut stream = factory.start(model, cancel.clone())?;
    let mut attribution = Attribution::default();
    let mut words = speaker_words(words, 0, frames, format.sample_rate).into_iter().peekable();
    let mut resampler = Resampler::default();
    let mut completed = 0;
    input(&mut |pcm| {
        cancel.check()?;
        let mono = resampler.accept(format, pcm);
        push_replay(&mut attribution, &mut *stream, capabilities, &mono, &mut words)?;
        completed = (completed + (pcm.len() as u64 / u64::from(format.channels))).min(frames);
        if let Some(progress) = progress {
            progress(completed, frames);
        }
        Ok(())
    })?;
    push_replay(&mut attribution, &mut *stream, capabilities, &resampler.finish(), &mut words)?;
    attribution.pending.extend(words);
    attribution.finish(&mut *stream, capabilities)
}

pub(crate) fn speaker_words(
    words: &[TimedWord],
    first: u64,
    limit: u64,
    rate: u32,
) -> Vec<SpeakerWord> {
    let ms = |frame: u64| frame.saturating_mul(1000) / u64::from(rate);
    words
        .iter()
        .enumerate()
        .filter_map(|(i, word)| {
            let mut piece = word.text.as_str();
            if i == 0 {
                piece = piece.trim_start();
            }
            if i + 1 == words.len() {
                piece = piece.trim_end();
            }
            if piece.is_empty() {
                return None;
            }
            let start_ms = ms(first + u64::from(word.start_frame));
            let next_ms = words
                .get(i + 1)
                .map_or(ms(limit), |next| ms(first + u64::from(next.start_frame)));
            // Older workers supply only starts. As on Mobile, infer a bounded interval if a usable word end is unavailable.
            let end_ms = word
                .end_frame
                .map(|end| ms(first + u64::from(end)))
                .unwrap_or_else(|| next_ms.min(start_ms + MAX_INFERRED_WORD_MS))
                .max(start_ms + 1);
            Some(SpeakerWord {
                start_ms,
                end_ms,
                text: piece.to_owned(),
                journal_boundary: 0,
            })
        })
        .collect()
}

#[derive(Default)]
struct Attribution {
    rows: Vec<[f32; SPEAKER_CHANNELS]>,
    first: u64,
    pending: VecDeque<SpeakerWord>,
    spans: Vec<SpeakerSegment>,
    initial: InitialSpeaker,
    accepted: u64,
    presentation: Option<Arc<Presentation>>,
    activity: ActivityFilter,
    draft: Option<Vec<SpeakerWord>>,
}

impl Attribution {
    fn push(&mut self, stream: &mut dyn Backend, capabilities: Capabilities, pcm: &[i16]) -> io::Result<()> {
        for block in pcm.chunks(MAX_SPEAKER_PUSH) {
            self.accepted += block.len() as u64;
            stream.push(block)?;
            let rows = stream.poll();
            let changed = !rows.is_empty();
            self.append(rows, self.accepted, capabilities.live_lag_frames)?;
            if changed {
                self.drain(false)?;
            }
        }
        Ok(())
    }

    fn finish(
        mut self,
        stream: &mut dyn Backend,
        capabilities: Capabilities,
    ) -> io::Result<Vec<SpeakerSegment>> {
        stream.finish()?;
        self.append(stream.poll(), self.accepted, capabilities.final_lag_frames)?;
        self.finish_clock(self.accepted);
        self.drain(true)?;
        Ok(self.spans)
    }
    fn append(
        &mut self,
        rows: Vec<[f32; SPEAKER_CHANNELS]>,
        accepted: u64,
        limit: u64,
    ) -> io::Result<()> {
        let next = (self.first + self.rows.len() as u64 + rows.len() as u64) * 160;
        if rows.len() > HISTORY
            || rows.iter().flatten().any(|probability| !(0.0..=1.0).contains(probability))
            || !accepted.checked_sub(next).is_some_and(|lag| lag <= limit)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Speaker probabilities do not cover the acknowledged audio clock.",
            ));
        }
        self.initial
            .observe(self.first + self.rows.len() as u64, &rows);
        if let Some(presentation) = &self.presentation {
            presentation.publish_activity(self.activity.observe(&rows));
        }
        self.rows.extend(rows);
        let remove = self.rows.len().saturating_sub(HISTORY);
        self.rows.drain(..remove);
        self.first += remove as u64;
        Ok(())
    }

    fn finish_clock(&mut self, accepted: u64) {
        let observed = (self.first + self.rows.len() as u64) * 160;
        if let Some(tail) = accepted.checked_sub(observed).filter(|tail| *tail <= 256)
            && let Some(&last) = self.rows.last()
        {
            self.rows
                .extend(std::iter::repeat_n(last, tail.div_ceil(160) as usize));
        }
    }

    fn drain(&mut self, eof: bool) -> io::Result<()> {
        if self.pending.is_empty() && self.draft.is_none() {
            return Ok(());
        }
        let timeline = SpeakerTimeline::new(&self.rows, self.first)?.with_initial(&self.initial);
        let end_ms = (self.first + self.rows.len() as u64) * 10;
        let mut caption: Option<LiveSpeakerCaption> = None;
        while let Some(word) = self.pending.front() {
            let previous = self.spans.last().and_then(|span| span.speaker);
            let interval = word.start_ms..word.end_ms;
            let lexical = word.text.chars().any(char::is_alphanumeric);
            let direct = if !lexical {
                previous
            } else if word.end_ms.saturating_add(LOOKAHEAD_MS) <= end_ms {
                timeline.direct(interval.clone(), previous)
            } else {
                None
            };
            let ready = eof || word.end_ms.saturating_add(BRIDGE_LOOKAHEAD_MS) <= end_ms;
            if !ready && direct.is_none() && self.pending.len() <= 8192 {
                break;
            }
            let word = self.pending.pop_front().unwrap();
            let speaker = direct.or_else(|| {
                (ready && lexical)
                    .then(|| timeline.speaker(interval, previous, false))
                    .flatten()
            });
            if lexical && let Some(presentation) = &self.presentation {
                presentation.reconcile(&word, direct.or(speaker));
                // Live display uses direct evidence only. A replay may justify additional context-based labels.
                let preview = caption.get_or_insert_with(|| LiveSpeakerCaption {
                    speaker: direct,
                    text: String::new(),
                    journal_boundary: word.journal_boundary,
                    provisional: false,
                });
                if preview.speaker != direct {
                    preview.speaker = direct;
                    preview.text.clear();
                }
                preview.text.push_str(&word.text);
                preview.journal_boundary = preview.journal_boundary.max(word.journal_boundary);
            }
            let start_ms = self
                .spans
                .last()
                .map_or(word.start_ms, |span| span.start_ms.max(word.start_ms));
            let end_ms = word.end_ms.max(start_ms + 1);
            if let Some(last) = self.spans.last_mut()
                && last.speaker == speaker
            {
                last.end_ms = last.end_ms.max(end_ms);
                last.text.push_str(&word.text);
                continue;
            }
            self.spans.push(SpeakerSegment {
                start_ms,
                end_ms,
                speaker,
                text: word.text,
            });
        }
        if let Some(presentation) = &self.presentation {
            if let Some(mut caption) = caption {
                let trimmed = caption.text.trim();
                let first = trimmed.char_indices().rev().nth(95).map_or(0, |(first, _)| first);
                caption.text = trimmed[first..].to_owned();
                presentation.publish_accepted(caption);
            }
            if let Some(words) = &self.draft
                && words.last().is_some_and(|word| word.end_ms <= end_ms)
                && presentation.publish_draft(words, &timeline)
            {
                self.draft = None;
            }
        }
        Ok(())
    }
}

/// Mobile's phase-preserving linear converter, using integer source coordinates so a long take does not accumulate drift.
#[derive(Default)]
struct Resampler {
    frames: u64,
    next: u64,
    previous: i32,
    step: u64,
}

impl Resampler {
    fn accept(&mut self, format: InputFormat, pcm: &[i16]) -> Vec<i16> {
        let channels = usize::from(format.channels);
        let step = u64::from(format.sample_rate);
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

    fn finish(&mut self) -> Vec<i16> {
        let mut tail = Vec::new();
        while self.next < self.frames * RATE {
            tail.push(self.previous as i16);
            self.next += self.step;
        }
        tail
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_pcm_preserves_resampling_clock() {
        let format = InputFormat {
            sample_rate: 44_100,
            channels: 2,
        };
        let pcm: Vec<i16> = (0..1000).flat_map(|i| [4 * i, 2 * i]).collect();
        let whole = Resampler::default().accept(format, &pcm);
        let mut streamer = Resampler::default();
        let split: Vec<_> = pcm
            .chunks(14)
            .flat_map(|chunk| streamer.accept(format, chunk))
            .collect();
        assert_eq!(split, whole);
        assert_eq!(whole.len(), 363);
        assert_eq!(&whole[..4], &[0, 8, 16, 24]);
    }

    #[test]
    fn speaker_cache_only_receives_previously_unseen_pcm() {
        let (requests, receive) = mpsc::sync_channel(2);
        let mut capture = CaptureSpeakers {
            requests,
            cancel: Cancellation::default(),
            resampler: Resampler::default(),
            source_end: 0,
            finished: false,
            committed: Arc::default(),
            state: Arc::default(),
            speech_busy: Arc::default(),
        };
        let format = InputFormat {
            sample_rate: 16_000,
            channels: 1,
        };
        let audio: Vec<i16> = (0..210).collect();
        assert!(capture.audio(0, format, &audio[..110]));
        assert!(capture.audio(90, format, &audio[90..]));
        assert!(!capture.audio(212, format, &[0, 0]));
        assert!(
            matches!(receive.recv().unwrap(), Request::Audio(samples) if samples == audio[..110])
        );
        assert!(
            matches!(receive.recv().unwrap(), Request::Audio(samples) if samples == audio[110..])
        );
    }

    #[test]
    fn speaker_rows_must_follow_the_acknowledged_clock() {
        let mut attribution = Attribution::default();
        assert!(
            attribution
                .append(vec![[0.0; SPEAKER_CHANNELS]; 2], 320, 16_896)
                .is_ok()
        );
        assert!(
            attribution
                .append(vec![[0.0; SPEAKER_CHANNELS]; 1], 320, 16_896)
                .is_err()
        );
        assert!(attribution.append(Vec::new(), 20_000, 16_896).is_err());
        assert!(attribution.append(Vec::new(), 577, 256).is_err());
        assert!(attribution.append(Vec::new(), 576, 256).is_ok());
    }

    #[test]
    fn equal_text_cannot_replace_the_take_scoped_publication_proof() {
        let pending = LiveSpeakerResult::without_worker_for_test("take-expected");
        let proof = pending.proof();
        assert!(!pending.owns_transcript("take-expected"));
        proof.published("take-unrelated");
        assert!(!pending.owns_transcript("take-expected"));
        proof.published("take-expected");
        assert!(pending.owns_transcript("take-expected"));
        assert!(!pending.owns_transcript("take-unrelated"));
    }

    #[cfg(windows)]
    #[test]
    fn replay_rejects_a_different_journal_with_the_same_length_and_times() {
        use std::{fs, os::windows::fs::FileTimesExt};

        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let mut writer = store
            .start(
                "replay",
                capture_store::PcmFormat {
                    sample_rate: 16_000,
                    channels: 1,
                },
            )
            .unwrap();
        writer.append_pcm(&[123; 160]).unwrap();
        writer.finish().unwrap();
        let source = SpeakerSource::read(root.path(), "replay").unwrap();
        let path = root.path().join("capture-replay.ulc");
        let original = fs::metadata(&path).unwrap();
        let moved = root.path().join("first-journal.ulc");
        fs::rename(&path, &moved).unwrap();
        fs::copy(&moved, &path).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_created(original.created().unwrap())
                    .set_modified(original.modified().unwrap()),
            )
            .unwrap();
        assert!(source.check(root.path(), "replay").is_err());
    }
}
#[cfg(test)]
pub(crate) mod backend_tests {
    use super::*;

    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    enum TestBehavior {
        AlternateCadence,
        BrokenPipe,
        Panic,
        Hang(Receiver<()>),
    }

    struct TestFactory(Mutex<Option<TestBehavior>>);

    pub(crate) fn broken_pipe_factory() -> impl Factory {
        TestFactory(Mutex::new(Some(TestBehavior::BrokenPipe)))
    }

    #[test]
    fn final_replay_waits_for_slow_live_cleanup() {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path();
        let store = Store::open(root).unwrap();
        let recorder = store.start("slow-replay", capture_store::PcmFormat { sample_rate: 16_000, channels: 1 }).unwrap();
        recorder.finish().unwrap();
        let source = SpeakerSource::read(root, "slow-replay").unwrap();
        std::fs::rename(root.join("capture-slow-replay.ulc"), root.join("original.ulc")).unwrap();
        let (send, receive) = mpsc::channel();
        let mut live = LiveSpeakerResult::without_worker_for_test("slow-replay");
        live.result = receive;
        live.worker = Some(thread::spawn(move || {
            thread::sleep(Duration::from_millis(1200));
            let _ = send.send(Ok(Vec::new()));
        }));
        let error = live.label_replay(root, "slow-replay", ReplayWords { source, words: Vec::new() }, &Cancellation::default(), None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "replay must reach source validation after cleanup: {error}");
    }

    pub(crate) struct TimedVoiceFixture { frames: usize, flushed: usize, observed: Arc<AtomicU64> }

    impl Factory for TimedVoiceFixture {
        fn capabilities(&self) -> Capabilities {
            Capabilities { delivery: Delivery::Streaming, live_lag_frames: 159, final_lag_frames: 159 }
        }

        fn start(&self, _: &Path, _: Cancellation) -> io::Result<Box<dyn Backend + Send>> {
            Ok(Box::new(Self { frames: 0, flushed: 0, observed: Arc::clone(&self.observed) }))
        }
    }

    impl TimedVoiceFixture {
        pub(crate) fn new() -> (Self, Arc<AtomicU64>) {
            let observed = Arc::new(AtomicU64::new(0));
            (Self { frames: 0, flushed: 0, observed: Arc::clone(&observed) }, observed)
        }
    }

    impl Backend for TimedVoiceFixture {
        fn push(&mut self, pcm: &[i16]) -> io::Result<()> {
            self.frames += pcm.len();
            self.observed.store(self.frames as u64, Ordering::Release);
            Ok(())
        }

        fn poll(&mut self) -> Vec<backend::Observation> {
            let end = self.frames / 160;
            (std::mem::replace(&mut self.flushed, end)..end).map(|row| {
                let mut activity = [0.0; SPEAKER_CHANNELS];
                activity[usize::from(row >= 1000)] = 0.95;
                activity
            }).collect()
        }

        fn finish(&mut self) -> io::Result<()> { Ok(()) }
        fn cancel(&mut self) {}
    }

    #[test]
    fn a_full_word_queue_marks_labels_unavailable_without_clearing_speaker_activity() {
        let result = LiveSpeakerResult::without_worker_for_test("take-word-pressure");
        result.presentation.publish_activity(2);
        let (send, _recv) = mpsc::sync_channel(0);
        let words = SpeakerWords {
            requests: send, committed: Arc::default(), speech_busy: Arc::default(), state: Arc::clone(&result.state),
        };
        assert!(!words.words(vec![SpeakerWord { start_ms: 10, end_ms: 200, text: "hello".into(), journal_boundary: 320 }]));
        assert!(result.word_labels_unavailable());
        assert_eq!(result.activity(), SpeakerActivity::Speaking(2));
        assert!(result.caption().is_none());
    }

    struct TestBackend {
        behavior: TestBehavior,
        frames: usize,
        defer_observations: bool,
    }

    impl Factory for TestFactory {
        fn capabilities(&self) -> Capabilities {
            Capabilities { delivery: Delivery::Streaming, live_lag_frames: 12_800, final_lag_frames: 0 }
        }

        fn start(&self, _: &Path, _: Cancellation) -> io::Result<Box<dyn Backend + Send>> {
            Ok(Box::new(TestBackend {
                behavior: self.0.lock().unwrap().take().unwrap(), frames: 0, defer_observations: true,
            }))
        }
    }

    impl Backend for TestBackend {
        fn push(&mut self, pcm: &[i16]) -> io::Result<()> {
            self.frames += pcm.len();
            if self.frames <= 6400 {
                return Ok(());
            }
            match &self.behavior {
                TestBehavior::AlternateCadence => Ok(()),
                TestBehavior::BrokenPipe => Err(io::ErrorKind::BrokenPipe.into()),
                TestBehavior::Panic => panic!("controlled speaker panic"),
                TestBehavior::Hang(release) => {
                    let _ = release.recv();
                    Err(io::ErrorKind::Interrupted.into())
                }
            }
        }

        fn poll(&mut self) -> Vec<backend::Observation> {
            if self.frames < 12_800 {
                return Vec::new();
            }
            if std::mem::take(&mut self.defer_observations) {
                return Vec::new();
            }
            let rows = std::mem::take(&mut self.frames) / 160;
            let mut observed = [0.0; SPEAKER_CHANNELS];
            observed[3] = 0.99;
            vec![observed; rows]
        }

        fn finish(&mut self) -> io::Result<()> { Ok(()) }
        fn cancel(&mut self) {}
    }

    #[test]
    fn speaker_backend_isolation_and_alternate_cadence() {
        let _serial = SERIAL.lock().unwrap();
        fn await_condition(mut ready: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !ready() {
                assert!(Instant::now() < deadline, "speaker fixture did not reach its expected state");
                thread::yield_now();
            }
        }

        let (unblock, hang) = mpsc::channel();
        let format = InputFormat { sample_rate: 16_000, channels: 1 };
        let audio = vec![1; 6400];
        for (behavior, succeeds, hangs) in [
            (TestBehavior::AlternateCadence, true, false),
            (TestBehavior::BrokenPipe, false, false),
            (TestBehavior::Panic, false, false),
            (TestBehavior::Hang(hang), false, true),
        ] {
            let (mut capture, mut result) = CaptureSpeakers::start_with(
                "fake", PathBuf::new(), TestFactory(Mutex::new(Some(behavior))), Duration::from_millis(200),
            ).unwrap();
            assert!(capture.word_output().words(vec![SpeakerWord {
                start_ms: 0, end_ms: 350, text: "accepted words".into(), journal_boundary: 1,
            }]));
            result.committed.store(1, Ordering::Release);
            assert!(capture.audio(0, format, &audio));
            assert!(capture.audio(6400, format, &audio));
            if succeeds {
                await_condition(|| result.caption().is_some());
                assert_eq!(result.caption().unwrap().speaker, Some(4));
                let progress = result.progress();
                assert!(progress.consumed_frames >= 12_800, "{progress:?}");
                assert!(progress.processed_frames >= 12_800, "{progress:?}");
                assert!(progress.audio_per_wall > 0.0, "{progress:?}");
                assert_eq!(progress.skipped_frames, 0);
                capture.finish();
            } else {
                await_condition(|| result.unavailable());
                assert!(result.caption().is_none());
                // A failed worker cannot stall a producer. Fill its bounded
                // queue while the hung fixture is still blocked in inference.
                for block in 2..12 {
                    let _ = capture.audio(block * 6400, format, &audio);
                }
                drop(capture);
                if hangs {
                    unblock.send(()).unwrap();
                }
            }
            result.worker.take().unwrap().join().unwrap();
        }
    }

    #[test]
    #[ignore = "diagnostic wall-clock comparison on synthetic 10 ms chunks"]
    fn speaker_boundary_processing_cost() {
        use std::hint::black_box;

        struct Probe {
            done: Option<SyncSender<()>>,
            ready: bool,
        }
        impl Backend for Probe {
            fn push(&mut self, pcm: &[i16]) -> io::Result<()> {
                self.ready = !black_box(pcm).is_empty();
                Ok(())
            }
            fn poll(&mut self) -> Vec<backend::Observation> {
                if !std::mem::take(&mut self.ready) {
                    return Vec::new();
                }
                if let Some(done) = &self.done {
                    let _ = done.try_send(());
                }
                vec![[0.0; SPEAKER_CHANNELS]]
            }
            fn finish(&mut self) -> io::Result<()> { Ok(()) }
            fn cancel(&mut self) {}
        }
        struct ProbeFactory(SyncSender<()>);
        impl Factory for ProbeFactory {
            fn capabilities(&self) -> Capabilities {
                Capabilities { delivery: Delivery::Streaming, live_lag_frames: 0, final_lag_frames: 0 }
            }
            fn start(&self, _: &Path, _: Cancellation) -> io::Result<Box<dyn Backend + Send>> {
                Ok(Box::new(Probe { done: Some(self.0.clone()), ready: false }))
            }
        }

        const CALLS: u64 = 10_000;
        let _serial = SERIAL.lock().unwrap();
        let pcm = [1; 160];
        let mut direct = Probe { done: None, ready: false };
        let start = Instant::now();
        for _ in 0..CALLS {
            direct.push(&pcm).unwrap();
            black_box(direct.poll());
        }
        let plain = start.elapsed();
        let mut adapted = black_box(Box::new(direct) as Box<dyn Backend + Send>);
        let start = Instant::now();
        for _ in 0..CALLS {
            adapted.push(&pcm).unwrap();
            black_box(adapted.poll());
        }
        let dispatch = start.elapsed();
        let format = InputFormat { sample_rate: 16_000, channels: 1 };
        let (done, ready) = mpsc::sync_channel(1);
        let (mut capture, mut result) = CaptureSpeakers::start_with(
            "probe", PathBuf::new(), ProbeFactory(done), LIVE_CALL_TIMEOUT,
        ).unwrap();
        assert!(capture.audio(0, format, &pcm));
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        for index in 1..=CALLS {
            assert!(capture.audio(index * 160, format, &pcm));
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        let supervised = start.elapsed();
        capture.finish();
        result.worker.take().unwrap().join().unwrap();
        eprintln!("{CALLS} synthetic 10 ms chunks: direct {plain:.3?}; trait {dispatch:.3?}; supervised round trip {supervised:.3?}");
    }
}
