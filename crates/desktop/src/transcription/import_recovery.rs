//! Private, disposable recognition progress for one verified imported file. The original remains external; only completed ASR windows are recorded here.
use super::{
    ImportReference, ImportVersion, Job, JobProgress, JobStatus, JobStore, Manifest,
    ProgressObserver, WavPcm16, inspect_wav, invalid, is_link, is_wav, lock_job, regular_file,
    sync_dir, unix_now,
};
use crate::{live::final_stream, retention::RetentionWindow};
use local_asr::{
    AsrError, CrispAsr,
    media::{self, MediaCheckpoint, MediaResumeOutcome},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const LOG: &str = "import-prefix-v1";
const REPAIR: &str = "import-prefix-v1.part";
const RECORD_LIMIT: usize = 64 * 1024;
const INITIAL: [u8; 32] = [0; 32];

struct Binding {
    digest: [u8; 32],
    dependencies: Vec<(PathBuf, ImportVersion)>,
}

impl Binding {
    fn new(dir: &Path, manifest: &Manifest, engine: &CrispAsr, codec: bool) -> io::Result<Self> {
        let (backend, paths) = engine.media_recovery_inputs(codec)?;
        let dependencies = paths
            .into_iter()
            .map(|path| {
                let version = stamp(&path)?;
                Ok((path, version))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let context = (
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
        for (path, expected) in &self.dependencies {
            if stamp(path)? != *expected {
                return Err(invalid(
                    "The import decoder, engine or model changed during recognition.",
                ));
            }
        }
        Ok(())
    }
}

fn stamp(path: &Path) -> io::Result<ImportVersion> {
    ImportVersion::imported(&regular_file(path)?)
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
struct Window<T> {
    frames: u64,
    pcm_sha256: [u8; 32],
    words: T,
}

struct Prefix<'a> {
    dir: &'a Path,
    header: Header,
    retention: RetentionWindow,
    log: Option<File>,
    checksum: [u8; 32],
    writable: bool,
    checkpoint: Option<MediaCheckpoint>,
    raw: String,
}

impl<'a> Prefix<'a> {
    /// The caller holds the job lock through recovery, append, result publication and cleanup.
    fn open(dir: &'a Path, binding: &Binding, retention: RetentionWindow, max_window_frames: u64) -> io::Result<Self> {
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
            checkpoint: None,
            raw: String::new(),
        };
        let path = dir.join(LOG);
        let file = match regular_file(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(prefix),
            Err(error) => return Err(error),
        };
        let size = file.metadata()?.len();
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
            let mut checksum = prefix.checksum;
            let Some(window) = read_record::<Window<String>>(&mut reader, &mut checksum)? else {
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
            push_words(&mut prefix.raw, &window.words);
            prefix.checksum = checksum;
            end = reader.stream_position()?;
        }
        drop(reader);
        if end != size {
            repair(dir, end)?;
        }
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

    fn commit(&mut self, checkpoint: MediaCheckpoint, words: &str) -> io::Result<()> {
        push_words(&mut self.raw, words);
        if !self.eligible()? {
            return self.forget();
        }
        if self.writable && self.append(checkpoint, words).is_err() {
            // A sidecar failure must not stop successful recognition. The next retry can still recover every complete record before the torn tail.
            self.writable = false;
        }
        Ok(())
    }

    fn append(&mut self, checkpoint: MediaCheckpoint, words: &str) -> io::Result<()> {
        if self.log.is_none() {
            let mut log = create(&self.dir.join(LOG))?;
            self.checksum = write_record(&mut log, &self.header, INITIAL)?;
            log.sync_all()?;
            sync_dir(self.dir)?;
            self.log = Some(log);
        }
        let log = self.log.as_mut().expect("opened prefix log");
        let window = Window {
            frames: checkpoint.frames,
            pcm_sha256: checkpoint.pcm_sha256,
            words,
        };
        self.checksum = write_record(log, &window, self.checksum)?;
        log.sync_data()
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

pub(super) fn sweep(dir: &Path, job: impl FnOnce() -> io::Result<Job>, now: u64) -> io::Result<Option<u64>> {
    if !present(&dir.join(LOG))? && !present(&dir.join(REPAIR))? {
        return Ok(None);
    }
    let _lock = match lock_job(dir) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Some(now.saturating_add(5))),
        Err(error) => return Err(error),
    };
    // Re-read retention after obtaining the writer's lock: a retry may just have narrowed consent or finished.
    let job = job()?;
    let retention = (job.status == JobStatus::Pending)
        .then(|| job.retention.and_then(|policy| policy.text))
        .flatten();
    retire_stale(dir, retention, now)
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
) -> io::Result<String> {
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
            let engine = store.engine(&manifest.selection, false)?;
            return match progress {
                Some(observe) => engine.transcribe_wav_file_with_progress(file, &|sample| {
                    observe(JobProgress::Decoder(sample))
                }),
                None => engine.transcribe_wav_file(file),
            }
            .map_err(io::Error::other);
        }
        let engine = store.engine(&manifest.selection, true)?;
        if let Some(retention) = retention
            && let Ok(binding) = Binding::new(dir, manifest, &engine, true)
        {
            let mut prefix = Prefix::open(dir, &binding, retention, 30 * u64::from(media::PLAYBACK_PCM_RATE))?;
            let resume = prefix.checkpoint;
            let mut recognized_suffix = false;
            let outcome =
                engine.transcribe_media_windows(file.try_clone()?, resume, |checkpoint, words| {
                    binding.verify(original, &file)?;
                    prefix.commit(checkpoint, words)?;
                    recognized_suffix = true;
                    report_progress(progress, checkpoint.frames, media::PLAYBACK_PCM_RATE);
                    Ok(())
                });
            let eligible = prefix.eligible()?;
            if !eligible || matches!(outcome, Ok(MediaResumeOutcome::PrefixMismatch)) {
                prefix.forget()?;
            }
            let outcome = outcome.map_err(io::Error::other)?;
            binding.verify(original, &file)?;
            if outcome == MediaResumeOutcome::Completed && (eligible || resume.is_none()) {
                if let Some(resume) = resume.filter(|_| !recognized_suffix) {
                    // This includes retries with no suffix; completeness still required a successful codec exit.
                    report_progress(progress, resume.frames, media::PLAYBACK_PCM_RATE);
                }
                return if prefix.raw.is_empty() {
                    prefix.forget()?;
                    Err(io::Error::other(AsrError::NoTranscript))
                } else {
                    Ok(prefix.raw)
                };
            }
            file.rewind()?;
        }
        match progress {
            Some(observe) => engine.transcribe_media_file_with_progress(file, &|time| {
                observe(JobProgress::MediaProcessed(time))
            }),
            None => engine.transcribe_media_file(file),
        }
        .map_err(io::Error::other)
    })
}

fn wav_windows(file: &mut File, wav: &WavPcm16, store: &JobStore) -> io::Result<Option<Vec<u64>>> {
    let Some(mut plan) = final_stream::Plan::for_source(wav.format, wav.frames) else {
        return Ok(None);
    };
    file.seek(SeekFrom::Start(wav.start))?;
    let frame_bytes = usize::from(wav.format.channels) * 2;
    let mut buffer = vec![0; (65_536 / frame_bytes).max(1) * frame_bytes];
    let mut left = wav.frames * frame_bytes as u64;
    while left != 0 {
        store.cancellation.check()?;
        let count = left.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        if !plan.accept(&buffer[..count]) {
            return Ok(None);
        }
        left -= count as u64;
    }
    Ok(plan.finish())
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
) -> io::Result<Option<String>> {
    let max_frames = windows.iter().copied().zip(std::iter::once(0).chain(windows.iter().copied()))
        .map(|(end, start)| end - start).max().expect("nonempty WAV plan");
    let mut prefix = Prefix::open(dir, &binding, retention, max_frames)?;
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
        bytes.resize((end - start) as usize * usize::from(format.channels) * 2, 0);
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
        let words = if samples.iter().all(|&sample| sample == 0) {
            String::new()
        } else {
            match engine.transcribe_pcm16(&samples, format.sample_rate, format.channels) {
                Ok(text) => text,
                Err(AsrError::NoTranscript) => String::new(),
                Err(error) => return Err(io::Error::other(error)),
            }
        };
        store.cancellation.check()?;
        binding.verify(original, file)?;
        prefix.commit(checkpoint, &words)?;
        report_progress(progress, end, format.sample_rate);
    }
    binding.verify(original, file)?;
    if resume.is_some() && !prefix.eligible()? {
        prefix.forget()?;
        return Ok(None);
    }
    if resume.is_some_and(|checkpoint| checkpoint.frames == wav.frames) {
        report_progress(progress, wav.frames, format.sample_rate);
    }
    if prefix.raw.is_empty() {
        prefix.forget()?;
        return Err(io::Error::other(AsrError::NoTranscript));
    }
    Ok(Some(prefix.raw))
}

fn report_progress(progress: Option<&ProgressObserver>, frames: u64, rate: u32) {
    if let Some(observe) = progress {
        observe(JobProgress::MediaProcessed(Duration::from_millis(
            frames.saturating_mul(1000) / u64::from(rate),
        )));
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
    let bytes = serde_json::to_vec(record)?;
    if bytes.len() > RECORD_LIMIT {
        return Err(invalid("Import recovery record exceeds the window limit."));
    }
    let size = (bytes.len() as u32).to_le_bytes();
    let hash = checksum(previous, size, &bytes);
    file.write_all(&size)?;
    file.write_all(&bytes)?;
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
