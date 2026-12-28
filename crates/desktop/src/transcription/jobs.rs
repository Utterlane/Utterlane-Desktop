//! Durable transcription jobs, imports, history publication and speaker-label
//! annotations. The live transcription path is Mobile's standard streaming
//! pipeline; a completed live take already owns its committed journal text and
//! is never transcribed a second time just because Stop happened. A fresh pass
//! runs only for explicit recovery, imports, or audio that has no committed text.

use crate::{
    live::Resampler,
    live_speakers::{LiveSpeakerProof, LiveSpeakerResult, SpeakerSource, changed_source},
    rate::RateEstimate,
    recording::{self, capture_consent},
    retention::{self, RetentionPolicy},
    settings::Settings,
    transcription::{
        backend::{CrispBackend, decode_window},
        imports::{ImportAttempt, import_path},
        session::TranscriptionSession,
        CommittedSegment, EngineSelection, ImportTiming, ImportVersion, JobResult,
        RecognitionBackend, StreamingCorrections, StreamingOptions,
    },
    vocabulary::Vocabulary,
};
use capture_store::{Record, State, Store, Tail};
use local_asr::{Cancellation, CrispAsr, DecodeProgress, SpeakerSegment, TimedWord};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};
use utterlane_audio_input::InputFormat;

type ProgressObserver = dyn Fn(JobProgress) + Send + Sync;

pub(crate) const MAX_STREAM_WORDS: usize = 64 * 1024;
pub(crate) const MAX_STREAM_WORD_BYTES: usize = 1024 * 1024;

