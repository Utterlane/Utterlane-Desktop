use crate::{
    speaker_timeline::{InitialSpeaker, SpeakerTimeline},
    transcription::PinnedSpeaker,
};
use local_asr::{
    Cancellation, MODEL_CATALOG, ModelKind, SpeakerSegment,
    speaker_stream::{MAX_SPEAKER_PUSH, SPEAKER_CHANNELS, SpeakerStream, bundled_speaker_stream},
};
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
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

pub(crate) struct SpeakerWord {
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) text: String,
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
}

pub struct LiveSpeakerResult {
    result: Receiver<io::Result<Vec<SpeakerSegment>>>,
    cancel: Cancellation,
    proof: LiveSpeakerProof,
    worker: Option<thread::JoinHandle<()>>,
}

/// Set only by the job that publishes new text from this take's verified timed coverage.
#[derive(Clone, Debug)]
pub struct LiveSpeakerProof {
    job_id: String,
    published: Arc<AtomicBool>,
}

impl LiveSpeakerProof {
    pub(crate) fn published(&self, job_id: &str) {
        if self.job_id == job_id {
            self.published.store(true, Ordering::Release);
        }
    }
}

impl Drop for LiveSpeakerResult {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl LiveSpeakerResult {
    pub fn proof(&self) -> LiveSpeakerProof {
        self.proof.clone()
    }

    pub(crate) fn owns_transcript(&self, id: &str) -> bool {
        self.proof.job_id == id && self.proof.published.load(Ordering::Acquire)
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

impl CaptureSpeakers {
    pub fn start(take_id: &str, model: PathBuf) -> Option<(Self, LiveSpeakerResult)> {
        let worker = bundled_speaker_stream()?;
        let (requests, receive) = mpsc::sync_channel(8);
        let (send, result) = mpsc::channel();
        let cancel = Cancellation::default();
        let worker_cancel = cancel.clone();
        let worker = thread::Builder::new()
            .name("utterlane-live-speakers".into())
            .spawn(move || {
                let _ = send.send(run(&worker, &model, receive, worker_cancel));
            })
            .ok()?;
        Some((
            Self {
                requests,
                cancel: cancel.clone(),
                resampler: Resampler::default(),
                source_end: 0,
                finished: false,
            },
            LiveSpeakerResult {
                result,
                cancel,
                worker: Some(worker),
                proof: LiveSpeakerProof {
                    job_id: format!("take-{take_id}"),
                    published: Arc::new(AtomicBool::new(false)),
                },
            },
        ))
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
) -> io::Result<Vec<SpeakerSegment>> {
    let artifact = MODEL_CATALOG
        .iter()
        .find(|model| model.kind == ModelKind::Speaker)
        .ok_or_else(unavailable)?;
    let pin = PinnedSpeaker::open(model, artifact.bytes)?;
    artifact.verify_file(&pin.file).map_err(io::Error::other)?;
    pin.check_unchanged()?;
    let mut stream = SpeakerStream::open(worker, &pin.path, cancel.clone())?;
    let mut attribution = Attribution::default();
    let mut accepted = 0_u64;
    loop {
        cancel.check()?;
        match receive.recv_timeout(Duration::from_millis(25)) {
            Ok(Request::Audio(pcm)) => {
                for block in pcm.chunks(MAX_SPEAKER_PUSH) {
                    accepted += block.len() as u64;
                    attribution.append(stream.push(block)?, accepted, false)?;
                    attribution.drain(false)?;
                }
            }
            Ok(Request::Words(words)) => {
                attribution.pending.extend(words);
                attribution.drain(false)?;
            }
            Ok(Request::End) => {
                attribution.append(stream.push(&[])?, accepted, true)?;
                attribution.finish_clock(accepted);
                attribution.drain(true)?;
                pin.check_unchanged()?;
                return Ok(attribution.spans);
            }
            Err(RecvTimeoutError::Timeout) => (),
            Err(RecvTimeoutError::Disconnected) => return Err(unavailable()),
        }
    }
}

#[derive(Default)]
struct Attribution {
    rows: Vec<[f32; SPEAKER_CHANNELS]>,
    first: u64,
    pending: VecDeque<SpeakerWord>,
    spans: Vec<SpeakerSegment>,
    initial: InitialSpeaker,
}

impl Attribution {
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
        let (_send, result) = mpsc::channel();
        let proof = LiveSpeakerProof {
            job_id: "take-expected".into(),
            published: Arc::new(AtomicBool::new(false)),
        };
        let pending = LiveSpeakerResult {
            result,
            cancel: Cancellation::default(),
            proof: proof.clone(),
            worker: None,
        };
        assert!(!pending.owns_transcript("take-expected"));
        proof.published("take-unrelated");
        assert!(!pending.owns_transcript("take-expected"));
        proof.published("take-expected");
        assert!(pending.owns_transcript("take-expected"));
        assert!(!pending.owns_transcript("take-unrelated"));
    }
}
