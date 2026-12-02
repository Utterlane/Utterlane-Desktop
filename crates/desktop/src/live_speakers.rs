use crate::{
    recording::tracks::release::{Stamp, journal_path, part_stamps},
    speaker_timeline::{InitialSpeaker, SpeakerTimeline},
    transcription::PinnedSpeaker,
};
use capture_store::{Record, Store};
use local_asr::{
    Cancellation, MODEL_CATALOG, ModelKind, SpeakerSegment, TimedWord,
    speaker_stream::{MAX_SPEAKER_PUSH, SPEAKER_CHANNELS, SpeakerStream, bundled_speaker_stream},
};
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Duration,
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
    Audio(Vec<i16>),
    Words(Vec<SpeakerWord>),
    End,
}

/// A separate optional worker; the capture and recognition writers never wait on this queue.
pub struct CaptureSpeakers {
    requests: SyncSender<Request>,
    cancel: Cancellation,
    resampler: Resampler,
    source_end: u64,
    finished: bool,
    committed: Arc<AtomicU64>,
}

pub struct LiveSpeakerResult {
    result: Receiver<io::Result<Vec<SpeakerSegment>>>,
    cancel: Cancellation,
    proof: LiveSpeakerProof,
    worker: Option<thread::JoinHandle<()>>,
    model: PathBuf,
    caption: Arc<Mutex<Option<LiveSpeakerCaption>>>,
    committed: Arc<AtomicU64>,
}

#[derive(Clone, Debug)]
pub struct LiveSpeakerCaption {
    pub speaker: Option<u8>,
    pub text: String,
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

#[derive(Debug, PartialEq, Eq)]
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
        self.cancel.cancel();
    }
}

impl LiveSpeakerResult {
    #[cfg(test)]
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
            caption: Arc::default(),
            committed: Arc::default(),
        }
    }

    /// Only settled attribution from already-committed words. Never wait for speaker inference or queue text for the UI.
    pub fn caption(&self) -> Option<LiveSpeakerCaption> {
        self.caption.lock().ok()?.as_ref()
            .filter(|caption| caption.journal_boundary <= self.committed.load(Ordering::Acquire))
            .cloned()
    }

    pub fn proof(&self) -> LiveSpeakerProof {
        self.proof.clone()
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

    pub(crate) fn label_replay(
        self,
        root: &Path,
        take: &str,
        replay: ReplayWords,
        cancel: &Cancellation,
    ) -> io::Result<Vec<SpeakerSegment>> {
        let model = self.model.clone();
        self.cancel_and_join();
        replay.label(root, take, &model, cancel)
    }

    pub fn cancel_and_join(mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    pub(crate) fn wait(self, cancel: &Cancellation) -> io::Result<Vec<SpeakerSegment>> {
        let result = loop {
            if let Err(error) = cancel.check() {
                break Err(error);
            }
            match self.result.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Disconnected) => break Err(unavailable()),
                Err(RecvTimeoutError::Timeout) => (),
            }
        };
        self.cancel_and_join();
        result
    }
}

#[cfg(test)]
#[test]
fn pending_speaker_text_is_not_visible_before_its_journal_commit() {
    let result = LiveSpeakerResult::without_worker_for_test("take-pending");
    *result.caption.lock().unwrap() = Some(LiveSpeakerCaption {
        speaker: Some(2),
        text: "pending words".into(),
        journal_boundary: 320,
    });
    assert!(result.caption().is_none());
    result.committed.store(319, Ordering::Release);
    assert!(result.caption().is_none());
    result.committed.store(320, Ordering::Release);
    assert_eq!(result.caption().unwrap().text, "pending words");
}

impl CaptureSpeakers {
    pub fn start(take_id: &str, model: PathBuf) -> Option<(Self, LiveSpeakerResult)> {
        let worker = bundled_speaker_stream()?;
        let (requests, receive) = mpsc::sync_channel(8);
        let (send, result) = mpsc::channel();
        let cancel = Cancellation::default();
        let worker_cancel = cancel.clone();
        let worker_model = model.clone();
        let caption = Arc::new(Mutex::new(None));
        let worker_caption = Arc::clone(&caption);
        let committed = Arc::new(AtomicU64::new(0));
        let worker = thread::Builder::new()
            .name("utterlane-live-speakers".into())
            .spawn(move || {
                let _ = send.send(run(&worker, &worker_model, receive, worker_cancel, worker_caption));
            })
            .ok()?;
        Some((
            Self {
                requests,
                cancel: cancel.clone(),
                resampler: Resampler::default(),
                source_end: 0,
                finished: false,
                committed: Arc::clone(&committed),
            },
            LiveSpeakerResult {
                result,
                cancel,
                worker: Some(worker),
                model,
                caption,
                committed,
                proof: LiveSpeakerProof {
                    job_id: format!("take-{take_id}"),
                    published: Arc::new(AtomicBool::new(false)),
                    replay: Arc::default(),
                },
            },
        ))
    }