pub use crate::transcription::imports::import_progress::{
    ImportAudioProgress, import_queue_eta, import_queue_eta_at,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobSource {
    File(#[serde(with = "import_path")] PathBuf),
    Take(String),
    RecoveredTake(String),
}

impl JobSource {
    pub fn is_import(&self) -> bool {
        !matches!(self, Self::Take(_))
    }
}

/// File decoding may have an exact decoder total or only a count of audio already processed.
#[derive(Clone, Eq, PartialEq)]
pub enum JobProgress {
    Decoder(DecodeProgress),
    MediaProcessed(Duration),
    Caption(String),
    Publishing,
}

impl std::fmt::Debug for JobProgress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decoder(progress) => formatter.debug_tuple("Decoder").field(progress).finish(),
            Self::MediaProcessed(time) => formatter.debug_tuple("MediaProcessed").field(time).finish(),
            Self::Caption(_) => formatter.write_str("Caption(<redacted>)"),
            Self::Publishing => formatter.write_str("Publishing"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Pending,
    Completed,
    DamagedResult,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub source: JobSource,
    pub selection: EngineSelection,
    pub status: JobStatus,
    /// A pending import explicitly stopped by the user. It can be resumed by an explicit retry of this job.
    pub import_cancelled: bool,
    /// Effective History policy in the durable job manifest; legacy jobs may have no snapshot.
    pub retention: Option<RetentionPolicy>,
    /// Duration of the verified primary journal prefix used for recognition. Absent for imports and older jobs without timing evidence.
    pub recorded_duration: Option<std::time::Duration>,
    /// Validated source duration, separate from the live-recording archive clock.
    pub import_duration: Option<Duration>,
    /// Existing persisted intent for a fresh recognition requested by the relabel action.
    pub import_speaker_model: Option<PathBuf>,
    pub one_speaker: bool,
    /// Root recording job ID for an explicit re-transcription transcript version.
    pub audio_parent: Option<String>,
}

/// Optional import speaker labels from verified accepted-word timing; no fresh speech pass is scheduled here.
pub struct ImportSpeakerLabels {
    pub segments: Vec<SpeakerSegment>,
    /// True when labels were published to retained storage; false keeps session-only labels in controller memory.
    pub persisted: bool,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    source: JobSource,
    selection: EngineSelection,
    /// Snapshot at submission (or first explicit managed retry of a legacy pending job). Absence preserves the old publication contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retention: Option<RetentionPolicy>,
    /// Old manifests have no file identity. Do not assume an external pathname still names the audio originally submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import_version: Option<ImportVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    import_duration: Option<Duration>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    import_cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relabel_speaker_model: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    speaker_intent: Option<super::relabel::SpeakerIntent>,
    #[serde(default)]
    speaker_request_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relabel_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relabel_audio: Option<super::relabel::RelabelAudio>,
    /// Present only on a transcript version produced by explicit re-transcription.
    /// The value names the root recording job whose audio or original file was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    primary_timing: Option<RecordedTiming>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    playback_tracks: Vec<PlaybackTrack>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    one_speaker: bool,
    /// True for a capture that ran the live streaming session. Its journal
    /// text is authoritative: a job never replays saved audio from the start
    /// when live recognition committed nothing or failed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    streamed_live: bool,
    /// User-visible live recognition warning captured with the take. Copied
    /// into the final result so it survives a restart; it never authorizes a replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture_warning: Option<String>,
}

impl Manifest {
    fn import_reference(&self) -> Option<ImportReference> {
        match &self.source {
            JobSource::File(path) => Some(ImportReference {
                path: path.clone(),
                version: self.import_version.clone(),
                duration: self.import_duration,
            }),
            JobSource::Take(_) | JobSource::RecoveredTake(_) => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaybackTrack {
    pub ordinal: u16,
    pub label: String,
    pub offset: Duration,
    pub duration: Option<Duration>,
}

fn playback_tracks(root: &Path, take: &str) -> Vec<PlaybackTrack> {
    use crate::recording::{
        CaptureSource,
        tracks::{self, TimingEvent},
    };
    let Ok(group) = tracks::load_receipt(root, take) else {
        return Vec::new();
    };
    let mut result = Vec::with_capacity(group.tracks.len());
    for (index, route) in group.tracks.into_iter().enumerate() {
        let label = match route.source {
            CaptureSource::Input(name) => name.unwrap_or_else(|| "Default microphone".into()),
            CaptureSource::Playback(name) => name.unwrap_or_else(|| "Computer playback".into()),
        };
        let observation = match tracks::first_timing(root, take, index) {
            Ok(TimingEvent::FirstBlock {
                callback_us,
                frames,
                sample_rate,
                endpoint,
                ..
            }) => {
                let first = RecordedTiming { frames, sample_rate }
                    .duration()
                    .unwrap_or_default();
                let start = Duration::from_micros(callback_us).saturating_sub(first);
                let duration = tracks::read_end(root, take, index)
                    .ok()
                    .flatten()
                    .and_then(|end| {
                        RecordedTiming {
                            frames: end.accepted_frames,
                            sample_rate,
                        }
                        .duration()
                    });
                (endpoint.unwrap_or(label), start, duration)
            }
            _ => (label, Duration::ZERO, None),
        };
        result.push(PlaybackTrack {
            ordinal: index as u16,
            label: observation.0,
            offset: observation.1,
            duration: observation.2,
        });
    }
    // Delivery observations approximate alignment. An unobserved route starts at zero rather than inventing a delay or a missing block.
    let origin = result
        .iter()
        .filter(|track| track.duration.is_some())
        .map(|track| track.offset)
        .min()
        .unwrap_or_default();
    for track in &mut result {
        track.offset = track.offset.saturating_sub(origin);
    }
    result
}

#[derive(Serialize, Deserialize, Clone)]
struct RecordedTiming {
    frames: u64,
    sample_rate: u32,
}

impl RecordedTiming {
    fn duration(&self) -> Option<std::time::Duration> {
        let rate = u64::from(self.sample_rate);
        let seconds = self.frames.checked_div(rate)?;
        let nanos = (self.frames % rate) * 1_000_000_000 / rate;
        Some(std::time::Duration::new(seconds, nanos as u32))
    }
}

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

fn unix_now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(io::Error::other)
}

fn validate_take_id(id: &str) -> io::Result<()> {
    if (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        Ok(())
    } else {
        Err(invalid("Invalid capture-store take ID."))
    }
}

fn validate_selection(selection: &EngineSelection) -> io::Result<()> {
    if selection.executable.is_absolute() && selection.model.is_absolute() {
        Ok(())
    } else {
        Err(invalid(
            "Select the absolute local engine and GGUF model paths.",
        ))
    }
}

fn private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || crate::transcription::is_link(&meta) {
        return Err(invalid("Expected a private local job directory."));
    }
    Ok(())
}

fn lock_job(dir: &Path) -> io::Result<File> {
    lock_worker(dir, "worker.lock")
}

fn lock_worker(dir: &Path, name: &str) -> io::Result<File> {
    let path = dir.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if crate::transcription::is_link(&meta) || !meta.is_file() => {
            return Err(invalid("Unexpected worker lock."));
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    f.try_lock()?;
    Ok(f)
}

fn remove_export(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join("working.wav")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn sync_dir(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

fn publish(dir: &Path, name: &str, data: &impl Serialize, replace: bool) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file_mut(), data)?;
    tmp.as_file().sync_all()?;
    let path = dir.join(name);
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    sync_dir(dir)
}

fn regular_file(path: &Path) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if crate::transcription::is_link(&meta) || !meta.is_file() {
        return Err(invalid("Expected a regular private job file."));
    }
    File::open(path)
}

fn legacy_result(dir: &Path) -> io::Result<Option<JobResult>> {
    match regular_file(&dir.join("result.json")) {
        Ok(file) => parse_result(&file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn parse_result(file: &File) -> io::Result<Option<JobResult>> {
    read_valid_result(
        serde_json::from_reader(io::BufReader::new(file))
            .map(Some)
            .map_err(Into::into),
    )
}

fn read_valid_result(result: io::Result<Option<JobResult>>) -> io::Result<Option<JobResult>> {
    match result {
        Err(e)
            if e.get_ref()
                .and_then(|cause| cause.downcast_ref::<serde_json::Error>())
                .is_some_and(|cause| !cause.is_io()) =>
        {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Damaged transcription result: {e}"),
            ))
        }
        Ok(Some(value)) if value.raw.trim().is_empty() => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Damaged transcription result: empty raw text.",
        )),
        other => other,
    }
}

fn backup_damaged(dir: &Path, mut source: File, prefix: &str) -> io::Result<()> {
    let mut backup = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".json")
        .tempfile_in(dir)?;
    io::copy(&mut source, backup.as_file_mut())?;
    backup.as_file().sync_all()?;
    backup.keep()?;
    sync_dir(dir)
}

fn replace_damaged_result(
    dir: &Path,
    version: ImportVersion,
    result: &JobResult,
) -> io::Result<()> {
    let _speaker_lock = lock_worker(dir, "speaker.lock")?;
    let path = dir.join("result.json");
    let mut original = regular_file(&path)?;
    if ImportVersion::from_metadata(&original.metadata()?)? != version {
        return Err(invalid(
            "Transcription result changed during recovery; reopen it before retrying.",
        ));
    }
    match parse_result(&original) {
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {}
        Err(e) => return Err(e),
        Ok(_) => {
            return Err(invalid(
                "The transcript is now readable. Reopen the existing result.",
            ));
        }
    }
    original.rewind()?;
    backup_damaged(dir, original, "result.damaged-")?;
    let labels = dir.join("speaker-labels.json");
    match regular_file(&labels) {
        Ok(file) => {
            backup_damaged(dir, file, "speaker-labels.damaged-")?;
            fs::remove_file(labels)?;
            sync_dir(dir)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if ImportVersion::from_metadata(&fs::symlink_metadata(path)?)? != version {
        return Err(invalid(
            "The original changed while its backup was being saved; the result was not replaced.",
        ));
    }
    publish(dir, "result.json", result, true)
}

fn check_take_size(summary: capture_store::Summary) -> io::Result<()> {
    if summary.frames == 0
        || summary.frames > u64::from(u32::MAX - 36) / (2 * u64::from(summary.format.channels))
    {
        return Err(invalid(
            "Take has no PCM frames, or exceeds the engine's single RIFF/WAVE input limit.",
        ));
    }
    Ok(())
}

fn clear_speaker_scratch(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if crate::transcription::is_link(&meta) || !meta.is_dir() {
        return Err(invalid("Unexpected speaker workspace."));
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(random) = name
            .to_str()
            .and_then(|s| s.strip_prefix("pass-"))
            .and_then(|s| s.strip_suffix(".wav").or_else(|| s.strip_suffix(".gguf")))
        else {
            continue;
        };
        if random.len() == 12 && random.bytes().all(|b| b.is_ascii_alphanumeric()) {
            let meta = fs::symlink_metadata(entry.path())?;
            if !crate::transcription::is_link(&meta) && meta.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Import discovery and WAV inspection
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ImportReference {
    path: PathBuf,
    version: Option<ImportVersion>,
    duration: Option<Duration>,
}

impl PartialEq for ImportReference {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.version == other.version
    }
}

impl Eq for ImportReference {}

impl std::hash::Hash for ImportReference {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&(&self.path, &self.version), state);
    }
}

impl ImportReference {
    pub(crate) fn inspect(path: PathBuf) -> io::Result<Self> {
        let mut file = open_import(&path)?;
        let version = ImportVersion::imported(&file)?;
        let duration = inspect_import(&path, &mut file)?;
        let original = Self {
            version: Some(version),
            path,
            duration,
        };
        original.verify(&file)?;
        Ok(original)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn version(&self) -> Option<&ImportVersion> {
        self.version.as_ref()
    }

    pub(crate) fn verify(&self, file: &File) -> io::Result<()> {
        let expected = self
            .version
            .as_ref()
            .ok_or_else(|| invalid("No verified identity was recorded for this original."))?;
        if &ImportVersion::imported(file)? != expected {
            return Err(invalid("The imported audio changed after it was selected."));
        }
        Ok(())
    }

    pub fn open_verified(&self) -> io::Result<File> {
        let mut file = open_import(&self.path)?;
        self.verify(&file)?;
        inspect_import(&self.path, &mut file)?;
        file.rewind()?;
        Ok(file)
    }

    pub fn with_file<T>(&self, read: impl FnOnce(File) -> io::Result<T>) -> io::Result<T> {
        let mut file = open_import(&self.path)?;
        self.verify(&file)?;
        file.rewind()?;
        let value = read(file.try_clone()?)?;
        self.verify(&file)?;
        Ok(value)
    }
}

#[derive(Debug, Default)]
pub struct Discovery<T = PathBuf> {
    pub files: Vec<T>,
    /// Each skipped item has its own reason; an unreadable subfolder does not discard its siblings.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Report damaged receipts independently so other pending inputs and results remain accessible.
#[derive(Default, Debug)]
pub struct JobListing {
    pub jobs: Vec<Job>,
    pub unavailable: Vec<(String, String)>,
    pub import_expiries: Vec<(u64, String)>,
}

/// Path-only listing for existing clients. Use `discover_imports` when submitting the selection to a queue.
pub fn discover(path: &Path) -> io::Result<Discovery> {
    let found = discover_imports(path)?;
    Ok(Discovery {
        files: found.files.into_iter().map(|file| file.path).collect(),
        skipped: found.skipped,
    })
}

/// Probe each local file once and keep its identity, without holding a descriptor per file in a large folder.
pub fn discover_imports(path: &Path) -> io::Result<Discovery<ImportReference>> {
    let mut found = Discovery {
        files: Vec::new(),
        skipped: Vec::new(),
    };
    let mut todo = vec![std::path::absolute(path)?];
    while let Some(path) = todo.pop() {
        let result = (|| -> io::Result<()> {
            let checked = crate::transcription::checked_path_for_import(&path)?;
            if fs::symlink_metadata(&checked)?.is_dir() {
                for entry in fs::read_dir(checked)? {
                    match entry {
                        Ok(entry) => todo.push(entry.path()),
                        Err(e) => found.skipped.push((path.clone(), e.to_string())),
                    }
                }
            } else {
                found.files.push(ImportReference::inspect(checked)?);
            }
            Ok(())
        })();
        if let Err(e) = result {
            found.skipped.push((path, e.to_string()));
        }
    }
    found.files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    found.skipped.sort_unstable();
    Ok(found)
}

fn is_wav(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

fn is_riff_wave(file: &mut File) -> io::Result<bool> {
    let mut prefix = [0; 12];
    file.rewind()?;
    let header = file.read_exact(&mut prefix);
    file.rewind()?;
    match header {
        Ok(()) => Ok(&prefix[..4] == b"RIFF" && &prefix[8..] == b"WAVE"),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

fn inspect_import(path: &Path, file: &mut File) -> io::Result<Option<Duration>> {
    let worker = local_asr::media::worker_available()?;
    let wav = is_riff_wave(file)? || (!worker && is_wav(path));
    let duration = if wav {
        inspect_wav(file)?.map(|wav| wav.duration())
    } else {
        None
    };
    if worker || !wav {
        file.rewind()?;
        local_asr::media::probe_file(file.try_clone()?)?;
    }
    Ok(duration)
}

fn open_import(path: &Path) -> io::Result<File> {
    if !path.extension().is_some_and(|ext| {
        local_asr::media::IMPORT_EXTENSIONS
            .iter()
            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
    }) || !fs::symlink_metadata(path)?.is_file()
    {
        return Err(invalid(
            "Select a regular file with a supported audio extension.",
        ));
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // Deny writes and replacement for the lifetime of this reader.
    }
    options.open(path)
}

struct WavPcm16 {
    format: capture_store::PcmFormat,
    start: u64,
    frames: u64,
}

impl WavPcm16 {
    fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.frames as f64 / f64::from(self.format.sample_rate))
    }
}

fn inspect_wav(file: &mut File) -> io::Result<Option<WavPcm16>> {
    let metadata = file.metadata()?;
    let mut riff = [0; 12];
    file.read_exact(&mut riff)?;
    let end = u64::from(u32::from_le_bytes(riff[4..8].try_into().unwrap())) + 8;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" || end > metadata.len() {
        return Err(invalid("Expected a finalized RIFF/WAVE file."));
    }
    let mut pos = 12;
    let mut block = None;
    let mut data = None;
    let mut pcm16 = None;
    while pos + 8 <= end {
        file.seek(SeekFrom::Start(pos))?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let size = u64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
        pos += 8 + size;
        if pos > end {
            return Err(invalid("Truncated WAV chunk."));
        }
        match &chunk[..4] {
            b"fmt " if block.is_none() && size >= 16 => {
                let mut fmt = [0; 40];
                file.read_exact(&mut fmt[..size.min(40) as usize])?;
                let mut tag = u16::from_le_bytes([fmt[0], fmt[1]]);
                if tag == 0xfffe
                    && size >= 40
                    && fmt[26..40] == [0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
                {
                    tag = u16::from_le_bytes([fmt[24], fmt[25]]);
                }
                let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
                let align = u16::from_le_bytes([fmt[12], fmt[13]]);
                if !matches!((tag, bits), (1, 8 | 16 | 24 | 32) | (3, 32 | 64))
                    || channels == 0
                    || align == 0
                    || channels.checked_mul(bits / 8) != Some(align)
                    || fmt[4..8] == [0; 4]
                {
                    return Err(invalid(
                        "Unsupported WAV format; use uncompressed PCM or IEEE float.",
                    ));
                }
                block = Some(align);
                let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
                if fmt[..2] == [1, 0] && bits == 16 && rate > 0 {
                    pcm16 = Some(capture_store::PcmFormat {
                        sample_rate: rate,
                        channels,
                    });
                }
            }
            b"data" if data.is_none() => data = Some((pos - size, size)),
            b"data" => return Err(invalid("Multiple WAV data chunks are not supported.")),
            _ => {}
        }
        pos += size % 2;
    }
    match (block, data) {
        (Some(block), Some((start, size))) if size > 0 && size.is_multiple_of(u64::from(block)) => {
            Ok(pcm16.map(|format| WavPcm16 {
                format,
                start,
                frames: size / u64::from(block),
            }))
        }
        _ => Err(invalid("Missing or incomplete WAV audio frames.")),
    }
}

// ---------------------------------------------------------------------------
// Speaker annotations (non-live retention surface)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct SpeakerReceipt {
    job_id: String,
    spans: Vec<SpeakerSpan>,
}

#[derive(Serialize, Deserialize)]
struct SpeakerSpan {
    start_ms: u64,
    end_ms: u64,
    speaker: Option<u8>,
    text_bytes: usize,
}

impl SpeakerReceipt {
    fn from_segments(id: &str, segments: &[SpeakerSegment]) -> Self {
        Self {
            job_id: id.to_owned(),
            spans: segments
                .iter()
                .map(|segment| SpeakerSpan {
                    start_ms: segment.start_ms,
                    end_ms: segment.end_ms,
                    speaker: segment.speaker,
                    text_bytes: segment.text.len(),
                })
                .collect(),
        }
    }

    fn restore(&self, id: &str, mut raw: &str) -> io::Result<Vec<SpeakerSegment>> {
        let damaged = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid speaker-label receipt.",
            )
        };
        if self.job_id != id || !self.spans.iter().any(|span| span.speaker.is_some()) {
            return Err(damaged());
        }
        let mut segments = Vec::new();
        let mut previous_start = 0;
        for span in &self.spans {
            if span.start_ms < previous_start
                || span.start_ms >= span.end_ms
                || span
                    .speaker
                    .is_some_and(|number| !(1..=8).contains(&number))
            {
                return Err(damaged());
            }
            let (text, rest) = raw
                .trim_start()
                .split_at_checked(span.text_bytes)
                .ok_or_else(damaged)?;
            if text.is_empty() || text.trim_end() != text {
                return Err(damaged());
            }
            segments.push(SpeakerSegment {
                start_ms: span.start_ms,
                end_ms: span.end_ms,
                speaker: span.speaker,
                text: text.to_owned(),
            });
            previous_start = span.start_ms;
            raw = rest;
        }
        if !raw.trim().is_empty() {
            return Err(damaged());
        }
        Ok(segments)
    }
}

#[derive(Clone, Debug)]
struct SegmentedSpeakerWord {
    start_ms: u64,
    text: String,
}

#[derive(Clone, Debug)]
struct SegmentedSpeakerSession {
    origin_ms: u64,
    end_ms: Option<u64>,
    spans: Vec<SpeakerSegment>,
}

#[derive(Clone, Copy, Debug)]
struct AlignedTranscriptWord {
    start_ms: u64,
    byte_start: usize,
    byte_end: usize,
}

fn align_transcript_words(
    raw: &str,
    words: &[SegmentedSpeakerWord],
) -> Option<Vec<AlignedTranscriptWord>> {
    let mut rendered = String::new();
    let mut pieces = Vec::with_capacity(words.len());
    for word in words {
        let start = rendered.len();
        rendered.push_str(&word.text);
        pieces.push((start, rendered.len(), word.start_ms));
    }
    let rendered_trimmed = rendered.trim();
    if rendered_trimmed.is_empty() || rendered_trimmed != raw.trim() {
        return None;
    }
    let rendered_lead = rendered.len() - rendered.trim_start().len();
    let raw_lead = raw.len() - raw.trim_start().len();
    let base = raw_lead as isize - rendered_lead as isize;
    let mut aligned = Vec::with_capacity(words.len());
    let mut previous_end = 0usize;
    for (start, end, start_ms) in pieces {
        let piece = &rendered[start..end];
        if piece.trim().is_empty() {
            continue;
        }
        let lead = piece.len() - piece.trim_start().len();
        let trimmed_end = piece.trim_end().len();
        let raw_start = (start + lead) as isize + base;
        let raw_end = (start + trimmed_end) as isize + base;
        if raw_start < 0 || raw_end <= raw_start || raw_end as usize > raw.len() {
            return None;
        }
        let (byte_start, byte_end) = (raw_start as usize, raw_end as usize);
        if !raw.is_char_boundary(byte_start)
            || !raw.is_char_boundary(byte_end)
            || byte_start < previous_end
        {
            return None;
        }
        if aligned
            .last()
            .is_some_and(|previous: &AlignedTranscriptWord| previous.start_ms > start_ms)
        {
            return None;
        }
        aligned.push(AlignedTranscriptWord {
            start_ms,
            byte_start,
            byte_end,
        });
        previous_end = byte_end;
    }
    (!aligned.is_empty()).then_some(aligned)
}

fn merge_segmented_speaker_spans(
    raw: &str,
    mut sessions: Vec<SegmentedSpeakerSession>,
    duration_ms: Option<u64>,
    transcript: &[SegmentedSpeakerWord],
) -> io::Result<Vec<SpeakerSegment>> {
    let Some(aligned) = align_transcript_words(raw, transcript) else {
        return Ok(Vec::new());
    };
    sessions.sort_by_key(|session| session.origin_ms);
    for session in &mut sessions {
        session.spans.sort_by_key(|span| (span.start_ms, span.end_ms));
    }
    let mut segments: Vec<SpeakerSegment> = Vec::new();
    let mut cursor = 0usize;
    let mut previous_start = 0u64;
    let mut next_word = 0usize;
    for session in sessions {
        let end_limit = session.end_ms.or(duration_ms).unwrap_or(u64::MAX);
        if end_limit <= session.origin_ms {
            continue;
        }
        let interval_start = aligned.partition_point(|word| word.start_ms < session.origin_ms);
        let interval_end = aligned.partition_point(|word| word.start_ms < end_limit);
        if interval_start >= interval_end {
            continue;
        }
        let mut local_floor = next_word.max(interval_start);
        let mut matched = Vec::new();
        let mut matched_word_end = 0usize;
        let mut valid = true;
        for span in &session.spans {
            let Some(speaker) = span.speaker else {
                continue;
            };
            let trimmed = span.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut found = None;
            let mut count = 0usize;
            for (offset, _) in raw.match_indices(trimmed) {
                let start = offset;
                let end = offset + trimmed.len();
                let first = aligned.partition_point(|word| word.byte_start < start);
                let last = aligned.partition_point(|word| word.byte_end < end);
                let Some(first_word) = aligned.get(first) else {
                    continue;
                };
                let Some(last_word) = aligned.get(last) else {
                    continue;
                };
                if first_word.byte_start != start
                    || last_word.byte_end != end
                    || first < local_floor
                    || first < interval_start
                    || last >= interval_end
                    || last < first
                {
                    continue;
                }
                found = Some((first, last, start, end));
                count += 1;
            }
            if count != 1 {
                valid = false;
                break;
            }
            let (_first, last, start, end) = found.expect("unique match");
            matched.push((start, end, speaker, span.start_ms, span.end_ms));
            matched_word_end = last + 1;
            local_floor = last + 1;
        }
        if !valid || matched.is_empty() {
            continue;
        }
        for (start, end, speaker, span_start, span_end) in matched {
            let gap = raw[cursor..start].trim();
            if !gap.is_empty() {
                let last_end = segments.last().map_or(0, |segment| segment.end_ms);
                let gap_start = last_end.max(previous_start);
                let gap_end = span_start.max(gap_start.saturating_add(1));
                let gap_segment = SpeakerSegment {
                    start_ms: gap_start,
                    end_ms: gap_end,
                    speaker: None,
                    text: gap.to_owned(),
                };
                previous_start = gap_segment.start_ms;
                segments.push(gap_segment);
            }
            let start_ms = span_start.max(previous_start);
            let end_ms = span_end.max(start_ms.saturating_add(1));
            let segment = SpeakerSegment {
                start_ms,
                end_ms,
                speaker: Some(speaker),
                text: raw[start..end].to_owned(),
            };
            previous_start = segment.start_ms;
            segments.push(segment);
            cursor = end;
        }
        next_word = matched_word_end.max(next_word);
    }
    let trailing = raw[cursor..].trim();
    if !trailing.is_empty() && segments.iter().any(|segment| segment.speaker.is_some()) {
        let last_end = segments.last().map_or(0, |segment| segment.end_ms);
        let gap_start = last_end.max(previous_start);
        let gap_end = duration_ms
            .map_or(gap_start.saturating_add(1000), |duration| duration)
            .max(gap_start.saturating_add(1));
        segments.push(SpeakerSegment {
            start_ms: gap_start,
            end_ms: gap_end,
            speaker: None,
            text: trailing.to_owned(),
        });
    }
    if !segments.iter().any(|segment| segment.speaker.is_some()) {
        return Ok(Vec::new());
    }
    Ok(segments)
}

fn single_speaker_segment(duration: Option<Duration>, plain: &JobResult) -> io::Result<SpeakerSegment> {
    let end_ms = duration
        .map(|duration| duration.as_nanos().div_ceil(1_000_000) as u64)
        .filter(|end| *end > 0)
        .ok_or_else(|| invalid("The transcript has no verified recorded duration."))?;
    Ok(SpeakerSegment {
        start_ms: 0,
        end_ms,
        speaker: Some(1),
        text: plain.raw.trim().to_owned(),
    })
}

// ---------------------------------------------------------------------------
// Streaming transcription for imports and explicit recovery
// ---------------------------------------------------------------------------

fn join_segments(segments: &[CommittedSegment]) -> String {
    let mut raw = String::new();
    for segment in segments {
        let text = segment.text.trim();
        if text.is_empty() {
            continue;
        }
        if !raw.is_empty() {
            raw.push(' ');
        }
        raw.push_str(text);
    }
    raw
}

fn stored_words(segments: &[CommittedSegment]) -> Option<Vec<(u32, Option<u32>, String)>> {
    if segments.is_empty() || segments.iter().any(|segment| segment.words.is_empty()) {
        return None;
    }
    let mut words = Vec::new();
    for (segment_index, segment) in segments.iter().enumerate() {
        for (word_index, word) in segment.words.iter().enumerate() {
            let mut text = word.text.clone();
            if segment_index == 0 && word_index == 0 {
                text = text.trim_start().to_owned();
            } else if word_index == 0 && !text.starts_with(char::is_whitespace) {
                text.insert(0, ' ');
            }
            if segment_index + 1 == segments.len() && word_index + 1 == segment.words.len() {
                text = text.trim_end().to_owned();
            }
            if !text.is_empty() {
                words.push((
                    word.start.max(0) as u32,
                    Some(word.end.max(0) as u32),
                    text,
                ));
            }
        }
    }
    (!words.is_empty()).then_some(words)
}

struct PipelineResult {
    raw: String,
    timing: Option<ImportTiming>,
}

fn run_windowed_pipeline(
    store: &JobStore,
    selection: &EngineSelection,
    progress: Option<&ProgressObserver>,
    attempt: Option<&ImportAttempt>,
    total: Option<Duration>,
    feed: impl FnOnce(
        &mut (dyn FnMut(&[i16]) -> io::Result<()> + Send),
    ) -> io::Result<()>,
) -> io::Result<PipelineResult> {
    let cancellation = &store.cancellation;
    cancellation.check()?;
    if let Some(attempt) = attempt {
        if let Some(total) = total {
            attempt.set_audio_total(total);
        }
    }
    let engine = store.engine(selection, true).map_err(io::Error::other)?;
    let mut backend = CrispBackend::from_engine(engine, cancellation.clone(), false);
    backend.prepare().map_err(io::Error::other)?;
    let options = StreamingOptions::default();
    let owned_audio_only = !backend.supports_overlap_timings();
    let decode_options = options.clone();
    let segments = Arc::new(Mutex::new(Vec::<CommittedSegment>::new()));
    let sink_segments = Arc::clone(&segments);
    let mut session = TranscriptionSession::new(
        options,
        StreamingCorrections::empty(),
        move |window| decode_window(&mut backend, window, owned_audio_only, &decode_options),
        move |segment| {
            sink_segments.lock().unwrap().push(segment);
            Ok(())
        },
    )
    .map_err(io::Error::other)?;
    let mut digest = Sha256::new();
    let mut frames = 0u64;
    let attempt_ref = attempt.cloned();
    let observer_attempt = attempt_ref.clone();
    session = session.with_processed_observer(move |frames: u64, _elapsed_ms: u64| {
        let duration = Duration::from_secs_f64(frames as f64 / 16_000.0);
        if let Some(attempt) = &observer_attempt {
            attempt.report_audio(duration);
        }
    });
    let mut feed_error: Option<io::Error> = None;
    let feed_result = feed(&mut |pcm: &[i16]| -> io::Result<()> {
        cancellation.check()?;
        local_asr::media::hash_pcm16(&mut digest, pcm);
        frames = frames.saturating_add(pcm.len() as u64);
        if let Some(attempt) = &attempt_ref {
            attempt.report_decode_start(Duration::from_secs_f64(frames as f64 / 16_000.0));
        }
        if let Some(observe) = progress {
            observe(JobProgress::MediaProcessed(Duration::from_secs_f64(
                frames as f64 / 16_000.0,
            )));
        }
        session.accept(pcm).map_err(io::Error::other)
    });
    if let Err(error) = feed_result {
        feed_error = Some(error);
    }
    if let Some(error) = feed_error {
        session.close();
        return Err(error);
    }
    session.finish()?;
    session.close();
    drop(session);
    let segments = Arc::try_unwrap(segments)
        .map_err(|_| io::Error::other("pipeline segment sink still borrowed"))?
        .into_inner()
        .unwrap();
    let raw = join_segments(&segments);
    let timing = stored_words(&segments).map(|words| ImportTiming {
        clock: super::ImportClock::Wav { rate: 16_000 },
        frames,
        pcm_sha256: digest.finalize().into(),
        words,
    });
    Ok(PipelineResult { raw, timing })
}

/// Feed any supported audio file as 16 kHz mono PCM. Plain PCM16 WAV reads
/// directly without the codec worker; other formats use the packaged decoder.
fn feed_audio_file(
    mut file: File,
    is_wav_path: bool,
    cancellation: &Cancellation,
    sink: &mut (dyn FnMut(&[i16]) -> io::Result<()> + Send),
) -> io::Result<()> {
    let worker = local_asr::media::worker_available()?;
    let wav = if is_riff_wave(&mut file)? || (!worker && is_wav_path) {
        inspect_wav(&mut file)?
    } else {
        None
    };
    if let Some(wav) = wav {
        file.seek(SeekFrom::Start(wav.start))?;
        let channels = usize::from(wav.format.channels);
        let frame_bytes = channels * 2;
        let mut resampler = Resampler::default();
        let format = InputFormat {
            sample_rate: wav.format.sample_rate,
            channels: wav.format.channels,
        };
        let mut remaining = wav.frames;
        let mut bytes = vec![0u8; 16_000 * frame_bytes];
        while remaining > 0 {
            cancellation.check()?;
            let take_frames = remaining.min(16_000) as usize;
            let take_bytes = take_frames * frame_bytes;
            file.read_exact(&mut bytes[..take_bytes])?;
            let samples: Vec<i16> = bytes[..take_bytes]
                .chunks_exact(2)
                .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let mono = resampler.accept(format, &samples);
            if !mono.is_empty() {
                sink(&mono)?;
            }
            remaining -= take_frames as u64;
        }
        let tail = resampler.finish();
        if !tail.is_empty() {
            sink(&tail)?;
        }
        return Ok(());
    }
    file.rewind()?;
    local_asr::media::visit_pcm16(file, cancellation, |pcm| sink(pcm))
        .map_err(io::Error::other)
}

fn transcribe_import_file(
    store: &JobStore,
    manifest: &Manifest,
    original: &ImportReference,
    progress: Option<&ProgressObserver>,
) -> io::Result<PipelineResult> {
    original.with_file(|file| {
        let is_wav_path = is_wav(original.path());
        run_windowed_pipeline(
            store,
            &manifest.selection,
            progress,
            store.import_attempt.as_ref(),
            original.duration,
            |sink| feed_audio_file(file, is_wav_path, &store.cancellation, sink),
        )
    })
}

fn transcribe_take_journal(
    store: &JobStore,
    selection: &EngineSelection,
    take_id: &str,
    progress: Option<&ProgressObserver>,
) -> io::Result<(String, capture_store::Summary)> {
    let mut recovered = Store::open(&store.root)?.recover(take_id)?;
    let summary = recovered.summary();
    check_take_size(summary)?;
    let format = summary.format;
    let input = InputFormat {
        sample_rate: format.sample_rate,
        channels: format.channels,
    };
    let result = run_windowed_pipeline(
        store,
        selection,
        progress,
        None,
        None,
        |sink| {
            let mut resampler = Resampler::default();
            recovered.visit(|record| {
                if let Record::Pcm(bytes) = record {
                    store.cancellation.check()?;
                    let samples: Vec<i16> = bytes
                        .chunks_exact(2)
                        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                        .collect();
                    let mono = resampler.accept(input, &samples);
                    if !mono.is_empty() {
                        sink(&mono)?;
                    }
                }
                Ok(())
            })?;
            let tail = resampler.finish();
            if !tail.is_empty() {
                sink(&tail)?;
            }
            Ok(())
        },
    )?;
    Ok((result.raw, summary))
}

fn transcribe_retained_primary(
    store: &JobStore,
    id: &str,
    selection: &EngineSelection,
    progress: Option<&ProgressObserver>,
) -> io::Result<String> {
    let (format, file, _frames) = retention::verified_asset(&store.root, id, 0, unix_now()?)?
        .ok_or_else(|| invalid("The retained primary audio is unavailable or has expired."))?;
    let is_wav_path = matches!(format, retention::AudioFormat::Wav);
    let result = run_windowed_pipeline(
        store,
        selection,
        progress,
        None,
        None,
        |sink| feed_audio_file(file, is_wav_path, &store.cancellation, sink),
    )?;
    Ok(result.raw)
}

// ---------------------------------------------------------------------------
// JobStore
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct JobStore {
    pub(super) root: PathBuf,
    pub(super) jobs: PathBuf,
    pub(super) cancellation: Cancellation,
    import_attempt: Option<ImportAttempt>,
    background_gate: Option<(Arc<AtomicBool>, bool)>,
    speaker_proof: Option<LiveSpeakerProof>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionAudio {
    Journal,
    RetainedPrimary,
}

impl JobStore {
    /// `root` is the existing private capture-store root, normally protected by AppData's instance lock.
    pub fn open(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let jobs = root.join("transcription-jobs");
        let new_directory = !jobs.try_exists()?;
        private_directory(&jobs)?;
        if new_directory {
            sync_dir(&root)?;
        }
        Ok(Self {
            root,
            jobs,
            cancellation: Cancellation::default(),
            import_attempt: None,
            background_gate: None,
            speaker_proof: None,
        })
    }

    pub fn with_cancellation(mut self, cancellation: Cancellation) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub fn with_import_attempt(mut self, attempt: ImportAttempt) -> Self {
        self.cancellation = attempt.recognition.clone();
        self.import_attempt = Some(attempt);
        self
    }

    pub fn with_background_gate(mut self, gate: Arc<AtomicBool>, reuse_resident: bool) -> Self {
        self.background_gate = Some((gate, reuse_resident));
        self
    }

    pub fn with_live_speaker_proof(mut self, proof: LiveSpeakerProof) -> Self {
        self.speaker_proof = Some(proof);
        self
    }

    fn engine(&self, selection: &EngineSelection, windowed: bool) -> io::Result<CrispAsr> {
        let engine = selection.engine(&self.cancellation)?;
        Ok(match &self.background_gate {
            Some((gate, reuse)) => engine.for_background(gate.clone(), *reuse && windowed),
            None => engine,
        })
    }

    pub fn enqueue_file(&self, path: &Path, selection: &EngineSelection) -> io::Result<Job> {
        let original = ImportReference::inspect(crate::transcription::checked_path_for_import(path)?)?;
        self.enqueue_file_inner(original, selection, None)
    }

    pub fn enqueue_file_with_retention(
        &self,
        path: &Path,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        policy.validate()?;
        let original = ImportReference::inspect(crate::transcription::checked_path_for_import(path)?)?;
        self.enqueue_file_inner(original, selection, Some(policy.for_import()))
    }

    pub fn enqueue_discovered_with_retention(
        &self,
        original: &ImportReference,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        policy.validate()?;
        let _verified = original.open_verified()?;
        self.enqueue_file_inner(original.clone(), selection, Some(policy.for_import()))
    }

    pub fn pending_imports(&self) -> io::Result<HashMap<ImportReference, Job>> {
        let mut pending = HashMap::new();
        for job in self.list()? {
            // A re-transcription child shares its original file's reference but belongs to its History root, not to the user's pending import queue. Even a failed or cancelled child must never shadow a fresh selection of the same external file.
            if !matches!(job.source, JobSource::File(_))
                || job.audio_parent.is_some()
                || job.status == JobStatus::Completed
            {
                continue;
            }
            if job.status == JobStatus::DamagedResult
                && retention::status(&self.root, &job.id, unix_now()?)?.is_some()
            {
                continue;
            }
            if let Some(original) = self.import_reference(&job.id)?
                && original.version.is_some()
            {
                pending.insert(original, job);
            }
        }
        Ok(pending)
    }

    pub fn archive_import_audio(&self, id: &str, now: u64) -> io::Result<retention::ArchiveOutcome> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let JobSource::File(path) = manifest.source else {
            return Err(invalid("Expected an imported file job."));
        };
        retention::archive_import(&self.root, id, now, &path)
    }

    pub fn import_reference(&self, id: &str) -> io::Result<Option<ImportReference>> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        Ok(manifest.import_reference())
    }

    fn enqueue_file_inner(
        &self,
        original: ImportReference,
        selection: &EngineSelection,
        retention: Option<RetentionPolicy>,
    ) -> io::Result<Job> {
        validate_selection(selection)?;
        let tmp = tempfile::Builder::new()
            .prefix("file-")
            .tempdir_in(&self.jobs)?;
        publish(
            tmp.path(),
            "job.json",
            &Manifest {
                primary_timing: None,
                playback_tracks: Vec::new(),
                one_speaker: false,
                import_version: original.version,
                import_duration: original.duration,
                import_cancelled: false,
                relabel_speaker_model: None,
                speaker_intent: None,
                speaker_request_generation: 0,
                relabel_parent: None,
                relabel_audio: None,
                audio_parent: None,
                source: JobSource::File(original.path),
                selection: selection.clone(),
                retention,
                streamed_live: false,
                capture_warning: None,
            },
            false,
        )?;
        let dir = tmp.keep();
        sync_dir(&self.jobs)?;
        self.get(dir.file_name().unwrap().to_str().unwrap())
    }

    pub fn enqueue_take(&self, take_id: &str, selection: &EngineSelection) -> io::Result<Job> {
        self.enqueue_take_inner(take_id, selection, None, false)
    }

    pub fn enqueue_take_with_retention(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        self.enqueue_stopped_take(take_id, selection, policy)
    }

    pub fn enqueue_recovered_take(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        legacy_text: Option<retention::RetentionWindow>,
    ) -> io::Result<Job> {
        let dir = self.directory(&format!("take-{take_id}"))?;
        let fallback = match regular_file(&dir.join("result.json")) {
            Ok(_) => None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some(RetentionPolicy {
                text: legacy_text,
                audio: None,
                audio_format: retention::AudioFormat::Wav,
                import_max_seconds: None,
                import_max_mb: None,
            }),
            Err(e) => return Err(e),
        };
        self.enqueue_take_inner(take_id, selection, fallback, false)
    }

    pub fn enqueue_stopped_take(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        policy.validate()?;
        self.enqueue_take_inner(take_id, selection, Some(policy), false)
    }

    /// Enqueue the job for a capture that already ran the live streaming
    /// session. Its committed journal words are final; this job must never
    /// restart recognition over saved audio.
    pub fn enqueue_streamed_take(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        policy.validate()?;
        self.enqueue_take_inner(take_id, selection, Some(policy), true)
    }

    fn enqueue_take_inner(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        retention: Option<RetentionPolicy>,
        streamed_live: bool,
    ) -> io::Result<Job> {
        validate_take_id(take_id)?;
        let id = format!("take-{take_id}");
        let dir = self.directory(&id)?;
        match self.get(&id) {
            Ok(existing) => return Ok(existing),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        validate_selection(selection)?;
        let mut selection = selection.clone();
        let mut streamed_live = streamed_live;
        let (retention, one_speaker) =
            if let Some(capture) = capture_consent::snapshot(&self.root, take_id)? {
                selection.language = capture.language;
                streamed_live |= capture.streamed_live;
                (Some(capture.policy), capture.one_speaker)
            } else {
                (retention, false)
            };
        let capture_warning = match recording::read_live_warning(&self.root, take_id) {
            Ok(warning) => warning,
            Err(_) => None,
        };
        private_directory(&dir)?;
        let manifest = Manifest {
            primary_timing: None,
            one_speaker,
            playback_tracks: if retention.is_some_and(|policy| policy.audio.is_some()) {
                playback_tracks(&self.root, take_id)
            } else {
                Vec::new()
            },
            source: JobSource::Take(take_id.to_owned()),
            selection,
            retention,
            import_version: None,
            import_duration: None,
            import_cancelled: false,
            relabel_speaker_model: None,
            speaker_intent: None,
            speaker_request_generation: 0,
            relabel_parent: None,
            relabel_audio: None,
            audio_parent: None,
            streamed_live,
            capture_warning,
        };
        match publish(&dir, "job.json", &manifest, false) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            other => other?,
        }
        let _ = recording::clear_live_warning(&self.root, take_id);
        sync_dir(&self.jobs)?;
        self.get(&id)
    }

    pub fn list(&self) -> io::Result<Vec<Job>> {
        Ok(self.scan()?.jobs)
    }

    pub fn referenced_engine_paths(&self) -> io::Result<BTreeSet<PathBuf>> {
        let mut referenced = BTreeSet::new();
        for entry in fs::read_dir(&self.jobs)? {
            let entry = entry?;
            let dir = entry.path();
            let metadata = fs::symlink_metadata(&dir)?;
            if crate::transcription::is_link(&metadata) {
                return Err(invalid("Unsafe job directory in the job store."));
            }
            if !metadata.is_dir() {
                continue;
            }
            let manifest = dir.join("job.json");
            let manifest_metadata = match fs::symlink_metadata(&manifest) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if crate::transcription::is_link(&manifest_metadata) || !manifest_metadata.is_file() {
                return Err(invalid("Job manifest must be a regular file."));
            }
            if manifest_metadata.len() > 4 * 1024 * 1024 {
                return Err(invalid("Job manifest is too large to inspect."));
            }
            let bytes = fs::read(&manifest)?;
            let value: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|_| invalid("Job manifest is malformed."))?;
            if let Some(executable) = value
                .get("selection")
                .and_then(|selection| selection.get("executable"))
                .and_then(|executable| executable.as_str())
            {
                let path = PathBuf::from(executable);
                referenced.insert(path.clone());
                if let Ok(canonical) = path.canonicalize() {
                    referenced.insert(canonical);
                }
            }
        }
        Ok(referenced)
    }

    /// Remove expired unpublished import text and return its next maintenance deadline, if any.
    pub fn maintain_import_recovery(&self, id: &str, now: u64) -> io::Result<Option<u64>> {
        if !id.starts_with("file-") {
            return Ok(None);
        }
        let dir = self.directory(id)?;
        import_recovery_sweep(
            &dir,
            || {
                let manifest: Manifest =
                    serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
                if !manifest.source.is_import() {
                    return Err(invalid("Expected an imported file job."));
                }
                // A damaged result is reported separately. It cannot extend the lifetime of pending words.
                if retention::status(&self.root, id, now)
                    .ok()
                    .flatten()
                    .is_some_and(|s| s.completed)
                {
                    return Ok(None);
                }
                Ok(manifest.retention.and_then(|policy| policy.text))
            },
            now,
        )
    }

    pub fn scan(&self) -> io::Result<JobListing> {
        let mut listing = JobListing::default();
        let now = unix_now()?;
        for entry in fs::read_dir(&self.jobs)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || crate::transcription::is_link(&fs::symlink_metadata(entry.path())?)
            {
                continue;
            }
            let id = entry.file_name();
            let Some(id) = id.to_str().filter(|s| crate::transcription::valid_job_id(s)) else {
                continue;
            };
            match self.maintain_import_recovery(id, now) {
                Ok(Some(deadline)) => listing.import_expiries.push((deadline, id.to_owned())),
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    listing
                        .unavailable
                        .push((id.to_owned(), format!("Import recovery cleanup: {error}")));
                }
                _ => {}
            }
            match self.get(id) {
                Ok(job) => {
                    if let Err(e) = self.clear_abandoned_export(id) {
                        listing
                            .unavailable
                            .push((id.to_owned(), format!("Temporary audio cleanup: {e}")));
                    }
                    if retention::transcript_deleted(&self.root, id).unwrap_or_default()
                        && regular_file(&entry.path().join("result.json")).is_ok()
                        && let Err(error) = self.delete_transcript(id)
                    {
                        listing
                            .unavailable
                            .push((id.to_owned(), format!("Transcript deletion cleanup: {error}")));
                    }
                    listing.jobs.push(job);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => listing.unavailable.push((id.to_owned(), e.to_string())),
            }
        }
        listing.jobs.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        listing.unavailable.sort_unstable();
        Ok(listing)
    }

    pub fn get(&self, id: &str) -> io::Result<Job> {
        self.read_job(id).map(|(job, _)| job)
    }

    pub fn playback_tracks(&self, id: &str) -> io::Result<Vec<PlaybackTrack>> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        if manifest.playback_tracks.is_empty()
            && let JobSource::Take(take) = manifest.source
        {
            return Ok(playback_tracks(&self.root, &take));
        }
        Ok(manifest.playback_tracks)
    }

    pub fn read_job(&self, id: &str) -> io::Result<(Job, Option<JobResult>)> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let now = unix_now()?;
        let managed = retention::status(&self.root, id, now)?;
        let payload = match &managed {
            Some(_) => read_valid_result(retention::read_text(&self.root, id, now)),
            None if manifest.retention.is_some() => Ok(None),
            None => legacy_result(&dir),
        };
        let (status, result) = match payload {
            Ok(Some(result)) => (JobStatus::Completed, Some(result)),
            Ok(None) if managed.is_some_and(|s| s.completed) => (JobStatus::Completed, None),
            Ok(None) => (JobStatus::Pending, None),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => (JobStatus::DamagedResult, None),
            Err(e) => return Err(e),
        };
        Ok((
            Job {
                id: id.to_owned(),
                source: manifest.source,
                selection: manifest.selection,
                status,
                import_cancelled: status != JobStatus::Completed && manifest.import_cancelled,
                retention: manifest.retention,
                recorded_duration: manifest.primary_timing.and_then(|t| t.duration()),
                import_duration: manifest.import_duration,
                import_speaker_model: manifest.relabel_speaker_model,
                one_speaker: manifest.one_speaker,
                audio_parent: manifest.audio_parent,
            },
            result,
        ))
    }

    pub fn result(&self, id: &str) -> io::Result<Option<JobResult>> {
        let dir = self.directory(id)?;
        if !dir.try_exists()? {
            return Ok(None);
        }
        let now = unix_now()?;
        if retention::status(&self.root, id, now)?.is_some() {
            return read_valid_result(retention::read_text(&self.root, id, now));
        }
        match regular_file(&dir.join("job.json")) {
            Ok(f) => {
                let manifest: Manifest = serde_json::from_reader(f)?;
                if manifest.retention.is_some() {
                    return Ok(None);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        legacy_result(&dir)
    }

    pub fn delete_transcript(&self, id: &str) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _worker = lock_job(&dir)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let now = unix_now()?;
        if manifest.retention.is_none()
            && let Some(result) = legacy_result(&dir)?
        {
            let _speaker = lock_worker(&dir, "speaker.lock")?;
            let labels = dir.join("speaker-labels.json");
            let owned_labels = regular_file(&labels).ok().is_some_and(|file| {
                serde_json::from_reader::<_, SpeakerReceipt>(io::BufReader::new(file))
                    .is_ok_and(|receipt| receipt.restore(id, &result.raw).is_ok())
            });
            retention::prepare_legacy_transcript_deletion(&self.root, id, now)?;
            if owned_labels {
                fs::remove_file(labels)?;
            }
            fs::remove_file(dir.join("result.json"))?;
            sync_dir(&dir)?;
        }
        retention::delete_transcript(&self.root, id)?;
        Ok(())
    }

    /// Pin or unpin the retained transcript using its recorded retention window for any fresh unpin countdown.
    pub fn set_text_pinned(&self, id: &str, pinned: bool, now: u64) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _worker = lock_job(&dir)?;
        retention::set_text_pinned(&self.root, id, pinned, now)
    }

    /// Pin or unpin retained live audio tracks without affecting the transcript or original import.
    pub fn set_audio_pinned(&self, id: &str, pinned: bool, now: u64) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _worker = lock_job(&dir)?;
        retention::set_audio_pinned(&self.root, id, pinned, now)
    }

    /// Explicitly delete retained audio while keeping the transcript and any external import.
    pub fn delete_audio(&self, id: &str) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _worker = lock_job(&dir)?;
        retention::delete_audio(&self.root, id)
    }

    pub fn set_import_cancelled(&self, id: &str, cancelled: bool) -> io::Result<Job> {
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut job = self.get(id)?;
        if !job.source.is_import() {
            return Err(invalid("Expected an imported file job."));
        }
        if job.status != JobStatus::Completed && job.import_cancelled != cancelled {
            let mut manifest: Manifest =
                serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
            manifest.import_cancelled = cancelled;
            publish(&dir, "job.json", &manifest, true)?;
            job.import_cancelled = cancelled;
        }
        Ok(job)
    }

    pub fn reselect(&self, id: &str, selection: &EngineSelection) -> io::Result<Job> {
        validate_selection(selection)?;
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let job = self.get(id)?;
        if job.status == JobStatus::Completed {
            return Err(invalid("This job already has a committed result."));
        }
        let mut manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        manifest.selection = selection.clone();
        publish(&dir, "job.json", &manifest, true)?;
        self.get(id)
    }

    pub fn run(&self, id: &str, vocabulary: &Vocabulary) -> io::Result<JobResult> {
        self.run_inner(id, vocabulary, None, None, None)
    }

    pub fn run_with_retention(
        &self,
        id: &str,
        vocabulary: &Vocabulary,
        policy: RetentionPolicy,
    ) -> io::Result<JobResult> {
        policy.validate()?;
        self.run_inner(id, vocabulary, Some(policy), None, None)
    }

    fn run_inner(
        &self,
        id: &str,
        vocabulary: &Vocabulary,
        requested: Option<RetentionPolicy>,
        session_model: Option<(&EngineSelection, SessionAudio)>,
        progress: Option<&ProgressObserver>,
    ) -> io::Result<JobResult> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut manifest: Manifest =
            serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        if manifest.import_cancelled {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "This import was cancelled. Retry it explicitly.",
            ));
        }
        let now = unix_now()?;
        let managed = retention::status_with_consent(&self.root, id, now)?;
        if let Some((selection, _)) = session_model {
            if !managed
                .as_ref()
                .is_some_and(|(assets, text_off)| assets.completed && *text_off)
                || !matches!(&manifest.source, JobSource::Take(take) if format!("take-{take}") == id)
            {
                return Err(invalid(
                    "Session recovery requires a completed take with an explicit text-off receipt.",
                ));
            }
            manifest.selection.executable.clone_from(&selection.executable);
            manifest.selection.model.clone_from(&selection.model);
            manifest.selection.resources = selection.resources;
        }
        let payload = if managed.is_some() {
            read_valid_result(retention::read_text(&self.root, id, now))
        } else if manifest.retention.is_some() {
            Ok(None)
        } else {
            legacy_result(&dir)
        };
        let damaged = match payload {
            Ok(Some(existing)) => return Ok(existing),
            Ok(None) => None,
            Err(e)
                if e.kind() == io::ErrorKind::InvalidData
                    && managed.is_none()
                    && manifest.retention.is_none() =>
            {
                Some(ImportVersion::from_metadata(
                    &regular_file(&dir.join("result.json"))?.metadata()?,
                )?)
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData && managed.is_some() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Damaged managed transcript. This retry cannot replace it. Recovery can still read any retained source audio.",
                ));
            }
            Err(e) => return Err(e),
        };
        if session_model.is_none() && managed.as_ref().is_some_and(|(assets, _)| assets.completed) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Transcription already completed; its text was not retained or has expired.",
            ));
        }
        if manifest.retention.is_none() && managed.is_some() {
            return Err(invalid(
                "An interrupted managed job requires its retention policy to resume.",
            ));
        }
        if let Some(policy) = requested
            && damaged.is_none()
        {
            let original = match (&manifest.retention, &manifest.source) {
                (Some(snapshot), _) => Some(*snapshot),
                (None, JobSource::Take(take)) => capture_consent::read(&self.root, take)?,
                (None, JobSource::File(_) | JobSource::RecoveredTake(_)) => None,
            };
            let mut snapshot = original.unwrap_or(RetentionPolicy {
                text: None,
                audio: None,
                audio_format: retention::AudioFormat::Wav,
                import_max_seconds: None,
                import_max_mb: None,
            });
            snapshot.restrict(policy);
            if manifest.retention != Some(snapshot) {
                manifest.retention = Some(snapshot);
                publish(&dir, "job.json", &manifest, true)?;
            }
        }
        let mut primary_timing = None;
        let mut import_timing = None;
        let mut used_committed_live_text = false;
        let mut recovery_warning = None;
        let raw = match &manifest.source {
            JobSource::File(_) | JobSource::RecoveredTake(_) => {
                let recognized = match &manifest.source {
                    JobSource::RecoveredTake(take) => {
                        if manifest.relabel_audio.is_none() {
                            return Err(invalid("The fresh relabel job has no verified audio."));
                        }
                        let relabel = manifest.relabel_audio.as_ref();
                        super::relabel::with_relabel_audio(
                            self,
                            take,
                            relabel,
                            &dir,
                            |reference| transcribe_import_file(self, &manifest, reference, progress),
                        )?
                    }
                    JobSource::File(_) => {
                        let original = manifest
                            .import_reference()
                            .ok_or_else(|| invalid("Expected a verified file import."))?;
                        transcribe_import_file(self, &manifest, &original, progress)?
                    }
                    JobSource::Take(_) => unreachable!(),
                };
                if let Some(attempt) = &self.import_attempt {
                    attempt.finish_audio();
                    attempt.store_timing(recognized.timing.clone());
                }
                import_timing = recognized.timing;
                recognized.raw
            }
            JobSource::Take(_) if matches!(session_model, Some((_, SessionAudio::RetainedPrimary))) => {
                let selection = &manifest.selection;
                transcribe_retained_primary(self, id, selection, progress)?
            }
            JobSource::Take(take_id) => {
                let mut recovered = Store::open(&self.root)?.recover(take_id)?;
                let summary = recovered.summary();
                primary_timing = Some(RecordedTiming {
                    frames: summary.frames,
                    sample_rate: summary.format.sample_rate,
                });
                // A completed live take already owns progressive journal text.
                // Use it without any post-Stop or whole-take replay. An
                // interrupted or damaged live journal is not a completed live
                // result: explicit recovery must decode its recoverable audio
                // in bounded windows so uncommitted PCM is not discarded.
                let completed_journal = summary.state == State::Completed && summary.tail == Tail::Clean;
                let streamed_shortcut = manifest.streamed_live && completed_journal;
                let mut committed = String::new();
                recovered.visit(|record| {
                    if let Record::Segment {
                        start_frame: _,
                        end_frame: _,
                        text,
                    } = record
                        && !text.trim().is_empty()
                    {
                        if !committed.is_empty() {
                            committed.push(' ');
                        }
                        committed.push_str(text.trim());
                    }
                    Ok(())
                })?;
                if streamed_shortcut && !committed.trim().is_empty() {
                    used_committed_live_text = true;
                    recovery_warning = manifest.capture_warning.clone();
                    committed
                } else if streamed_shortcut && session_model.is_none() {
                    // The live streaming session already ran over a completed
                    // take and committed no words. Degrade here; never fall
                    // back to a full saved-audio decode from the beginning.
                    let warning = manifest.capture_warning.clone().unwrap_or_else(|| {
                        "Live recognition committed no words. The saved audio was not replayed."
                            .into()
                    });
                    return self.publish_result(
                        id,
                        &dir,
                        &manifest,
                        damaged,
                        JobResult {
                            raw: String::new(),
                            corrected: String::new(),
                            recovery_warning: Some(warning),
                        },
                        import_timing.as_ref(),
                        primary_timing,
                        used_committed_live_text,
                    );
                } else if !manifest.streamed_live && !committed.trim().is_empty() {
                    used_committed_live_text = true;
                    recovery_warning = manifest.capture_warning.clone();
                    committed
                } else {
                    // Explicit recovery (user-requested session/archive recovery,
                    // interrupted/damaged streamed take, or a legacy take with
                    // no completed live result) is the first and only
                    // bounded-window pass over this source.
                    let warning = match (summary.state, summary.tail) {
                        (_, Tail::Short(_) | Tail::Damaged(_)) => {
                            "Transcribed only the recoverable prefix; the original journal is unchanged."
                        }
                        (State::Interrupted, _) => {
                            "Transcribed an interrupted take up to its last saved frame."
                        }
                        _ => "",
                    };
                    if warning.is_empty() {
                        transcribe_take_journal(self, &manifest.selection, take_id, progress)?.0
                    } else {
                        let (raw, _) =
                            transcribe_take_journal(self, &manifest.selection, take_id, progress)?;
                        return self.publish_result(
                            id,
                            &dir,
                            &manifest,
                            damaged,
                            JobResult {
                                raw: raw.clone(),
                                corrected: vocabulary.apply(&raw),
                                recovery_warning: Some(warning.into()),
                            },
                            import_timing.as_ref(),
                            primary_timing,
                            used_committed_live_text,
                        );
                    }
                }
            }
        };
        self.cancellation.check()?;
        let corrected = vocabulary.apply(&raw);
        self.cancellation.check()?;
        let result = JobResult {
            raw,
            corrected,
            recovery_warning,
        };
        if session_model.is_some() {
            return Ok(result);
        }
        self.publish_result(
            id,
            &dir,
            &manifest,
            damaged,
            result,
            import_timing.as_ref(),
            primary_timing,
            used_committed_live_text,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_result(
        &self,
        id: &str,
        dir: &Path,
        manifest: &Manifest,
        damaged: Option<ImportVersion>,
        result: JobResult,
        import_timing: Option<&ImportTiming>,
        primary_timing: Option<RecordedTiming>,
        used_committed_live_text: bool,
    ) -> io::Result<JobResult> {
        if let Some(attempt) = &self.import_attempt {
            attempt.begin_publication()?;
            if attempt.timing().is_none() {
                attempt.store_timing(import_timing.cloned());
            }
        }
        let primary_changed = manifest.primary_timing.is_none() && primary_timing.is_some();
        let mut manifest = Manifest {
            source: manifest.source.clone(),
            selection: manifest.selection.clone(),
            retention: manifest.retention,
            import_version: manifest.import_version.clone(),
            import_duration: manifest.import_duration,
            import_cancelled: manifest.import_cancelled,
            relabel_speaker_model: manifest.relabel_speaker_model.clone(),
            speaker_intent: manifest.speaker_intent.clone(),
            speaker_request_generation: manifest.speaker_request_generation,
            relabel_parent: manifest.relabel_parent.clone(),
            relabel_audio: manifest.relabel_audio.clone(),
            audio_parent: manifest.audio_parent.clone(),
            primary_timing: primary_timing.clone(),
            playback_tracks: manifest.playback_tracks.clone(),
            one_speaker: manifest.one_speaker,
            streamed_live: manifest.streamed_live,
            capture_warning: manifest.capture_warning.clone(),
        };
        if let Some(version) = damaged {
            replace_damaged_result(dir, version, &result)?;
        } else if let Some(policy) = manifest.retention {
            let now = unix_now()?;
            let published = retention::publish_result_with_status(
                &self.root, id, policy, now, &result,
            )?;
            if published
                && let Some(timing) = import_timing
            {
                let _ = retention::publish_import_timing(&self.root, id, now, timing);
            }
            if primary_changed {
                let _ = publish(dir, "job.json", &manifest, true);
            }
            let _ = &mut manifest;
        } else {
            publish(dir, "result.json", &result, false)?;
            if primary_changed {
                let _ = publish(dir, "job.json", &manifest, true);
            }
        }
        if used_committed_live_text
            && let Some(proof) = self.speaker_proof.as_ref()
        {
            proof.published(id);
        }
        Ok(result)
    }

    pub fn recover_for_session(
        &self,
        id: &str,
        vocabulary: &Vocabulary,
        selection: &EngineSelection,
    ) -> io::Result<JobResult> {
        self.recover_session_audio(id, vocabulary, selection, SessionAudio::Journal)
    }

    pub fn recover_session_audio(
        &self,
        id: &str,
        vocabulary: &Vocabulary,
        selection: &EngineSelection,
        source: SessionAudio,
    ) -> io::Result<JobResult> {
        self.run_inner(id, vocabulary, None, Some((selection, source)), None)
    }

    pub fn spawn(
        &self,
        id: &str,
        vocabulary: Vocabulary,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        self.spawn_inner(id, vocabulary, None, None)
    }

    pub fn spawn_with_retention(
        &self,
        id: &str,
        vocabulary: Vocabulary,
        policy: RetentionPolicy,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        policy.validate()?;
        self.spawn_inner(id, vocabulary, Some(policy), None)
    }

    pub fn spawn_with_progress(
        &self,
        id: &str,
        vocabulary: Vocabulary,
        policy: Option<RetentionPolicy>,
        observe: impl Fn(DecodeProgress) + Send + Sync + 'static,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        self.spawn_with_job_progress(id, vocabulary, policy, move |progress| {
            if let JobProgress::Decoder(sample) = progress {
                observe(sample);
            }
        })
    }

    pub fn spawn_with_job_progress(
        &self,
        id: &str,
        vocabulary: Vocabulary,
        policy: Option<RetentionPolicy>,
        observe: impl Fn(JobProgress) + Send + Sync + 'static,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        if let Some(policy) = policy {
            policy.validate()?;
        }
        self.spawn_inner(id, vocabulary, policy, Some(Box::new(observe)))
    }

    fn spawn_inner(
        &self,
        id: &str,
        vocabulary: Vocabulary,
        policy: Option<RetentionPolicy>,
        progress: Option<Box<ProgressObserver>>,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        let store = self.clone();
        let id = id.to_owned();
        thread::Builder::new()
            .name("utterlane-transcription".into())
            .spawn(move || store.run_inner(&id, &vocabulary, policy, None, progress.as_deref()))
    }

    // -----------------------------------------------------------------------
    // Speaker labels
    // -----------------------------------------------------------------------

    pub fn run_import_speaker_labels(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
        attempt: &ImportAttempt,
        generation: u64,
    ) -> io::Result<ImportSpeakerLabels> {
        self.cancellation.check()?;
        if !attempt.labels_current(speaker_model, generation) {
            return Err(invalid(
                "Speaker labels were turned off or superseded before they started.",
            ));
        }
        if plain.raw.trim().is_empty() {
            return Err(invalid("Speaker labels require a non-empty accepted transcript."));
        }
        let dir = self.directory(id)?;
        let manifest: Manifest =
            serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let original = manifest
            .import_reference()
            .ok_or_else(|| invalid("Speaker labels require a verified file import."))?;
        let retained = self.result(id)?;
        if let Some(existing) = &retained
            && existing.raw != plain.raw
        {
            return Err(invalid("The retained transcript changed before speaker labeling."));
        }
        let _lock = retained
            .as_ref()
            .map(|_| lock_worker(&dir, "speaker.lock"))
            .transpose()?;
        let persist = retained.is_some();
        let now = unix_now()?;
        let timing = attempt
            .timing()
            .filter(|timing| timing.binds(&plain.raw))
            .or_else(|| {
                manifest
                    .retention
                    .and_then(|_| retention::read_import_timing(&self.root, id, now).ok().flatten())
                    .filter(|timing| timing.binds(&plain.raw))
            });
        let Some(timing) = timing else {
            return Err(invalid(
                "Speaker labels require verified word timing from this import's speech decode.",
            ));
        };
        let mut segments = timing.label(&original, &plain.raw, speaker_model, &self.cancellation)?;
        if !segments.iter().any(|span| span.speaker.is_some()) {
            return Ok(ImportSpeakerLabels {
                segments: Vec::new(),
                persisted: persist,
            });
        }
        for segment in &mut segments {
            segment.text = segment.text.trim().to_owned();
        }
        let receipt = SpeakerReceipt::from_segments(id, &segments);
        if receipt.restore(id, &plain.raw)? != segments {
            return Err(invalid(
                "The timed speaker evidence does not match the transcript.",
            ));
        }
        if persist {
            let published = attempt
                .publish_import_labels(speaker_model, generation, || {
                    self.publish_speaker_segments(id, plain, &dir, receipt, segments.clone())
                })?
                .ok_or_else(|| {
                    invalid("Speaker labels were turned off or superseded before publication.")
                })?;
            return Ok(ImportSpeakerLabels {
                segments: published,
                persisted: true,
            });
        }
        attempt
            .publish_import_labels(speaker_model, generation, || Ok(()))?
            .ok_or_else(|| invalid("Speaker labels were turned off or superseded before publication."))?;
        Ok(ImportSpeakerLabels {
            segments,
            persisted: false,
        })
    }

    pub fn speaker_labels(
        &self,
        id: &str,
        plain: &JobResult,
    ) -> io::Result<Option<Vec<SpeakerSegment>>> {
        let path = self.directory(id)?.join("speaker-labels.json");
        let now = unix_now()?;
        let receipt: Option<SpeakerReceipt> = if retention::status(&self.root, id, now)?.is_some() {
            retention::read_speaker_labels(&self.root, id, now)?
        } else {
            match regular_file(&path) {
                Ok(file) => Some(serde_json::from_reader(io::BufReader::new(file))?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            }
        };
        if let Some(receipt) = receipt {
            self.check_plain(id, plain)?;
            return receipt.restore(id, &plain.raw).map(Some);
        }
        if id.starts_with("take-") {
            let manifest_path = self.directory(id)?.join("job.json");
            if let Ok(file) = regular_file(&manifest_path) {
                let manifest: Manifest = serde_json::from_reader(file)?;
                if manifest.one_speaker && matches!(manifest.source, JobSource::Take(_)) {
                    self.check_plain(id, plain)?;
                    return single_speaker_segment(
                        manifest.primary_timing.and_then(|timing| timing.duration()),
                        plain,
                    )
                    .map(|segment| Some(vec![segment]));
                }
            }
        }
        Ok(None)
    }

    fn check_plain(&self, id: &str, plain: &JobResult) -> io::Result<()> {
        if plain.raw.trim().is_empty()
            || !self
                .result(id)?
                .is_some_and(|published| published.raw == plain.raw)
        {
            return Err(invalid(
                "Speaker labels require this job's retained plain transcript.",
            ));
        }
        Ok(())
    }

    pub fn run_single_speaker_labels(
        &self,
        id: &str,
        plain: &JobResult,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_worker(&dir, "speaker.lock")?;
        if let Some(existing) = self.speaker_labels(id, plain)? {
            return Ok(existing);
        }
        self.check_plain(id, plain)?;
        let job = self.get(id)?;
        let duration = job
            .recorded_duration
            .filter(|_| matches!(job.source, JobSource::Take(_)));
        let segments = vec![single_speaker_segment(duration, plain)?];
        let receipt = SpeakerReceipt::from_segments(id, &segments);
        self.publish_speaker_segments(id, plain, &dir, receipt, segments)
    }

    pub fn run_speaker_labels_segmented(
        &self,
        id: &str,
        plain: &JobResult,
        live: Vec<LiveSpeakerResult>,
        live_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_worker(&dir, "speaker.lock")?;
        if let Some(existing) = self.speaker_labels(id, plain)? {
            return Ok(existing);
        }
        self.check_plain(id, plain)?;
        let transcript = live
            .iter()
            .map(LiveSpeakerResult::transcript_words)
            .find(|words| !words.is_empty())
            .unwrap_or_default()
            .into_iter()
            .map(|word| SegmentedSpeakerWord {
                start_ms: word.start_ms,
                text: word.text,
            })
            .collect::<Vec<_>>();
        let mut sessions = Vec::new();
        let mut cumulative = 0u64;
        for live in live {
            let origin_ms = live.origin_ms;
            let end_ms = live.end_ms();
            let reached = std::sync::atomic::AtomicU64::new(cumulative);
            let observe = |completed: u64, _total: u64| {
                let total = cumulative.saturating_add(completed);
                reached.fetch_max(total, std::sync::atomic::Ordering::AcqRel);
                if let Some(observe) = live_progress.as_deref() {
                    observe(total, 0);
                }
            };
            let outcome = live.wait_observed(&self.cancellation, Some(&observe));
            cumulative = reached.load(std::sync::atomic::Ordering::Acquire);
            match outcome {
                Ok(segments) if segments.iter().any(|segment| segment.speaker.is_some()) => {
                    sessions.push(SegmentedSpeakerSession {
                        origin_ms,
                        end_ms,
                        spans: segments,
                    });
                }
                Ok(_) => {}
                Err(error) if self.cancellation.check().is_err() => return Err(error),
                Err(_) => {}
            }
        }
        if sessions.is_empty() {
            return Ok(Vec::new());
        }
        let duration_ms = self
            .get(id)
            .ok()
            .and_then(|job| job.recorded_duration)
            .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64);
        let segments =
            merge_segmented_speaker_spans(&plain.raw, sessions, duration_ms, &transcript)?;
        if !segments.iter().any(|segment| segment.speaker.is_some()) {
            return Ok(Vec::new());
        }
        let receipt = SpeakerReceipt::from_segments(id, &segments);
        if receipt.restore(id, &plain.raw)? != segments {
            return Err(invalid(
                "The segmented speaker evidence does not match the retained transcript.",
            ));
        }
        self.publish_speaker_segments(id, plain, &dir, receipt, segments)
    }

    pub fn spawn_speaker_labels(
        &self,
        id: &str,
        speaker_model: PathBuf,
        plain: JobResult,
    ) -> io::Result<JoinHandle<io::Result<Vec<SpeakerSegment>>>> {
        let store = self.clone();
        let id = id.to_owned();
        thread::Builder::new()
            .name("utterlane-speaker-labels".into())
            .spawn(move || store.run_speaker_labels(&id, &speaker_model, &plain))
    }

    pub fn run_speaker_labels(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.run_speaker_labels_with_live_progress(id, speaker_model, plain, None, None, None)
    }

    pub fn run_speaker_labels_with_live(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
        live: Option<LiveSpeakerResult>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.run_speaker_labels_with_live_progress(id, speaker_model, plain, live, None, None)
    }

    pub fn run_speaker_labels_with_live_progress(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
        live: Option<LiveSpeakerResult>,
        progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
        live_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_worker(&dir, "speaker.lock")?;
        if let Some(existing) = self.speaker_labels(id, plain)? {
            return Ok(existing);
        }
        self.check_plain(id, plain)?;
        if let Some(live) = live {
            if live.owns_transcript(id) {
                let mut segments = live.wait_observed(&self.cancellation, live_progress.as_deref())?;
                if !segments.iter().any(|span| span.speaker.is_some()) {
                    return Ok(Vec::new());
                }
                for segment in &mut segments {
                    segment.text = segment.text.trim().to_owned();
                }
                let receipt = SpeakerReceipt::from_segments(id, &segments);
                if receipt.restore(id, &plain.raw).is_ok_and(|restored| restored == segments) {
                    return self.publish_speaker_segments(id, plain, &dir, receipt, segments);
                }
                return Err(invalid(
                    "The timed speaker evidence does not match the retained transcript.",
                ));
            }
            live.cancel();
        }
        let manifest: Manifest =
            serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        if manifest.source.is_import()
            && let Some(timing) = retention::read_import_timing(&self.root, id, unix_now()?)?
            && timing.binds(&plain.raw)
        {
            let mut segments = self.with_import_label_audio(&manifest, &dir, |original| {
                timing.label(original, &plain.raw, speaker_model, &self.cancellation)
            })?;
            if let Some(observe) = progress {
                observe(1, 1);
            }
            if !segments.iter().any(|span| span.speaker.is_some()) {
                return Ok(Vec::new());
            }
            for segment in &mut segments {
                segment.text = segment.text.trim().to_owned();
            }
            let receipt = SpeakerReceipt::from_segments(id, &segments);
            if receipt.restore(id, &plain.raw)? != segments {
                return Err(invalid(
                    "The timed speaker evidence does not match the retained transcript.",
                ));
            }
            return self.publish_speaker_segments(id, plain, &dir, receipt, segments);
        }
        Err(invalid(
            "Speaker labels require verified word timing from this result's speech decode.",
        ))
    }

    /// Resolve the verified audio source belonging to an import or recovered-take job. File imports use their own verified reference; recovered-take versions reuse the journal stamps or retained archive pinned in their manifest, with verification before and after the caller's read.
    fn with_import_label_audio<T>(
        &self,
        manifest: &Manifest,
        scratch: &Path,
        read: impl FnOnce(&ImportReference) -> io::Result<T>,
    ) -> io::Result<T> {
        match &manifest.source {
            JobSource::File(_) => {
                let original = manifest
                    .import_reference()
                    .ok_or_else(|| invalid("Expected a verified file import."))?;
                read(&original)
            }
            JobSource::RecoveredTake(take) => super::relabel::with_relabel_audio(
                self,
                take,
                manifest.relabel_audio.as_ref(),
                scratch,
                read,
            ),
            JobSource::Take(_) => Err(invalid(
                "Speaker labels require a verified file import or retained take audio.",
            )),
        }
    }

    fn publish_speaker_segments(
        &self,
        id: &str,
        plain: &JobResult,
        dir: &Path,
        receipt: SpeakerReceipt,
        segments: Vec<SpeakerSegment>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        self.check_plain(id, plain)?;
        let now = unix_now()?;
        if retention::status(&self.root, id, now)?.is_some() {
            match retention::publish_speaker_labels(&self.root, id, now, &receipt)? {
                retention::ArchiveOutcome::Stored => {}
                retention::ArchiveOutcome::AlreadyStored => {
                    return self
                        .speaker_labels(id, plain)?
                        .ok_or_else(|| invalid("The retained speaker labels are unavailable."));
                }
                _ => {
                    return Err(invalid(
                        "Speaker labels were not retained because the plain transcript is no longer available.",
                    ));
                }
            }
        } else {
            publish(dir, "speaker-labels.json", &receipt, false)?;
        }
        Ok(segments)
    }

    pub(super) fn directory(&self, id: &str) -> io::Result<PathBuf> {
        if !crate::transcription::valid_job_id(id) {
            return Err(invalid("Invalid transcription job ID."));
        }
        let dir = self.jobs.join(id);
        match fs::symlink_metadata(&dir) {
            Ok(meta)
                if crate::transcription::is_link(&meta) || !meta.is_dir() =>
            {
                Err(invalid("Expected a regular private job directory."))
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(dir),
        }
    }

    fn clear_abandoned_export(&self, id: &str) -> io::Result<()> {
        let dir = self.directory(id)?;
        let work = dir.join("speaker-work");
        if work.try_exists()? {
            match lock_worker(&dir, "speaker.lock") {
                Ok(_lock) => clear_speaker_scratch(&work)?,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        if !dir.join("working.wav").try_exists()? {
            return Ok(());
        }
        match lock_job(&dir) {
            Ok(_lock) => remove_export(&dir),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e),
        }
    }
}

impl JobStore {
    pub fn save_speaker_intent(&self, id: &str, intent: &super::relabel::SpeakerIntent) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        if manifest.speaker_intent.is_none() && manifest.relabel_speaker_model.is_none() {
            manifest.speaker_request_generation = manifest
                .speaker_request_generation
                .checked_add(1)
                .ok_or_else(|| invalid("Speaker request counter is exhausted."))?;
        }
        manifest.speaker_intent = Some(intent.clone());
        publish(&dir, "job.json", &manifest, true)
    }

    pub fn speaker_intent(&self, id: &str) -> io::Result<Option<super::relabel::SpeakerIntent>> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        Ok(manifest
            .speaker_intent
            .or_else(|| manifest.relabel_speaker_model.map(super::relabel::SpeakerIntent::Automatic)))
    }

    pub fn finish_speaker_intent(&self, id: &str) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let requested = manifest.speaker_intent.take().is_some();
        let fresh = manifest.relabel_speaker_model.take().is_some();
        if requested || fresh {
            publish(&dir, "job.json", &manifest, true)?;
        }
        Ok(())
    }

    pub fn import_relabel_parent(&self, id: &str) -> io::Result<Option<String>> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        Ok(match manifest.source {
            // A fresh file import relabel owns its own verified word clock; the
            // parent id links the attempt for release/retry bookkeeping.
            JobSource::File(_) => manifest.relabel_parent,
            JobSource::RecoveredTake(take) => manifest
                .relabel_parent
                .filter(|parent| parent == &format!("take-{take}")),
            JobSource::Take(_) => None,
        })
    }

    pub fn import_relabel_model(&self, id: &str) -> io::Result<Option<PathBuf>> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        Ok(manifest.relabel_speaker_model)
    }

    pub fn enqueue_import_relabel(
        &self,
        id: &str,
        selection: Option<&EngineSelection>,
        policy: RetentionPolicy,
        speaker_model: &Path,
    ) -> io::Result<Option<Job>> {
        self.enqueue_speaker_relabel(id, selection, policy, speaker_model, None)
    }

    /// Queue an explicit fresh transcription of one recording's retained audio or
    /// original import as a linked transcript version. The parent keeps its
    /// existing transcript and audio; the child owns only its new transcript.
    pub fn enqueue_retranscription(
        &self,
        parent_id: &str,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        validate_selection(selection)?;
        policy.validate()?;
        if policy.text.is_none() {
            return Err(invalid("Re-transcription requires transcript retention."));
        }
        let parent_dir = self.directory(parent_id)?;
        let _parent_lock = lock_job(&parent_dir)?;
        let parent: Manifest =
            serde_json::from_reader(regular_file(&parent_dir.join("job.json"))?)?;
        if parent.audio_parent.is_some() || parent.relabel_speaker_model.is_some() {
            return Err(invalid(
                "Re-transcribe the original recording rather than a transcript version.",
            ));
        }
        let status = retention::status(&self.root, parent_id, unix_now()?)?
            .ok_or_else(|| invalid("The recording has no managed History entry."))?;
        if !status.completed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Finish transcription before re-transcribing this recording.",
            ));
        }
        let (source, import_version, import_duration, relabel_audio) = match &parent.source {
            JobSource::Take(take) if parent_id == format!("take-{take}") => {
                if status.audio_tracks.is_empty() {
                    return Err(invalid("The recording's retained audio is unavailable."));
                }
                let reference = retained_relabel_reference(self, take)?;
                let version = reference
                    .version
                    .clone()
                    .ok_or_else(|| invalid("Retained audio has no verified identity."))?;
                (
                    JobSource::RecoveredTake(take.clone()),
                    None,
                    None,
                    Some(super::relabel::RelabelAudio::Archive(version)),
                )
            }
            JobSource::File(_) => {
                let original = parent
                    .import_reference()
                    .ok_or_else(|| invalid("The import's original file reference is unavailable."))?;
                if original.version.is_some() {
                    original.open_verified()?;
                }
                let current = ImportReference::inspect(
                    crate::transcription::checked_path_for_import(&original.path)?,
                )?;
                (
                    JobSource::File(current.path),
                    current.version,
                    current.duration,
                    None,
                )
            }
            _ => {
                return Err(invalid(
                    "This recording has no retained audio or original file for re-transcription.",
                ));
            }
        };
        let tmp = tempfile::Builder::new()
            .prefix("file-transcribe-")
            .tempdir_in(&self.jobs)?;
        publish(
            tmp.path(),
            "job.json",
            &Manifest {
                source,
                selection: selection.clone(),
                retention: Some(policy.for_import()),
                import_version,
                import_duration,
                import_cancelled: false,
                relabel_speaker_model: None,
                speaker_intent: None,
                speaker_request_generation: 0,
                relabel_parent: None,
                relabel_audio,
                audio_parent: Some(parent_id.to_owned()),
                primary_timing: None,
                playback_tracks: Vec::new(),
                one_speaker: false,
                streamed_live: false,
                capture_warning: None,
            },
            false,
        )?;
        let dir = tmp.keep();
        sync_dir(&self.jobs)?;
        self.get(dir.file_name().unwrap().to_str().unwrap())
    }

    /// Once the old result cannot be attributed from its own clock, enqueue a
    /// separate import. Recognition and attribution then share that new clock.
    pub fn enqueue_speaker_relabel(
        &self,
        id: &str,
        selection: Option<&EngineSelection>,
        policy: RetentionPolicy,
        speaker_model: &Path,
        live: Option<&LiveSpeakerResult>,
    ) -> io::Result<Option<Job>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let parent: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        if parent.relabel_parent.is_some() || parent.relabel_speaker_model.is_some() {
            return Ok(None);
        }
        let plain = self
            .result(id)?
            .ok_or_else(|| invalid("Plain transcript is no longer retained."))?;
        if self.speaker_labels(id, &plain)?.is_some() {
            return Ok(None);
        }
        let (source, import_version, import_duration, relabel_audio) = match &parent.source {
            JobSource::File(_) => {
                let mut original = parent
                    .import_reference()
                    .expect("file source");
                if original.version.is_some() {
                    original.open_verified()?;
                    match retention::read_import_timing(&self.root, id, unix_now()?) {
                        Ok(Some(timing)) => {
                            if timing.binds(&plain.raw) {
                                return Ok(None);
                            }
                        }
                        Ok(None) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                            ) => {}
                        Err(error) => return Err(error),
                    }
                } else {
                    original = ImportReference::inspect(
                        crate::transcription::checked_path_for_import(original.path())?,
                    )?;
                }
                (
                    JobSource::File(original.path.clone()),
                    original.version,
                    original.duration,
                    None,
                )
            }
            JobSource::Take(take) if id.strip_prefix("take-") == Some(take) => {
                if let Some(live) = live {
                    let (fresh, _) = live.fresh_take_source(id)?;
                    if !fresh {
                        return Ok(None);
                    }
                }
                let audio = match SpeakerSource::read(&self.root, take) {
                    Ok(source) => {
                        source.check(&self.root, take)?;
                        super::relabel::RelabelAudio::Journal(source)
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        let archive = retained_relabel_reference(self, take)?;
                        super::relabel::RelabelAudio::Archive(
                            archive.version.clone().expect("verified retained audio"),
                        )
                    }
                    Err(error) => return Err(error),
                };
                (
                    JobSource::RecoveredTake(take.clone()),
                    None,
                    None,
                    Some(audio),
                )
            }
            JobSource::RecoveredTake(_) => {
                // Re-transcription versions and fresh take relabel jobs already own a verified speech clock. Label in place from that timing and the exact retained audio recorded on this job instead of creating another version.
                match retention::read_import_timing(&self.root, id, unix_now()?) {
                    Ok(Some(timing)) if timing.binds(&plain.raw) => {}
                    Ok(_) => {
                        return Err(invalid(
                            "Speaker labels require this job's verified word timing.",
                        ));
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                        ) =>
                    {
                        return Err(invalid(
                            "Speaker labels require this job's verified word timing.",
                        ));
                    }
                    Err(error) => return Err(error),
                }
                self.with_import_label_audio(&parent, &dir, |_| Ok(()))?;
                return Ok(None);
            }
            _ => return Ok(None),
        };
        if policy.text.is_none() {
            return Err(invalid(
                "A freshly labeled import requires text retention.",
            ));
        }
        let selection = selection
            .or_else(|| {
                matches!(source, JobSource::RecoveredTake(_)).then_some(&parent.selection)
            })
            .ok_or_else(|| {
                invalid("Select a speech model and engine to transcribe this audio again.")
            })?;
        validate_selection(selection)?;
        policy.validate()?;
        let fresh_id = format!(
            "file-relabel-{:x}",
            Sha256::digest(format!("{id}:{}", parent.speaker_request_generation))
        );
        let fresh = self.directory(&fresh_id)?;
        if let Ok(existing) = regular_file(&fresh.join("job.json")) {
            let existing: Manifest = serde_json::from_reader(existing)?;
            if existing.relabel_parent.as_deref() != Some(id) {
                return Err(invalid(
                    "The fresh relabel slot belongs to a different source.",
                ));
            }
            return self.get(&fresh_id).map(Some);
        }
        self.cancellation.check()?;
        private_directory(&fresh)?;
        publish(
            &fresh,
            "job.json",
            &Manifest {
                source,
                selection: selection.clone(),
                retention: Some(policy.for_import()),
                import_version,
                import_duration,
                import_cancelled: false,
                relabel_speaker_model: Some(speaker_model.to_path_buf()),
                speaker_intent: None,
                speaker_request_generation: 0,
                relabel_parent: Some(id.to_owned()),
                relabel_audio,
                audio_parent: None,
                primary_timing: None,
                playback_tracks: Vec::new(),
                one_speaker: false,
                streamed_live: false,
                capture_warning: None,
            },
            false,
        )?;
        sync_dir(&self.jobs)?;
        self.get(&fresh_id).map(Some)
    }
}

