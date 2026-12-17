//! Private, disposable recognition progress for one verified imported file. The original remains external; only completed ASR windows are recorded here.
use super::{
    ImportReference, JobProgress, JobStore, Manifest, MAX_STREAM_WORD_BYTES, MAX_STREAM_WORDS, SpeechInputs,
    ProgressObserver, WavPcm16, inspect_wav, invalid, is_link, is_wav, lock_job, regular_file,
    sync_dir, unix_now,
    import_progress::window_progress_duration,
};
use crate::{live::final_stream, retention::RetentionWindow};
use local_asr::{
    AsrError, Cancellation, CrispAsr, DecodeProgress, SpeakerSegment, TimedWord,
    media::{self, MediaCheckpoint, MediaResumeOutcome},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Mutex,
    time::Duration,
};

const LOG: &str = "import-prefix-v1";
const REPAIR: &str = "import-prefix-v1.part";
const RECORD_LIMIT: usize = 64 * 1024;
const MAX_RECOVERED_LOG: u64 = 64 * 1024 * 1024;
const INITIAL: [u8; 32] = [0; 32];

#[cfg(feature = "controller-test-fixtures")]
pub fn write_pending_import_fixture(root: &Path, id: &str, started: u64) -> io::Result<std::path::PathBuf> {
    let path = JobStore::open(root)?.directory(id)?.join(LOG);
    let mut file = OpenOptions::new().create_new(true).write(true).open(&path)?;
    let previous = write_record(&mut file, &Header { binding: [0; 32], started }, INITIAL)?;
    write_record(&mut file, &Window::<_, Vec<StoredWord>> {
        frames: 16_000,
        pcm_sha256: [0; 32],
        words: "pending synthetic text",
        timing: None,
    }, previous)?;
    file.sync_all()?;
    Ok(path)
}

struct Binding {
    digest: [u8; 32],
    dependencies: SpeechInputs,
}

impl Binding {
    fn new(dir: &Path, manifest: &Manifest, engine: &CrispAsr, codec: bool) -> io::Result<Self> {
        let (backend, paths) = engine.media_recovery_inputs(codec)?;
        let dependencies = SpeechInputs::read(paths)?;
        let context = (
            2_u8, // Includes the actual recognition route contract, not simply the selected model.
            dir.file_name().and_then(|name| name.to_str()),
            &manifest.source,
            &manifest.import_version,
            &manifest.selection,
            backend,
            engine.has_resident_session(),
            &dependencies,
        );
        let digest = Sha256::digest(serde_json::to_vec(&context)?).into();
        Ok(Self {
            digest,
            dependencies,
        })
    }

    fn verify(&self, source: &ImportReference, file: &File) -> io::Result<()> {
        source.verify(file)?;
        self.dependencies.verify()
    }
}

#[derive(Deserialize, Serialize)]
struct Header {
    binding: [u8; 32],
    started: u64,
}

impl Header {
    fn eligible(&self, retention: RetentionWindow, now: u64) -> bool {
        self.started <= now
            && retention
                .seconds()
                .is_none_or(|seconds| now - self.started < seconds)
    }
}

#[derive(Deserialize, Serialize)]
struct Window<T, W> {
    frames: u64,
    pcm_sha256: [u8; 32],
    words: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timing: Option<W>,
}

type StoredWord = (u32, Option<u32>, String);

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
enum ImportClock {
    Codec,
    Wav { rate: u32 },
}