    pub(crate) fn committed_watermark(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.committed)
    }

    /// ASR reads back context to reconcile words; Sortformer already owns that history.
    pub(crate) fn audio(&mut self, first: u64, format: InputFormat, pcm: &[i16]) -> bool {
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

    pub(crate) fn words(&self, words: Vec<SpeakerWord>) -> bool {
        words.is_empty() || self.requests.try_send(Request::Words(words)).is_ok()
    }

    pub(crate) fn finish(mut self) {
        let tail = self.resampler.finish();
        if !tail.is_empty() && self.requests.try_send(Request::Audio(tail)).is_err() {
            return;
        }
        self.finished = self.requests.try_send(Request::End).is_ok();
    }
}

impl Drop for CaptureSpeakers {
    fn drop(&mut self) {
        if !self.finished {
            self.cancel.cancel();
        }
    }
}

fn unavailable() -> io::Error {
    io::Error::other("Incremental speaker evidence is unavailable.")
}

fn run(
    worker: &Path,
    model: &Path,
    receive: Receiver<Request>,
    cancel: Cancellation,
    caption: Arc<Mutex<Option<LiveSpeakerCaption>>>,
) -> io::Result<Vec<SpeakerSegment>> {
    let (pin, mut stream) = open_stream(worker, model, &cancel)?;
    let mut attribution = Attribution { caption: Some(caption), ..Attribution::default() };
    loop {
        cancel.check()?;
        match receive.recv_timeout(Duration::from_millis(25)) {
            Ok(Request::Audio(pcm)) => attribution.push(&mut stream, &pcm)?,
            Ok(Request::Words(words)) => {
                attribution.pending.extend(words);
                attribution.drain(false)?;
            }
            Ok(Request::End) => return attribution.finish(&mut stream, &pin),
            Err(RecvTimeoutError::Timeout) => (),
            Err(RecvTimeoutError::Disconnected) => return Err(unavailable()),
        }
    }
}

fn open_stream(
    worker: &Path,
    model: &Path,
    cancel: &Cancellation,
) -> io::Result<(PinnedSpeaker, SpeakerStream)> {
    let artifact = MODEL_CATALOG
        .iter()
        .find(|model| model.kind == ModelKind::Speaker)
        .ok_or_else(unavailable)?;
    let pin = PinnedSpeaker::open(model, artifact.bytes)?;
    artifact.verify_file(&pin.file).map_err(io::Error::other)?;
    pin.check_unchanged()?;
    cancel.check()?;
    let stream = SpeakerStream::open(worker, &pin.path, cancel.clone())?;
    Ok((pin, stream))
}

impl ReplayWords {
    fn label(
        self,
        root: &Path,
        take: &str,
        model: &Path,
        cancel: &Cancellation,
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
        let worker = bundled_speaker_stream().ok_or_else(unavailable)?;
        let (pin, mut stream) = open_stream(&worker, model, cancel)?;
        let mut resampler = Resampler::default();
        let mut buffered = Vec::new();
        recovered.visit(|record| {
            cancel.check()?;
            if let Record::Pcm(bytes) = record {
                let pcm: Vec<_> = bytes
                    .chunks_exact(2)
                    .map(|p| i16::from_le_bytes([p[0], p[1]]))
                    .collect();
                buffered.extend(resampler.accept(format, &pcm));
                let full = buffered.len() / MAX_SPEAKER_PUSH * MAX_SPEAKER_PUSH;
                push_replay(&mut attribution, &mut stream, &buffered[..full], &mut words)?;
                buffered.drain(..full);
            }
            Ok(())
        })?;
        buffered.extend(resampler.finish());
        push_replay(&mut attribution, &mut stream, &buffered, &mut words)?;
        attribution.pending.extend(words);
        let spans = attribution.finish(&mut stream, &pin)?;
        self.source.check(root, take)?;
        Ok(spans)
    }
}