fn retained_relabel_reference(store: &JobStore, take: &str) -> io::Result<ImportReference> {
    let id = format!("take-{take}");
    let (format, file, _) =
        retention::verified_asset(&store.root, &id, 0, unix_now()?)?
            .ok_or_else(|| invalid("The take's primary audio is no longer available."))?;
    let dir = retention::managed_dir(&store.root, &id)?;
    let name = match format {
        retention::AudioFormat::Wav => "track-0.wav",
        retention::AudioFormat::M4aAacLc => "track-0.m4a",
    };
    let source = ImportReference::inspect(crate::transcription::checked_path_for_import(
        &dir.join(name),
    )?)?;
    source.verify(&file)?;
    Ok(source)
}

impl ImportTiming {
    pub(crate) fn binds(&self, plain: &str) -> bool {
        let rate = self.clock.rate();
        if self.words.len() > MAX_STREAM_WORDS
            || plain.len() > MAX_STREAM_WORD_BYTES
            || !(8_000..=384_000).contains(&rate)
            || (self.words.len() > 1
                && self.words.first().map(|word| word.0)
                    == self.words.last().map(|word| word.0))
        {
            return false;
        }
        let rendered: String = self
            .words
            .iter()
            .map(|(_, _, text)| text.as_str())
            .collect();
        rendered.trim() == plain.trim()
    }