impl ImportClock {
    fn rate(self) -> u32 {
        match self {
            Self::Codec => media::PLAYBACK_PCM_RATE,
            Self::Wav { rate } => rate,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ImportTiming {
    clock: ImportClock,
    frames: u64,
    pcm_sha256: [u8; 32],
    words: Vec<StoredWord>,
}

pub(super) struct Recognition {
    pub(super) text: String,
    pub(super) timing: Option<ImportTiming>,
}

impl Recognition {
    fn plain(text: String) -> Self {
        Self { text, timing: None }
    }
}

struct Prefix<'a> {
    dir: &'a Path,
    header: Header,
    retention: RetentionWindow,
    log: Option<File>,
    checksum: [u8; 32],
    writable: bool,
    log_bytes: u64,
    checkpoint: Option<MediaCheckpoint>,
    raw: String,
    words: Option<Vec<StoredWord>>,
}

impl<'a> Prefix<'a> {
    /// The caller holds the job lock through recovery, append, result publication and cleanup.
    fn open(dir: &'a Path, binding: &Binding, retention: RetentionWindow, max_window_frames: u64, timing: bool, cancel: &Cancellation) -> io::Result<Self> {
        remove(&dir.join(REPAIR))?;
        let now = unix_now()?;
        let mut prefix = Self {
            dir,
            header: Header {
                binding: binding.digest,
                started: now,
            },
            retention,
            log: None,
            checksum: INITIAL,
            writable: true,
            log_bytes: 0,
            checkpoint: None,
            raw: String::new(),
            words: timing.then(Vec::new),
        };
        let path = dir.join(LOG);
        let file = match regular_file(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(prefix),
            Err(error) => return Err(error),
        };
        let size = file.metadata()?.len();
        if size > MAX_RECOVERED_LOG {
            drop(file);
            clear(dir)?;
            return Ok(prefix);
        }
        let mut reader = BufReader::new(file);
        let header = read_record::<Header>(&mut reader, &mut prefix.checksum)?;
        let Some(header) = header
            .filter(|saved| saved.binding == binding.digest && saved.eligible(retention, now))
        else {
            drop(reader);
            clear(dir)?;
            prefix.checksum = INITIAL;
            return Ok(prefix);
        };
        prefix.header = header;
        let mut end = reader.stream_position()?;
        let mut frames = 0;
        loop {
            cancel.check()?;
            let mut checksum = prefix.checksum;
            let Some(window) = read_record::<Window<String, Vec<StoredWord>>>(&mut reader, &mut checksum)? else {
                break;
            };
            if window.frames <= frames || window.frames - frames > max_window_frames {
                break;
            }
            frames = window.frames;
            prefix.checkpoint = Some(MediaCheckpoint {
                frames,
                pcm_sha256: window.pcm_sha256,
            });
            prefix.add(&window.words, window.timing);
            prefix.checksum = checksum;
            end = reader.stream_position()?;
        }
        drop(reader);
        if end != size {
            repair(dir, end)?;
        }
        prefix.log_bytes = end;
        prefix.log = Some(OpenOptions::new().append(true).open(path)?);
        Ok(prefix)
    }

    fn eligible(&self) -> io::Result<bool> {
        Ok(self.header.eligible(self.retention, unix_now()?))
    }

    fn forget(&mut self) -> io::Result<()> {
        self.log.take();
        self.writable = false;
        clear(self.dir)
    }

    fn add(&mut self, text: &str, window: Option<Vec<StoredWord>>) {
        push_words(&mut self.raw, text);
        if let Some(words) = &mut self.words {
            match window {
                Some(window) if window.len() <= MAX_STREAM_WORDS - words.len()
                    && self.raw.len() <= MAX_STREAM_WORD_BYTES => words.extend(window),
                _ if text.is_empty() => (),
                _ => self.words = None,
            }
        }
    }

    fn commit(&mut self, checkpoint: MediaCheckpoint, words: &str, timing: Option<Vec<TimedWord>>, rate: u32) -> io::Result<()> {
        let start = self.checkpoint.map_or(0, |previous| previous.frames);
        let timing = if self.words.is_some() && self.raw.len() + words.len() < MAX_STREAM_WORD_BYTES {
            timing.filter(|window| window.len() <= MAX_STREAM_WORDS - self.words.as_ref().unwrap().len())
                .and_then(|window| final_stream::offset_words(window, words, start..checkpoint.frames, rate, !self.raw.is_empty()))
                .map(store_words)
        } else {
            None
        };
        self.checkpoint = Some(checkpoint);
        if !self.eligible()? {
            self.forget()?;
        }
        if self.writable && self.append(checkpoint, words, timing.as_deref()).is_err() {
            // A sidecar failure must not stop successful recognition. The next retry can still recover every complete record before the torn tail.
            self.writable = false;
        }
        self.add(words, timing);
        Ok(())
    }

    fn append(&mut self, checkpoint: MediaCheckpoint, words: &str, timing: Option<&[StoredWord]>) -> io::Result<()> {
        let mut window = Window { frames: checkpoint.frames, pcm_sha256: checkpoint.pcm_sha256, words, timing };
        let mut bytes = serde_json::to_vec(&window)?;
        if bytes.len() > RECORD_LIMIT && window.timing.take().is_some() {
            // Optional timing must not cost us a valid transcript checkpoint.
            bytes = serde_json::to_vec(&window)?;
        }
        if self.log.is_none() {
            let mut log = create(&self.dir.join(LOG))?;
            self.checksum = write_record(&mut log, &self.header, INITIAL)?;
            log.sync_all()?;
            sync_dir(self.dir)?;
            self.log_bytes = log.metadata()?.len();
            self.log = Some(log);
        }
        let next = self.log_bytes + bytes.len() as u64 + 36;
        if next > MAX_RECOVERED_LOG {
            return Err(invalid("Import checkpoint journal reached its size limit."));
        }
        let log = self.log.as_mut().expect("opened prefix log");
        self.checksum = write_record_bytes(log, &bytes, self.checksum)?;
        log.sync_data()?;
        self.log_bytes = next;
        Ok(())
    }

    fn result(self, clock: ImportClock) -> Recognition {
        let timing = self.checkpoint.zip(self.words).and_then(|(checkpoint, words)| {
            (!words.is_empty()).then_some(ImportTiming {
                clock, frames: checkpoint.frames, pcm_sha256: checkpoint.pcm_sha256, words,
            })
        });
        Recognition { text: self.raw, timing }
    }
}

fn store_words(words: Vec<TimedWord>) -> Vec<StoredWord> {
    words.into_iter().map(|word| (word.start_frame, word.end_frame, word.text)).collect()
}

impl ImportTiming {
    /// A late Meeting request may only use a clock that already covers the entire accepted transcript and source.
    pub(crate) fn binds(&self, plain: &str) -> bool {
        let mut probe = self.clone();
        probe.checked_words(plain).is_ok()
    }

    pub(super) fn checked_words(&mut self, plain: &str) -> io::Result<Vec<TimedWord>> {
        let rate = self.clock.rate();
        if self.words.len() > MAX_STREAM_WORDS || plain.len() > MAX_STREAM_WORD_BYTES
            || !(8_000..=384_000).contains(&rate)
            || (self.words.len() > 1 && self.words.first().map(|word| word.0) == self.words.last().map(|word| word.0))
        {
            return Err(invalid("Invalid import word clock."));
        }
        let words = std::mem::take(&mut self.words).into_iter().map(|(start_frame, end_frame, text)| TimedWord { start_frame, end_frame, text }).collect();
        final_stream::offset_words(words, plain, 0..self.frames, rate, false)
            .ok_or_else(|| invalid("Import word timing does not match the retained text."))
    }

    pub(super) fn label(
        mut self, original: &ImportReference, plain: &str, model: &Path, cancel: &Cancellation,
    ) -> io::Result<Vec<SpeakerSegment>> {
        let rate = self.clock.rate();
        let words = self.checked_words(plain)?;
        original.with_file(|mut file| {
            let wav = match self.clock {
                ImportClock::Codec => None,
                ImportClock::Wav { rate } => Some(inspect_wav(&mut file)?
                    .filter(|wav| wav.format.sample_rate == rate && wav.frames == self.frames)
                    .ok_or_else(super::changed_source)?),
            };
            let channels = wav.as_ref().map_or(1, |wav| wav.format.channels);
            let format = utterlane_audio_input::InputFormat { sample_rate: rate, channels };
            crate::live_speakers::label_import_pcm(model, cancel, format, self.frames, &words, None, |consume| {
                let mut digest = Sha256::new();
                let mut frames = 0;
                if let Some(wav) = wav {
                    let mut samples = Vec::new();
                    visit_wav(&mut file, &wav, cancel, |bytes| {
                        digest.update(bytes);
                        samples.clear();
                        samples.extend(bytes.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])));
                        consume(&samples)?;
                        frames += (samples.len() / usize::from(channels)) as u64;
                        Ok(true)
                    })?;
                } else {
                    media::visit_pcm16(file, cancel, |pcm| {
                        frames += pcm.len() as u64;
                        if frames > self.frames {
                            return Err(super::changed_source());
                        }
                        media::hash_pcm16(&mut digest, pcm);
                        consume(pcm)
                    }).map_err(io::Error::other)?;
                }
                if frames != self.frames || <[u8; 32]>::from(digest.finalize()) != self.pcm_sha256 {
                    return Err(super::changed_source());
                }
                Ok(())
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed_file(words: Vec<StoredWord>) -> ImportTiming {
        ImportTiming {
            clock: ImportClock::Wav { rate: 16_000 },
            frames: 32_000,
            pcm_sha256: [0; 32],
            words,
        }
    }

    #[test]
    fn import_word_clock_covers_already_accepted_words_as_well_as_the_suffix() {
        let earlier = (1_600, Some(3_200), "earlier".to_owned());
        let later = (20_000, Some(21_200), " later".to_owned());
        let mut complete = timed_file(vec![earlier, later.clone()]);
        let words = complete.checked_words("earlier later").unwrap();
        assert_eq!(words[0].start_frame, 1_600);
        assert_eq!(words[1].start_frame, 20_000);
        assert_eq!(words.into_iter().map(|word| word.text).collect::<String>(), "earlier later");

        let mut suffix_only = timed_file(vec![later]);
        assert!(suffix_only.checked_words("earlier later").is_err());
    }
}

fn push_words(raw: &mut String, words: &str) {
    if !words.is_empty() {
        if !raw.is_empty() {
            raw.push(' ');
        }
        raw.push_str(words);
    }
}

pub(super) fn sweep(
    dir: &Path,
    policy: impl FnOnce() -> io::Result<Option<RetentionWindow>>,
    now: u64,
) -> io::Result<Option<u64>> {
    if !present(&dir.join(LOG))? && !present(&dir.join(REPAIR))? {
        return Ok(None);
    }
    let _lock = match lock_job(dir) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Some(now.saturating_add(5))),
        Err(error) => return Err(error),
    };
    // Re-read retention after obtaining the writer's lock: a retry may just have narrowed consent or finished.
    retire_stale(dir, policy()?, now)
}

pub(super) fn clear(dir: &Path) -> io::Result<()> {
    let staging = remove(&dir.join(REPAIR))?;
    let log = remove(&dir.join(LOG))?;
    if staging || log {
        sync_dir(dir)?;
    }
    Ok(())
}

pub(super) fn retire_stale(
    dir: &Path,
    retention: Option<RetentionWindow>,
    now: u64,
) -> io::Result<Option<u64>> {
    let Some(retention) = retention else {
        clear(dir)?;
        return Ok(None);
    };
    remove(&dir.join(REPAIR))?;
    let file = match regular_file(&dir.join(LOG)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut checksum = INITIAL;
    if let Some(header) = read_record::<Header>(&mut BufReader::new(file), &mut checksum)?
        .filter(|header| header.eligible(retention, now))
    {
        return Ok(retention.seconds().map(|seconds| header.started.saturating_add(seconds)));
    }
    clear(dir)?;
    Ok(None)
}

pub(super) fn transcribe(
    store: &JobStore,
    dir: &Path,
    manifest: &Manifest,
    original: &ImportReference,
    retention: Option<RetentionWindow>,
    progress: Option<&ProgressObserver>,
) -> io::Result<Recognition> {
    retire_stale(dir, retention, unix_now()?)?;
    original.with_file(|mut file| {
        let wav_only = is_wav(original.path()) && !media::worker_available()?;
        if wav_only {
            if let Some(retention) = retention
                && let Some(wav) = inspect_wav(&mut file)?
                && let Some(windows) = wav_windows(&mut file, &wav, store)?
            {
                let engine = store.engine(&manifest.selection, true)?;
                if let Ok(binding) = Binding::new(dir, manifest, &engine, false)
                    && let Some(text) = transcribe_wav_prefix(
                        store, dir, &mut file, original, &engine, binding, retention, &wav, &windows, progress,
                    )?
                {
                    return Ok(text);
                }
            }
            file.rewind()?;
            clear(dir)?;
            if let Some(attempt) = &store.import_attempt {
                attempt.reset_audio();
            }
            // Only admit a short bounded whole-file request to the shared decoder. Long continuous WAVs use the independent CLI.
            file.rewind()?;
            let wav = inspect_wav(&mut file)?;
            if let (Some(attempt), Some(wav)) = (&store.import_attempt, &wav) {
                attempt.set_audio_total(wav.duration());
            }
            let bounded = wav.as_ref().is_some_and(|wav| wav.frames <= 18 * u64::from(wav.format.sample_rate));
            let engine = store.engine(&manifest.selection, bounded)?;
            // Keep the accepted word clock for this active import even with text retention off; it stays in memory only.
            if engine.has_resident_session()
                && let Some(wav) = &wav
            {
                // Quiet-join WAV plans give measured window progress and a full word clock without a durable journal when retention is off.
                if let Some(windows) = wav_windows(&mut file, wav, store)?
                    && let Some(recognition) = transcribe_wav_timed_memory(store, &mut file, &engine, wav, &windows, progress)?
                {
                    return Ok(recognition);
                }
                file.rewind()?;
                if let Some(attempt) = &store.import_attempt {
                    attempt.reset_audio();
                }
                report_decode_start(store, Duration::ZERO);
                let observe = |event: local_asr::DecodeEvent| {
                    if let local_asr::DecodeEvent::Progress(sample) = event
                        && let Some(at) = window_progress_duration(Duration::ZERO, wav.duration(), sample)
                    {
                        report_duration(store, progress, at);
                    }
                };
                let (text, timing) = engine.transcribe_open_wav_with_timing(file.try_clone()?, Some(&observe))
                    .map_err(io::Error::other)?;
                report_duration(store, progress, wav.duration());
                let timing = timing.filter(|words| words.len() <= MAX_STREAM_WORDS && text.len() <= MAX_STREAM_WORD_BYTES)
                    .and_then(|words| final_stream::offset_words(words, &text, 0..wav.frames, wav.format.sample_rate, false));
                let timing = match timing {
                    Some(words) => {
                        let mut digest = Sha256::new();
                        let read = visit_wav(&mut file, &wav, &store.cancellation, |bytes| { digest.update(bytes); Ok(true) });
                        store.cancellation.check()?;
                        read.is_ok().then(|| ImportTiming {
                            clock: ImportClock::Wav { rate: wav.format.sample_rate }, frames: wav.frames,
                            pcm_sha256: digest.finalize().into(), words: store_words(words),
                        })
                    }
                    None => None,
                };
                return Ok(Recognition { text, timing });
            }
            file.rewind()?;
            if progress.is_some() || store.import_attempt.is_some() {
                let total = wav.as_ref().map(|wav| wav.duration()).unwrap_or_default();
                report_decode_start(store, Duration::ZERO);
                let observe = |sample: DecodeProgress| {
                    if let Some(at) = window_progress_duration(Duration::ZERO, total, sample) {
                        report_duration(store, progress, at);
                    }
                };
                let result = engine.transcribe_wav_file_with_progress(file, &observe)
                    .map(Recognition::plain).map_err(io::Error::other);
                if result.is_ok() && !total.is_zero() {
                    report_duration(store, progress, total);
                }
                return result;
            }
            return engine.transcribe_wav_file(file)
                .map(Recognition::plain).map_err(io::Error::other);
        }
        let engine = store.engine(&manifest.selection, true)?;
        if let Some(retention) = retention
            && let Ok(binding) = Binding::new(dir, manifest, &engine, true)
            && let Some(mut prefix) = open_checkpoint(
                dir, &binding, retention, 30 * u64::from(media::PLAYBACK_PCM_RATE),
                engine.has_resident_session(), &store.cancellation,
            )?
        {
            let want_timing = prefix.words.is_some();
            let resume = prefix.checkpoint;
            let mut recognized_suffix = false;
            let observed = ObservedProgress::new(store, progress);
            let observe = |time: Duration| observed.observe(time);
            let outcome =
                engine.transcribe_media_windows(file.try_clone()?, resume, want_timing, |checkpoint, words, timing| {
                    binding.verify(original, &file)?;
                    prefix.commit(checkpoint, words, timing, media::PLAYBACK_PCM_RATE)?;
                    recognized_suffix = true;
                    observed.complete(Duration::from_secs_f64(checkpoint.frames as f64 / f64::from(media::PLAYBACK_PCM_RATE)));
                    Ok(())
                }, Some(&observe));
            let fallback = matches!(&outcome, Err(AsrError::Io("Use resident import decoder", error)) if error.kind() == io::ErrorKind::Unsupported);
            let eligible = prefix.eligible()?;
            if !eligible || fallback || matches!(outcome, Ok(MediaResumeOutcome::PrefixMismatch)) {
                prefix.forget()?;
            }
            binding.verify(original, &file)?;
            if !fallback && outcome.map_err(io::Error::other)? == MediaResumeOutcome::Completed && (eligible || resume.is_none()) {
                if let Some(resume) = resume.filter(|_| !recognized_suffix) {
                    // This includes retries with no suffix; completeness still required a successful codec exit.
                    observed.complete(Duration::from_secs_f64(resume.frames as f64 / f64::from(media::PLAYBACK_PCM_RATE)));
                }
                return if prefix.raw.is_empty() {
                    prefix.forget()?;
                    Err(io::Error::other(AsrError::NoTranscript))
                } else {
                    Ok(prefix.result(ImportClock::Codec))
                };
            }
            file.rewind()?;
            if let Some(attempt) = &store.import_attempt {
                attempt.reset_audio();
            }
        }
        if engine.has_resident_session() {
            file.rewind()?;
            if let Some(recognition) = transcribe_media_timed(store, &engine, file.try_clone()?, progress)? {
                return Ok(recognition);
            }
            file.rewind()?;
            if let Some(attempt) = &store.import_attempt {
                attempt.reset_audio();
            }
        }
        if progress.is_some() || store.import_attempt.is_some() {
            let observed = ObservedProgress::new(store, progress);
            let observe = |time: Duration| observed.observe(time);
            engine.transcribe_media_file_with_progress(file, &observe)
        } else {
            engine.transcribe_media_file(file)
        }
        .map(Recognition::plain).map_err(io::Error::other)
    })
}

/// Windowed WAV recognition for a resident timed decoder: real decoded audio time, no journal or retained asset writes.
fn transcribe_wav_timed_memory(
    store: &JobStore,
    file: &mut File,
    engine: &CrispAsr,
    wav: &WavPcm16,
    windows: &[u64],
    progress: Option<&ProgressObserver>,
) -> io::Result<Option<Recognition>> {
    let format = wav.format;
    let rate = format.sample_rate;
    let frame_bytes = usize::from(format.channels) * 2;
    file.seek(SeekFrom::Start(wav.start))?;
    let mut raw = String::new();
    let mut words: Option<Vec<StoredWord>> = Some(Vec::new());
    let mut digest = Sha256::new();
    let mut bytes = Vec::new();
    let mut samples = Vec::new();
    let mut start = 0;
    let mut last: Option<MediaCheckpoint> = None;
    for &end in windows {
        store.cancellation.check()?;
        let window_start = start;
        let start_duration = Duration::from_secs_f64(window_start as f64 / f64::from(rate));
        let end_duration = Duration::from_secs_f64(end as f64 / f64::from(rate));
        bytes.resize((end - window_start) as usize * frame_bytes, 0);
        file.read_exact(&mut bytes)?;
        start = end;
        digest.update(&bytes);
        let checkpoint = MediaCheckpoint { frames: end, pcm_sha256: digest.clone().finalize().into() };
        samples.clear();
        samples.extend(bytes.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])));
        let (text, timing) = if samples.iter().all(|&sample| sample == 0) {
            (String::new(), None)
        } else {
            report_decode_start(store, start_duration);
            let observe = |sample: DecodeProgress| {
                if let Some(at) = window_progress_duration(start_duration, end_duration, sample) {
                    report_duration(store, progress, at);
                }
            };
            match engine.transcribe_import_pcm16(&samples, rate, format.channels, true, Some(&observe)) {
                Ok(result) => result,
                Err(AsrError::NoTranscript) => (String::new(), None),
                Err(AsrError::Io("Use resident import decoder", error)) if error.kind() == io::ErrorKind::Unsupported => {
                    return Ok(None);
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        };
        store.cancellation.check()?;
        let previous = last.map_or(0, |previous: MediaCheckpoint| previous.frames);
        let adjusted = if words.is_some() && raw.len() + text.len() < MAX_STREAM_WORD_BYTES {
            let remaining = words.as_ref().map_or(0, |stored| MAX_STREAM_WORDS - stored.len());
            timing
                .filter(|window| window.len() <= remaining)
                .and_then(|window| final_stream::offset_words(window, &text, previous..end, rate, !raw.is_empty()))
                .map(store_words)
        } else {
            None
        };
        last = Some(checkpoint);
        push_words(&mut raw, &text);
        let mut drop_words = false;
        if let Some(stored) = &mut words {
            if let Some(window) = adjusted {
                if window.len() <= MAX_STREAM_WORDS - stored.len() && raw.len() <= MAX_STREAM_WORD_BYTES {
                    stored.extend(window);
                } else if !text.is_empty() {
                    drop_words = true;
                }
            } else if !text.is_empty() {
                drop_words = true;
            }
        }
        if drop_words {
            words = None;
        }
        report_progress(store, progress, end, rate);
    }
    let Some(last) = last else { return Ok(None); };
    if raw.is_empty() {
        return Err(io::Error::other(AsrError::NoTranscript));
    }
    let timing = words.filter(|stored| !stored.is_empty()).map(|stored| ImportTiming {
        clock: ImportClock::Wav { rate },
        frames: last.frames,
        pcm_sha256: last.pcm_sha256,
        words: stored,
    });
    Ok(Some(Recognition { text: raw, timing }))
}

/// Decode one verified original in memory and collect its bounded accepted-word clock without creating a recovery journal.
fn transcribe_media_timed(
    store: &JobStore,
    engine: &CrispAsr,
    file: File,
    progress: Option<&ProgressObserver>,
) -> io::Result<Option<Recognition>> {
    let rate = media::PLAYBACK_PCM_RATE;
    let mut raw = String::new();
    let mut words: Option<Vec<StoredWord>> = Some(Vec::new());
    let mut last: Option<MediaCheckpoint> = None;
    let observed = ObservedProgress::new(store, progress);
    let observe = |time: Duration| observed.observe(time);
    let outcome = engine.transcribe_media_windows(file, None, true, |checkpoint, text, timing| {
        let start = last.map_or(0, |previous| previous.frames);
        let adjusted = if words.is_some() && raw.len() + text.len() < MAX_STREAM_WORD_BYTES {
            let remaining = words.as_ref().map_or(0, |stored| MAX_STREAM_WORDS - stored.len());
            timing
                .filter(|window| window.len() <= remaining)
                .and_then(|window| final_stream::offset_words(window, text, start..checkpoint.frames, rate, !raw.is_empty()))
                .map(store_words)
        } else {
            None
        };
        last = Some(checkpoint);
        push_words(&mut raw, text);
        let mut drop_words = false;
        if let Some(stored) = &mut words {
            if let Some(window) = adjusted {
                if window.len() <= MAX_STREAM_WORDS - stored.len() && raw.len() <= MAX_STREAM_WORD_BYTES {
                    stored.extend(window);
                } else if !text.is_empty() {
                    drop_words = true;
                }
            } else if !text.is_empty() {
                drop_words = true;
            }
        }
        if drop_words {
            words = None;
        }
        observed.complete(Duration::from_secs_f64(checkpoint.frames as f64 / f64::from(rate)));
        Ok(())
    }, Some(&observe));
    match outcome {
        Ok(MediaResumeOutcome::Completed) => {
            let last = last.ok_or_else(|| io::Error::other(AsrError::NoTranscript))?;
            if raw.is_empty() {
                return Err(io::Error::other(AsrError::NoTranscript));
            }
            let timing = words.filter(|stored| !stored.is_empty()).map(|stored| ImportTiming {
                clock: ImportClock::Codec,
                frames: last.frames,
                pcm_sha256: last.pcm_sha256,
                words: stored,
            });
            Ok(Some(Recognition { text: raw, timing }))
        }
        Ok(MediaResumeOutcome::PrefixMismatch) => Ok(None),
        Err(AsrError::Io("Use resident import decoder", error)) if error.kind() == io::ErrorKind::Unsupported => Ok(None),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// Repo policy for a late Meeting request without a complete accepted clock: run a fresh timed pass over the verified original without touching the accepted plain result.
pub(super) fn transcribe_fresh_timed(
    store: &JobStore,
    manifest: &Manifest,
    original: &ImportReference,
) -> io::Result<Recognition> {
    original.with_file(|mut file| {
        let wav_only = is_wav(original.path()) && !media::worker_available()?;
        let engine = store.engine(&manifest.selection, true)?;
        if !engine.has_resident_session() {
            return Err(invalid("Fresh timed transcription requires the bundled resident speech decoder."));
        }
        if wav_only {
            file.rewind()?;
            let wav = inspect_wav(&mut file)?.ok_or_else(|| invalid("Timed WAV recognition requires a complete WAV file."))?;
            let (text, timing) = engine.transcribe_open_wav_with_timing(file.try_clone()?, None).map_err(io::Error::other)?;
            let words = timing
                .filter(|words| words.len() <= MAX_STREAM_WORDS && text.len() <= MAX_STREAM_WORD_BYTES)
                .and_then(|words| final_stream::offset_words(words, &text, 0..wav.frames, wav.format.sample_rate, false))
                .ok_or_else(|| invalid("Fresh import recognition did not return complete word timing."))?;
            let mut digest = Sha256::new();
            let read = visit_wav(&mut file, &wav, &store.cancellation, |bytes| { digest.update(bytes); Ok(true) });
            store.cancellation.check()?;
            if !read? {
                return Err(invalid("Could not verify the imported audio."));
            }
            Ok(Recognition {
                text,
                timing: Some(ImportTiming {
                    clock: ImportClock::Wav { rate: wav.format.sample_rate },
                    frames: wav.frames,
                    pcm_sha256: digest.finalize().into(),
                    words: store_words(words),
                }),
            })
        } else {
            file.rewind()?;
            let recognition = transcribe_media_timed(store, &engine, file.try_clone()?, None)?
                .ok_or_else(|| invalid("Fresh timed transcription could not use the resident decoding route."))?;
            if recognition.timing.is_none() {
                return Err(invalid("Fresh import recognition did not return complete word timing."));
            }
            Ok(recognition)
        }
    })
}

fn open_checkpoint<'a>(
    dir: &'a Path, binding: &Binding, retention: RetentionWindow, max_window_frames: u64, timing: bool, cancel: &Cancellation,
) -> io::Result<Option<Prefix<'a>>> {
    match Prefix::open(dir, binding, retention, max_window_frames, timing, cancel) {
        Ok(prefix) => Ok(Some(prefix)),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
        Err(_) => {
            cancel.check()?;
            Ok(None)
        }
    }
}

fn wav_windows(file: &mut File, wav: &WavPcm16, store: &JobStore) -> io::Result<Option<Vec<u64>>> {
    let Some(mut plan) = final_stream::Plan::for_source(wav.format, wav.frames) else {
        return Ok(None);
    };
    Ok(visit_wav(file, wav, &store.cancellation, |bytes| Ok(plan.accept(bytes)))?
        .then(|| plan.finish()).flatten())
}

fn visit_wav(file: &mut File, wav: &WavPcm16, cancel: &Cancellation, mut visit: impl FnMut(&[u8]) -> io::Result<bool>) -> io::Result<bool> {
    file.seek(SeekFrom::Start(wav.start))?;
    let frame_bytes = usize::from(wav.format.channels) * 2;
    let mut buffer = vec![0; (65_536 / frame_bytes).max(1) * frame_bytes];
    let mut left = wav.frames * frame_bytes as u64;
    while left != 0 {
        cancel.check()?;
        let count = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        if !visit(&buffer[..count])? {
            return Ok(false);
        }
        left -= count as u64;
    }
    Ok(true)
}

fn transcribe_wav_prefix(
    store: &JobStore,
    dir: &Path,
    file: &mut File,
    original: &ImportReference,
    engine: &CrispAsr,
    binding: Binding,
    retention: RetentionWindow,
    wav: &WavPcm16,
    windows: &[u64],
    progress: Option<&ProgressObserver>,
) -> io::Result<Option<Recognition>> {
    if let Some(attempt) = &store.import_attempt {
        attempt.set_audio_total(wav.duration());
    }
    let max_frames = windows.iter().copied().zip(std::iter::once(0).chain(windows.iter().copied()))
        .map(|(end, start)| end - start).max().expect("nonempty WAV plan");
    let Some(mut prefix) = open_checkpoint(dir, &binding, retention, max_frames, engine.has_resident_session(), &store.cancellation)? else {
        return Ok(None);
    };
    let resume = prefix.checkpoint;
    if resume.is_some_and(|checkpoint| !windows.contains(&checkpoint.frames)) {
        prefix.forget()?;
        return Ok(None);
    }
    file.seek(SeekFrom::Start(wav.start))?;
    let format = wav.format;
    let mut digest = Sha256::new();
    let mut bytes = Vec::new();
    let mut samples = Vec::new();
    let mut start = 0;
    for &end in windows {
        store.cancellation.check()?;
        let window_start = start;
        let start_duration = Duration::from_secs_f64(window_start as f64 / f64::from(format.sample_rate));
        let end_duration = Duration::from_secs_f64(end as f64 / f64::from(format.sample_rate));
        bytes.resize((end - window_start) as usize * usize::from(format.channels) * 2, 0);
        file.read_exact(&mut bytes)?;
        start = end;
        digest.update(&bytes);
        let checkpoint = MediaCheckpoint { frames: end, pcm_sha256: digest.clone().finalize().into() };
        if let Some(resume) = resume.filter(|checkpoint| end <= checkpoint.frames) {
            if end == resume.frames && checkpoint != resume {
                prefix.forget()?;
                return Ok(None);
            }
            continue;
        }
        samples.clear();
        samples.extend(bytes.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])));
        let (words, timing) = if samples.iter().all(|&sample| sample == 0) {
            (String::new(), None)
        } else {
            report_decode_start(store, start_duration);
            let observe = |sample: DecodeProgress| {
                if let Some(at) = window_progress_duration(start_duration, end_duration, sample) {
                    report_duration(store, progress, at);
                }
            };
            let result = engine.transcribe_import_pcm16(
                &samples,
                format.sample_rate,
                format.channels,
                prefix.words.is_some(),
                Some(&observe),
            );
            match result {
                Ok(result) => result,
                Err(AsrError::NoTranscript) => (String::new(), None),
                Err(AsrError::Io("Use resident import decoder", error)) if error.kind() == io::ErrorKind::Unsupported => {
                    prefix.forget()?;
                    return Ok(None);
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        };
        store.cancellation.check()?;
        binding.verify(original, file)?;
        prefix.commit(checkpoint, &words, timing, format.sample_rate)?;
        report_progress(store, progress, end, format.sample_rate);
    }
    binding.verify(original, file)?;
    if resume.is_some() && !prefix.eligible()? {
        prefix.forget()?;
        return Ok(None);
    }
    if resume.is_some_and(|checkpoint| checkpoint.frames == wav.frames) {
        report_progress(store, progress, wav.frames, format.sample_rate);
    }
    if prefix.raw.is_empty() {
        prefix.forget()?;
        return Err(io::Error::other(AsrError::NoTranscript));
    }
    Ok(Some(prefix.result(ImportClock::Wav { rate: format.sample_rate })))
}

fn report_progress(store: &JobStore, progress: Option<&ProgressObserver>, frames: u64, rate: u32) {
    report_duration(store, progress, Duration::from_secs_f64(frames as f64 / f64::from(rate)));
}

fn report_decode_start(store: &JobStore, duration: Duration) {
    if let Some(attempt) = &store.import_attempt {
        attempt.report_decode_start(duration);
    }
}

fn report_duration(store: &JobStore, progress: Option<&ProgressObserver>, duration: Duration) {
    if let Some(attempt) = &store.import_attempt {
        attempt.report_audio(duration);
    }
    if let Some(observe) = progress {
        observe(JobProgress::MediaProcessed(duration));
    }
}

/// Distinguish decoder entry from measured progress for media helpers whose public observer only carries a
/// cumulative duration. The first callback (or a repeated window boundary) is a start observation; advancing
/// durations report real progress.
struct ObservedProgress<'a> {
    store: &'a JobStore,
    progress: Option<&'a ProgressObserver>,
    last: Mutex<Option<Duration>>,
}