fn push_replay(
    attribution: &mut Attribution,
    stream: &mut SpeakerStream,
    pcm: &[i16],
    words: &mut std::iter::Peekable<impl Iterator<Item = SpeakerWord>>,
) -> io::Result<()> {
    for block in pcm.chunks(MAX_SPEAKER_PUSH) {
        let end_ms = (attribution.accepted + block.len() as u64) / 16;
        while words.peek().is_some_and(|word| word.start_ms < end_ms) {
            attribution.pending.push_back(words.next().unwrap());
        }
        attribution.push(stream, block)?;
    }
    Ok(())
}

pub(crate) fn label_import_pcm(
    model: &Path,
    cancel: &Cancellation,
    format: InputFormat,
    frames: u64,
    words: &[TimedWord],
    input: impl FnOnce(&mut (dyn FnMut(&[i16]) -> io::Result<()> + Send)) -> io::Result<()>,
) -> io::Result<Vec<SpeakerSegment>> {
    let worker = bundled_speaker_stream().ok_or_else(unavailable)?;
    let (pin, mut stream) = open_stream(&worker, model, cancel)?;
    let mut attribution = Attribution::default();
    let mut words = speaker_words(words, 0, frames, format.sample_rate).into_iter().peekable();
    let mut resampler = Resampler::default();
    input(&mut |pcm| {
        cancel.check()?;
        let mono = resampler.accept(format, pcm);
        push_replay(&mut attribution, &mut stream, &mono, &mut words)
    })?;
    push_replay(&mut attribution, &mut stream, &resampler.finish(), &mut words)?;
    attribution.pending.extend(words);
    attribution.finish(&mut stream, &pin)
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
    caption: Option<Arc<Mutex<Option<LiveSpeakerCaption>>>>,
}

impl Attribution {
    fn push(&mut self, stream: &mut SpeakerStream, pcm: &[i16]) -> io::Result<()> {
        for block in pcm.chunks(MAX_SPEAKER_PUSH) {
            self.accepted += block.len() as u64;
            self.append(stream.push(block)?, self.accepted, false)?;
            self.drain(false)?;
        }
        Ok(())
    }

    fn finish(
        mut self,
        stream: &mut SpeakerStream,
        pin: &PinnedSpeaker,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.append(stream.push(&[])?, self.accepted, true)?;
        self.finish_clock(self.accepted);
        self.drain(true)?;
        pin.check_unchanged()?;
        Ok(self.spans)
    }
    fn append(
        &mut self,
        rows: Vec<[f32; SPEAKER_CHANNELS]>,
        accepted: u64,
        eof: bool,
    ) -> io::Result<()> {
        let next = (self.first + self.rows.len() as u64 + rows.len() as u64) * 160;
        // The fixed low-latency preset can hold one 9+4 encoder-frame step
        // and the centered STFT tail. A final shortfall may be only that tail.
        let limit = if eof { 256 } else { (9 + 4) * 80 * 16 + 256 };
        if !accepted.checked_sub(next).is_some_and(|lag| lag <= limit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Speaker probabilities do not cover the acknowledged audio clock.",
            ));
        }
        self.initial
            .observe(self.first + self.rows.len() as u64, &rows);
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
            if lexical && self.caption.is_some() {
                // Live display uses direct evidence only. A replay may justify additional context-based labels.
                let preview = caption.get_or_insert_with(|| LiveSpeakerCaption {
                    speaker: direct,
                    text: String::new(),
                    journal_boundary: word.journal_boundary,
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
        if let Some(mut caption) = caption
            && let Some(slot) = &self.caption
        {
            let trimmed = caption.text.trim();
            let first = trimmed.char_indices().rev().nth(95).map_or(0, |(first, _)| first);
            caption.text = trimmed[first..].to_owned();
            *slot.lock().expect("speaker caption is not poisoned") = Some(caption);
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
                .append(vec![[0.0; SPEAKER_CHANNELS]; 2], 320, false)
                .is_ok()
        );
        assert!(
            attribution
                .append(vec![[0.0; SPEAKER_CHANNELS]; 1], 320, false)
                .is_err()
        );
        assert!(attribution.append(Vec::new(), 20_000, false).is_err());
        assert!(attribution.append(Vec::new(), 577, true).is_err());
        assert!(attribution.append(Vec::new(), 576, true).is_ok());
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