    pub(crate) fn checked_words(&mut self, plain: &str) -> io::Result<Vec<TimedWord>> {
        if !self.binds(plain) {
            return Err(invalid("Import word timing does not match the retained text."));
        }
        Ok(self
            .words
            .iter()
            .map(|(start_frame, end_frame, text)| TimedWord {
                start_frame: *start_frame,
                end_frame: *end_frame,
                text: text.clone(),
            })
            .collect())
    }

    pub(crate) fn label(
        mut self,
        original: &ImportReference,
        plain: &str,
        model: &Path,
        cancel: &Cancellation,
    ) -> io::Result<Vec<SpeakerSegment>> {
        let rate = self.clock.rate();
        let words = self.checked_words(plain)?;
        original.with_file(|file| {
            let is_wav_path = is_wav(original.path());
            crate::live_speakers::label_import_pcm(
                model,
                cancel,
                InputFormat {
                    sample_rate: rate,
                    channels: 1,
                },
                self.frames,
                &words,
                None,
                |consume| {
                    let mut digest = Sha256::new();
                    let mut frames = 0u64;
                    feed_audio_file(file, is_wav_path, cancel, &mut |pcm| {
                        frames = frames.saturating_add(pcm.len() as u64);
                        if frames > self.frames {
                            return Err(changed_source());
                        }
                        local_asr::media::hash_pcm16(&mut digest, pcm);
                        consume(pcm)
                    })?;
                    if frames != self.frames
                        || <[u8; 32]>::from(digest.finalize()) != self.pcm_sha256
                    {
                        return Err(changed_source());
                    }
                    Ok(())
                },
            )
        })
    }
}