impl<'a> ObservedProgress<'a> {
    fn new(store: &'a JobStore, progress: Option<&'a ProgressObserver>) -> Self {
        Self { store, progress, last: Mutex::new(None) }
    }

    fn observe(&self, duration: Duration) {
        let is_start = {
            let mut last = self.last.lock().unwrap_or_else(|error| error.into_inner());
            match *last {
                None => { *last = Some(duration); true }
                Some(previous) if duration > previous => { *last = Some(duration); false }
                Some(previous) if duration == previous => true,
                Some(_) => return,
            }
        };
        if is_start {
            report_decode_start(self.store, duration);
        } else {
            report_duration(self.store, self.progress, duration);
        }
    }

    fn complete(&self, duration: Duration) {
        let mut last = self.last.lock().unwrap_or_else(|error| error.into_inner());
        if last.is_some_and(|previous| duration < previous) {
            return;
        }
        *last = Some(duration);
        drop(last);
        report_duration(self.store, self.progress, duration);
    }
}

fn present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !is_link(&meta) && meta.is_file() => Ok(true),
        Ok(_) => Err(invalid("Unexpected import recovery file type.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn remove(path: &Path) -> io::Result<bool> {
    if present(path)? {
        fs::remove_file(path)?;
        return Ok(true);
    }
    Ok(false)
}

fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn checksum(previous: [u8; 32], size: [u8; 4], bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(previous);
    hash.update(size);
    hash.update(bytes);
    hash.finalize().into()
}

fn write_record(
    file: &mut File,
    record: &impl Serialize,
    previous: [u8; 32],
) -> io::Result<[u8; 32]> {
    write_record_bytes(file, &serde_json::to_vec(record)?, previous)
}

fn write_record_bytes(file: &mut File, bytes: &[u8], previous: [u8; 32]) -> io::Result<[u8; 32]> {
    if bytes.len() > RECORD_LIMIT {
        return Err(invalid("Import recovery record exceeds the window limit."));
    }
    let size = (bytes.len() as u32).to_le_bytes();
    let hash = checksum(previous, size, bytes);
    file.write_all(&size)?;
    file.write_all(bytes)?;
    file.write_all(&hash)?;
    Ok(hash)
}

fn read_record<T: DeserializeOwned>(
    input: &mut impl Read,
    previous: &mut [u8; 32],
) -> io::Result<Option<T>> {
    let result: io::Result<Option<T>> = (|| {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let len = u32::from_le_bytes(size) as usize;
        if len > RECORD_LIMIT {
            return Ok(None);
        }
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes)?;
        let mut hash = [0; 32];
        input.read_exact(&mut hash)?;
        if checksum(*previous, size, &bytes) != hash {
            return Ok(None);
        }
        let Ok(value) = serde_json::from_slice(&bytes) else {
            return Ok(None);
        };
        *previous = hash;
        Ok(Some(value))
    })();
    match result {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        other => other,
    }
}

/// Never truncate a previously opened file: an interruption can leave an incomplete append, and an unexpected hard link must not be truncated in place.
fn repair(dir: &Path, end: u64) -> io::Result<()> {
    let path = dir.join(LOG);
    let staging = dir.join(REPAIR);
    let mut repaired = create(&staging)?;
    if io::copy(&mut regular_file(&path)?.take(end), &mut repaired)? != end {
        return Err(invalid(
            "The committed import prefix changed during repair.",
        ));
    }
    repaired.sync_all()?;
    drop(repaired);
    fs::rename(staging, path)?;
    sync_dir(dir)
}