/// Create a minimal pending import fixture for controller tests.
#[cfg(feature = "controller-test-fixtures")]
pub fn write_pending_import_fixture(
    root: &Path,
    id: &str,
    started: u64,
) -> io::Result<std::path::PathBuf> {
    let store = JobStore::open(root)?;
    let dir = store.jobs.join(id);
    private_directory(&dir)?;
    let path = dir.join(IMPORT_RECOVERY_LOG);
    let mut file = OpenOptions::new().create_new(true).write(true).open(&path)?;
    let previous = import_recovery_write_record(
        &mut file,
        &ImportRecoveryHeader {
            binding: [0; 32],
            started,
        },
        IMPORT_RECOVERY_INITIAL,
    )?;
    import_recovery_write_record(
        &mut file,
        &ImportRecoveryWindow {
            frames: 16_000,
            pcm_sha256: [0; 32],
            words: "pending synthetic text",
            timing: None,
        },
        previous,
    )?;
    file.sync_all()?;
    Ok(path)
}

const IMPORT_RECOVERY_LOG: &str = "import-prefix-v1";
const IMPORT_RECOVERY_REPAIR: &str = "import-prefix-v1.part";
const IMPORT_RECOVERY_RECORD_LIMIT: usize = 64 * 1024;
const IMPORT_RECOVERY_INITIAL: [u8; 32] = [0; 32];

#[derive(Deserialize, Serialize)]
struct ImportRecoveryHeader {
    binding: [u8; 32],
    started: u64,
}

impl ImportRecoveryHeader {
    fn eligible(&self, retention: crate::retention::RetentionWindow, now: u64) -> bool {
        self.started <= now
            && retention
                .seconds()
                .is_none_or(|seconds| now - self.started < seconds)
    }
}

#[derive(Serialize)]
#[cfg(feature = "controller-test-fixtures")]
struct ImportRecoveryWindow {
    frames: u64,
    pcm_sha256: [u8; 32],
    words: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing: Option<()>,
}

fn import_recovery_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !crate::transcription::is_link(&meta) && meta.is_file() => Ok(true),
        Ok(_) => Err(invalid("Unexpected import recovery file type.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn import_recovery_remove(path: &Path) -> io::Result<bool> {
    if import_recovery_present(path)? {
        fs::remove_file(path)?;
        return Ok(true);
    }
    Ok(false)
}

fn import_recovery_clear(dir: &Path) -> io::Result<()> {
    let staging = import_recovery_remove(&dir.join(IMPORT_RECOVERY_REPAIR))?;
    let log = import_recovery_remove(&dir.join(IMPORT_RECOVERY_LOG))?;
    if staging || log {
        sync_dir(dir)?;
    }
    Ok(())
}

fn import_recovery_checksum(previous: [u8; 32], size: [u8; 4], bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(previous);
    hash.update(size);
    hash.update(bytes);
    hash.finalize().into()
}

#[cfg(feature = "controller-test-fixtures")]
fn import_recovery_write_record(
    file: &mut File,
    record: &impl Serialize,
    previous: [u8; 32],
) -> io::Result<[u8; 32]> {
    use std::io::Write;
    let bytes = serde_json::to_vec(record)?;
    if bytes.len() > IMPORT_RECOVERY_RECORD_LIMIT {
        return Err(invalid("Import recovery record exceeds the window limit."));
    }
    let size = (bytes.len() as u32).to_le_bytes();
    let hash = import_recovery_checksum(previous, size, &bytes);
    file.write_all(&size)?;
    file.write_all(&bytes)?;
    file.write_all(&hash)?;
    Ok(hash)
}

fn import_recovery_read_record<T: serde::de::DeserializeOwned>(
    input: &mut impl Read,
    previous: &mut [u8; 32],
) -> io::Result<Option<T>> {
    let result: io::Result<Option<T>> = (|| {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let len = u32::from_le_bytes(size) as usize;
        if len > IMPORT_RECOVERY_RECORD_LIMIT {
            return Ok(None);
        }
        let mut bytes = vec![0; len];
        input.read_exact(&mut bytes)?;
        let mut hash = [0; 32];
        input.read_exact(&mut hash)?;
        if import_recovery_checksum(*previous, size, &bytes) != hash {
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

fn import_recovery_sweep(
    dir: &Path,
    policy: impl FnOnce() -> io::Result<Option<crate::retention::RetentionWindow>>,
    now: u64,
) -> io::Result<Option<u64>> {
    if !import_recovery_present(&dir.join(IMPORT_RECOVERY_LOG))?
        && !import_recovery_present(&dir.join(IMPORT_RECOVERY_REPAIR))?
    {
        return Ok(None);
    }
    let _lock = match lock_job(dir) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            return Ok(Some(now.saturating_add(5)));
        }
        Err(error) => return Err(error),
    };
    let Some(retention) = policy()? else {
        import_recovery_clear(dir)?;
        return Ok(None);
    };
    import_recovery_remove(&dir.join(IMPORT_RECOVERY_REPAIR))?;
    let file = match regular_file(&dir.join(IMPORT_RECOVERY_LOG)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut checksum = IMPORT_RECOVERY_INITIAL;
    if let Some(header) =
        import_recovery_read_record::<ImportRecoveryHeader>(&mut io::BufReader::new(file), &mut checksum)?
            .filter(|header| header.eligible(retention, now))
    {
        return Ok(retention.seconds().map(|seconds| header.started.saturating_add(seconds)));
    }
    import_recovery_clear(dir)?;
    Ok(None)
}

pub fn run_command(
    root: &Path,
    settings: &Settings,
    command: &str,
    args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(command, "transcribe" | "import") && !settings.keep_history {
        let audio_only_recovery = match (command, args) {
            ("transcribe", [id]) => {
                capture_consent::read(root, id)?
                    .is_some_and(|policy| policy.text.is_none() && policy.audio.is_some())
                    && recording::inspect(root, id)?.can_export()
            }
            _ => false,
        };
        if !audio_only_recovery {
            settings.require_history()?;
        }
    }
    let jobs = JobStore::open(root)?;
    let selection = || -> io::Result<EngineSelection> {
        Ok(EngineSelection {
            executable: settings.speech_engine().ok_or_else(|| {
                invalid("Bundled CrispASR is unavailable. Select a trusted external executable in Engine settings.")
            })?,
            model: settings
                .model
                .clone()
                .ok_or_else(|| invalid("Select a local GGUF model in settings."))?,
            language: settings.recognition_language.clone(),
            resources: settings.decode_resources(),
        })
    };
    let mut pending = Vec::new();
    let mut retry_policy = None;
    let mut failed = false;
    match (command, args) {
        ("jobs", []) => {
            let listing = jobs.scan()?;
            for j in listing.jobs {
                println!("{}\t{:?}\t{:?}", j.id, j.status, j.source);
            }
            for (id, why) in listing.unavailable {
                eprintln!("Job {id}: {why}");
            }
            return Ok(());
        }
        ("result", [id]) => {
            let job = jobs.get(id)?;
            let result = jobs.result(&job.id)?.ok_or_else(|| match job.status {
                JobStatus::Pending => invalid("Job is pending; there is no committed result yet."),
                JobStatus::Completed => {
                    invalid("Job completed; its text was not retained or has expired.")
                }
                JobStatus::DamagedResult => {
                    invalid("Damaged transcription result. Retry from its retained source.")
                }
            })?;
            if let Some(warning) = result.recovery_warning {
                eprintln!("{warning}");
            }
            println!("{}", result.corrected);
            return Ok(());
        }
        ("transcribe", [id]) | ("transcribe", [id, _]) => {
            let keep_legacy_text = match &args[1..] {
                [] => false,
                [flag] if flag == "--keep-text-one-hour" => true,
                _ => {
                    return Err(
                        invalid("Expected transcribe TAKE_ID [--keep-text-one-hour].").into(),
                    );
                }
            };
            match jobs.get(&format!("take-{id}")) {
                Ok(job) => {
                    if job.source != JobSource::Take(id.clone()) {
                        return Err(invalid("Recovery job does not belong to this take.").into());
                    }
                    if !settings.keep_history
                        && !job.retention.is_some_and(|policy| policy.text.is_none())
                    {
                        settings.require_history()?;
                    }
                    retry_policy = Some(settings.retention_policy());
                    pending.push(current_selection_for_retry(&jobs, job, settings)?);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if !keep_legacy_text
                        && crate::notes::has_plan(root, id)?
                        && capture_consent::read(root, id)?.is_none()
                        && jobs.result(&format!("take-{id}"))?.is_none()
                    {
                        return Err(invalid("This legacy take has a prepared Notes destination and no recorded History choice. Run transcribe TAKE_ID --keep-text-one-hour to retain the final text for notes deliver. The journal is unchanged.").into());
                    }
                    pending.push(jobs.enqueue_recovered_take(
                        id,
                        &selection()?,
                        keep_legacy_text.then_some(retention::RetentionWindow::OneHour),
                    )?)
                }
                Err(e) => return Err(e.into()),
            }
        }
        ("import", [path]) => {
            retry_policy = Some(settings.retention_policy().for_import());
            let discovered = discover_imports(Path::new(path))?;
            for (path, why) in discovered.skipped {
                eprintln!("Skipped {}: {why}", path.display());
            }
            if discovered.files.is_empty() {
                return Err(invalid("No supported audio files found.").into());
            }
            let mut existing = jobs.pending_imports()?;
            for file in discovered.files {
                let queued = match existing.remove(&file) {
                    Some(job) if job.import_cancelled => {
                        Err(invalid("This import was cancelled. Use Retry on the job in the workspace."))
                    }
                    Some(job) => current_selection_for_retry(&jobs, job, settings),
                    None => selection().and_then(|config| {
                        jobs.enqueue_discovered_with_retention(
                            &file,
                            &config,
                            settings.retention_policy(),
                        )
                    }),
                };
                match queued {
                    Ok(job) => pending.push(job),
                    Err(e) => {
                        failed = true;
                        eprintln!("Could not enqueue {}: {e}", file.path().display());
                    }
                }
            }
        }
        _ => {
            return Err(invalid(
                "Expected transcribe TAKE_ID, import PATH, jobs, or result JOB_ID.",
            )
            .into());
        }
    }
    let vocabulary = Vocabulary::new(&settings.vocabulary)?;
    for job in pending {
        let outcome = match retry_policy {
            Some(policy) => jobs.run_with_retention(&job.id, &vocabulary, policy),
            None => jobs.run(&job.id, &vocabulary),
        };
        match outcome {
            Ok(result) => {
                if let Some(warning) = result.recovery_warning {
                    eprintln!("{warning}");
                }
                println!("{}\t{}", job.id, result.corrected);
            }
            Err(e) => {
                failed = true;
                eprintln!("{} remains pending: {e}", job.id);
            }
        }
    }
    if failed {
        Err(io::Error::other("One or more speech jobs failed; their input was retained.").into())
    } else {
        Ok(())
    }
}

fn current_selection_for_retry(
    jobs: &JobStore,
    job: Job,
    settings: &Settings,
) -> io::Result<Job> {
    if job.status != JobStatus::Completed
        && let (Some(executable), Some(model)) = (settings.speech_engine(), &settings.model)
        && (executable != job.selection.executable || model != &job.selection.model)
    {
        return jobs.reselect(
            &job.id,
            &EngineSelection {
                executable,
                model: model.clone(),
                language: job.selection.language.clone(),
                resources: Default::default(),
            },
        );
    }
    Ok(job)
}

#[allow(dead_code)]
fn _keep_rate_estimate(_: RateEstimate) {}

#[cfg(test)]
mod relabel_source_tests {
    use super::*;
    use crate::transcription::ImportTiming;
    use std::io::Write;

    fn sample_wav() -> Vec<u8> {
        let data = [10u8, 0, 20, 0];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    }

    #[test]
    fn take_retranscription_child_labels_from_verified_retained_audio_and_timing() {
        let app = tempfile::tempdir().unwrap();
        let root = app.path();
        let store = JobStore::open(root).unwrap();
        let now = unix_now().unwrap();
        let root_id = "take-dictation-child-label";
        let child_id = "file-transcribe-child-label";
        fs::create_dir_all(root.join("transcription-jobs").join(root_id)).unwrap();
        let parent_dir = retention::managed_dir(root, root_id).unwrap();
        let parent_policy = RetentionPolicy {
            text: Some(retention::RetentionWindow::OneHour),
            audio: Some(retention::RetentionWindow::OneHour),
            audio_format: retention::AudioFormat::Wav,
            import_max_seconds: None,
            import_max_mb: None,
        };
        retention::publish_result(
            root,
            root_id,
            parent_policy,
            now,
            &JobResult {
                raw: "parent words".into(),
                corrected: "Parent words.".into(),
                recovery_warning: None,
            },
        )
        .unwrap();
        let wav = sample_wav();
        retention::archive_live_track(root, root_id, 0, now, |out| out.write_all(&wav)).unwrap();
        let track_path = parent_dir.join("track-0.wav");
        let version = ImportReference::inspect(
            crate::transcription::checked_path_for_import(&track_path).unwrap(),
        )
        .unwrap()
        .version()
        .cloned()
        .unwrap();
        let child_policy = RetentionPolicy {
            text: Some(retention::RetentionWindow::OneHour),
            audio: None,
            audio_format: retention::AudioFormat::Wav,
            import_max_seconds: None,
            import_max_mb: None,
        };
        let manifest = Manifest {
            source: JobSource::RecoveredTake("dictation-child-label".into()),
            selection: EngineSelection {
                executable: root.join("engine.exe"),
                model: root.join("model.gguf"),
                language: None,
                resources: Default::default(),
            },
            retention: Some(child_policy.for_import()),
            import_version: None,
            import_duration: None,
            import_cancelled: false,
            relabel_speaker_model: None,
            speaker_intent: None,
            speaker_request_generation: 0,
            relabel_parent: None,
            relabel_audio: Some(super::super::relabel::RelabelAudio::Archive(version.clone())),
            audio_parent: Some(root_id.to_owned()),
            primary_timing: None,
            playback_tracks: Vec::new(),
            one_speaker: false,
            streamed_live: false,
            capture_warning: None,
        };
        let child_dir = root.join("transcription-jobs").join(child_id);
        fs::create_dir_all(&child_dir).unwrap();
        publish(&child_dir, "job.json", &manifest, false).unwrap();
        let plain = JobResult {
            raw: "hello".into(),
            corrected: "Hello.".into(),
            recovery_warning: None,
        };
        retention::publish_result(root, child_id, child_policy, now, &plain).unwrap();
        let timing = ImportTiming {
            clock: crate::transcription::ImportClock::Wav { rate: 16_000 },
            frames: 2,
            pcm_sha256: [0; 32],
            words: vec![(0, Some(2), "hello".into())],
        };
        retention::publish_import_timing(root, child_id, now, &timing).unwrap();

        let refreshed = store
            .enqueue_speaker_relabel(
                child_id,
                None,
                parent_policy,
                &root.join("speaker.gguf"),
                None,
            )
            .unwrap();
        assert!(
            refreshed.is_none(),
            "a timed re-transcription child labels in place instead of creating another version"
        );
        let manifest: Manifest =
            serde_json::from_slice(&fs::read(child_dir.join("job.json")).unwrap()).unwrap();
        store
            .with_import_label_audio(&manifest, &child_dir, |reference| {
                assert_eq!(
                    fs::canonicalize(reference.path()).unwrap(),
                    fs::canonicalize(&track_path).unwrap()
                );
                assert_eq!(reference.version(), Some(&version));
                assert_eq!(fs::read(reference.path()).unwrap(), wav);
                Ok(())
            })
            .unwrap();
        assert_eq!(store.list().unwrap().len(), 1, "in-place labeling must not add a job");
    }
}
