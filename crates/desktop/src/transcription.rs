//! Explicit, local speech jobs. A durable manifest is pending until a separately published, immutable result exists. Listing jobs never starts recognition.

use crate::{
    finalization::{
        LiveFinalizationDiagnostics, LiveSpeechContext, ProofDiagnostics, ProofRejection,
        SpeechPassEvent, SpeechPassKind,
    },
    live::final_stream,
    live_speakers::{LiveSpeakerResult, ReplayEvidence, ReplayWords, SpeakerSource, changed_source},
    retention::{self, RetentionPolicy},
    settings::{DecodeResources, Settings},
    vocabulary::Vocabulary,
};
use capture_store::{State, Store, Tail};
use local_asr::{Cancellation, CrispAsr, DecodeProgress, MODEL_CATALOG, ModelArtifact, ModelKind, SpeakerSegment, TimedWord};

type ProgressObserver = dyn Fn(JobProgress) + Send + Sync;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

#[cfg(test)]
#[path = "../tests/speaker/worker.rs"]
mod speaker_tests;
mod import_recovery;
pub(crate) mod live_progress;
use live_progress::LiveProgress;
pub(crate) use import_recovery::ImportTiming;
#[cfg(feature = "controller-test-fixtures")]
pub use import_recovery::write_pending_import_fixture;

#[cfg(test)]
#[path = "../tests/speaker/quiet_finalization.rs"]
mod quiet_finalization_tests;

// Bound both the per-word allocation overhead and its contents across all windows, including inserted spaces.
const MAX_STREAM_WORDS: usize = 64 * 1024;
const MAX_STREAM_WORD_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineSelection {
    pub executable: PathBuf,
    pub model: PathBuf,
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "DecodeResources::automatic")]
    pub resources: DecodeResources,
}

impl EngineSelection {
    fn engine(&self, cancellation: &Cancellation) -> io::Result<CrispAsr> {
        let engine =
            CrispAsr::new_with_cancellation(&self.executable, &self.model, cancellation.clone())
                .map_err(io::Error::other)?
                .with_resources(self.resources.threads, self.resources.processors);
        match &self.language {
            Some(language) => engine.with_language(language).map_err(io::Error::other),
            None => Ok(engine),
        }
    }
}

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

mod import_path;
mod import_attempt;
pub use import_attempt::ImportAttempt;
mod import_progress;
pub use import_progress::{ImportAudioProgress, import_queue_eta, import_queue_eta_at};
mod relabel;
pub use relabel::SpeakerIntent;
use relabel::RelabelAudio;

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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobResult {
    pub raw: String,
    pub corrected: String,
    pub recovery_warning: Option<String>,
}

/// Optional import speaker labels and, only when a fresh timed pass was required, the raw transcript they describe.
pub struct ImportSpeakerLabels {
    pub segments: Vec<SpeakerSegment>,
    pub fresh_raw: Option<String>,
    /// True when labels were published to retained storage; false keeps session-only labels in controller memory.
    pub persisted: bool,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    source: JobSource,
    selection: EngineSelection,
    /// Only an explicit single-source Stop can nominate committed live text. Old manifests and manual recovery have no such evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    live_coverage: Option<crate::live::StoppedLiveCoverage>,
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
    speaker_intent: Option<SpeakerIntent>,
    #[serde(default)]
    speaker_request_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relabel_parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relabel_audio: Option<RelabelAudio>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    primary_timing: Option<RecordedTiming>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    playback_tracks: Vec<PlaybackTrack>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    stream_final: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    one_speaker: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaybackTrack {
    pub ordinal: u16,
    pub label: String,
    pub offset: Duration,
    pub duration: Option<Duration>,
}

fn playback_tracks(root: &Path, take: &str) -> Vec<PlaybackTrack> {
    use crate::recording::{CaptureSource, tracks::{self, TimingEvent}};
    let Ok(group) = tracks::load_receipt(root, take) else { return Vec::new() };
    let mut result = Vec::with_capacity(group.tracks.len());
    for (index, route) in group.tracks.into_iter().enumerate() {
        let label = match route.source {
            CaptureSource::Input(name) => name.unwrap_or_else(|| "Default microphone".into()),
            CaptureSource::Playback(name) => name.unwrap_or_else(|| "Computer playback".into()),
        };
        let observation = match tracks::first_timing(root, take, index) {
            Ok(TimingEvent::FirstBlock { callback_us, frames, sample_rate, endpoint, .. }) => {
                let first = RecordedTiming { frames, sample_rate }.duration().unwrap_or_default();
                let start = Duration::from_micros(callback_us).saturating_sub(first);
                let duration = tracks::read_end(root, take, index).ok().flatten().and_then(|end| {
                    RecordedTiming { frames: end.accepted_frames, sample_rate }.duration()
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
    let origin = result.iter().filter(|track| track.duration.is_some())
        .map(|track| track.offset).min().unwrap_or_default();
    for track in &mut result {
        track.offset = track.offset.saturating_sub(origin);
    }
    result
}

#[derive(Serialize, Deserialize)]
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub(crate) struct ImportVersion {
    len: u64,
    modified_ns: i128,
    #[cfg(unix)]
    #[serde(default)]
    inode: (u64, u64, i64, i64),
    #[cfg(windows)]
    #[serde(default)]
    created: u64,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_id: Option<(u64, u128)>,
}

impl ImportVersion {
    pub(crate) fn capture(root: &Path, id: &str) -> io::Result<Self> {
        validate_take_id(id)?;
        let file = regular_file(&root.join(format!("capture-{id}.ulc")))?;
        Self::from_metadata(&file.metadata()?)
    }

    fn nanos(time: SystemTime) -> i128 {
        // SystemTime's serde representation rejects dates before 1970. Such timestamps on a valid imported WAV must not prevent core transcription.
        match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos() as i128,
            Err(error) => -(error.duration().as_nanos() as i128),
        }
    }

    fn from_metadata(meta: &fs::Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified_ns: Self::nanos(meta.modified()?),
            #[cfg(unix)]
            inode: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            created: meta.creation_time(),
            #[cfg(windows)]
            file_id: None,
        })
    }

    fn imported(file: &File) -> io::Result<Self> {
        let version = Self::from_metadata(&file.metadata()?)?;
        #[cfg(windows)]
        let version = Self {
            file_id: Some(crate::recording::tracks::release::windows_file_id(file)?),
            ..version
        };
        Ok(version)
    }
}

/// Identity of the files selected for one recognition route. Check the same instances again before trusting recovered words.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SpeechInputs(Vec<(PathBuf, ImportVersion)>);

impl SpeechInputs {
    pub(crate) fn read(paths: Vec<PathBuf>) -> io::Result<Self> {
        paths.into_iter().map(|path| {
            let version = ImportVersion::imported(&regular_file(&path)?)?;
            Ok((path, version))
        }).collect::<io::Result<_>>().map(Self)
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        if self.0.is_empty() {
            return Err(invalid("The timed recognition proof has no decoder files."));
        }
        for (path, expected) in &self.0 {
            if ImportVersion::imported(&regular_file(path)?)? != *expected {
                return Err(invalid("The speech engine, worker or model changed during recognition."));
            }
        }
        Ok(())
    }
}

/// The displayed pathname is historical metadata. Authority to read it comes from a separate, verified submission-time stamp.
#[derive(Clone, Debug)]
pub struct ImportReference {
    path: PathBuf,
    version: Option<ImportVersion>,
    duration: Option<Duration>,
}

// Duration is optional metadata, not part of the identity used to reselect a previously queued file.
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
    fn inspect(path: PathBuf) -> io::Result<Self> {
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

    fn verify(&self, file: &File) -> io::Result<()> {
        let expected = self
            .version
            .as_ref()
            .ok_or_else(|| invalid("No verified identity was recorded for this original."))?;
        if &ImportVersion::imported(file)? != expected {
            return Err(invalid(
                "The original audio changed or its identity could not be verified.",
            ));
        }
        Ok(())
    }

    /// A result can test availability without scanning WAV chunks. The returned descriptor still names the submitted object.
    pub fn open_verified(&self) -> io::Result<File> {
        if !self.path.is_absolute() {
            return Err(invalid("No absolute import path was recorded."));
        }
        let file = open_import(&checked_path(&self.path)?)?;
        self.verify(&file)?;
        Ok(file)
    }

    /// Keep the descriptor through consumption. On Unix the second check also rejects a simultaneous in-place edit before the result can be published.
    pub fn with_file<T>(&self, read: impl FnOnce(File) -> io::Result<T>) -> io::Result<T> {
        let mut file = self.open_verified()?;
        if is_riff_wave(&mut file)? {
            inspect_wav(&mut file)?;
        }
        file.rewind()?;
        let value = read(file.try_clone()?)?;
        self.verify(&file)?;
        Ok(value)
    }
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

#[derive(Clone, Debug, PartialEq, Eq)]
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

/// Map verified timed transcript words onto byte positions in `raw`. The
/// concatenated pieces must reconstruct the exact retained text; any mismatch
/// returns `None` so callers drop labels instead of guessing by substring.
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

/// Merge chronologically ordered bounded speaker sessions into one plain-text
/// receipt. Positions are anchored to the verified transcript word clock and
/// restricted to each session's audio interval; ambiguous repeated words or
/// divergent words drop only the affected session instead of guessing or
/// retroactively assigning earlier words.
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
        // Match each session transactionally inside its own word-position window;
        // an ambiguous repeated phrase, a mismatch, or a phrase outside the
        // session interval drops only that session.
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
    Ok(SpeakerSegment { start_ms: 0, end_ms, speaker: Some(1), text: plain.raw.trim().to_owned() })
}

/// Keep only annotations. A second copy of the words would outlive the plain transcript's independent retention decision.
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
            spans: segments.iter().map(|segment| SpeakerSpan {
                start_ms: segment.start_ms,
                end_ms: segment.end_ms,
                speaker: segment.speaker,
                text_bytes: segment.text.len(),
            }).collect(),
        }
    }

    fn restore(&self, id: &str, mut raw: &str) -> io::Result<Vec<SpeakerSegment>> {
        let damaged =
            || io::Error::new(io::ErrorKind::InvalidData, "Invalid speaker-label receipt.");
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

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions are reparse points but need not be reported as ordinary symbolic links.
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn checked_path(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && !matches!(
            prefix.kind(),
            std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
        )
    {
        return Err(invalid(
            "Select a local file or folder, not a network or device path.",
        ));
    }
    // Check from root downward so selecting a child inside an already-linked directory does not bypass the discovery rule.
    for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if is_link(&fs::symlink_metadata(part)?) {
            return Err(invalid("Symbolic links and junctions are skipped."));
        }
    }
    Ok(path)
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
            let checked = checked_path(&path)?;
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
        // Keep the strict integrity checks, including rejection of a truncated WAV even if the decoder tolerates it.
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
    if !path.extension().is_some_and(|ext| local_asr::media::IMPORT_EXTENSIONS.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed)))
        || !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid("Select a regular file with a supported audio extension."));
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
                // Other valid encodings retain the original decoder path and conversion semantics.
                let rate = u32::from_le_bytes(fmt[4..8].try_into().unwrap());
                if fmt[..2] == [1, 0] && bits == 16 && (8_000..=384_000).contains(&rate) {
                    pcm16 = Some(capture_store::PcmFormat { sample_rate: rate, channels });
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
            Ok(pcm16.map(|format| WavPcm16 { format, start, frames: size / u64::from(block) }))
        }
        _ => Err(invalid("Missing or incomplete WAV audio frames.")),
    }
}

#[derive(Clone, Debug)]
pub struct JobStore {
    root: PathBuf,
    jobs: PathBuf,
    cancellation: Cancellation,
    import_attempt: Option<ImportAttempt>,
    background_gate: Option<(Arc<AtomicBool>, bool)>,
    speaker_proof: Option<crate::live_speakers::LiveSpeakerProof>,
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

    /// Bind recognition started through this store and its clones to the owning controller's lifetime. Independent store handles remain independent.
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

    pub fn with_live_speaker_proof(mut self, proof: crate::live_speakers::LiveSpeakerProof) -> Self {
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
        let original = ImportReference::inspect(checked_path(path)?)?;
        self.enqueue_file_inner(original, selection, None)
    }

    pub fn enqueue_file_with_retention(
        &self,
        path: &Path,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        policy.validate()?;
        let original = ImportReference::inspect(checked_path(path)?)?;
        self.enqueue_file_inner(original, selection, Some(policy.for_import()))
    }

    /// A later open can confirm the probe's identity, but may never nominate a new original.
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

    /// Explicit selection may resume a verified pending import, including a repairable legacy result. Damaged managed text is immutable: selecting its file starts a separate job.
    pub fn pending_imports(&self) -> io::Result<HashMap<ImportReference, Job>> {
        let mut pending = HashMap::new();
        for job in self.list()? {
            if !matches!(job.source, JobSource::File(_)) || job.status == JobStatus::Completed {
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

    /// Older clients can still request archival; an external source never becomes an owned audio asset.
    pub fn archive_import_audio(&self, id: &str, now: u64) -> io::Result<retention::ArchiveOutcome> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let JobSource::File(path) = manifest.source else {
            return Err(invalid("Expected an imported file job."));
        };
        retention::archive_import(&self.root, id, now, &path)
    }

    /// Load the last known path even if the file has moved, or an older manifest has no identity evidence.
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
                stream_final: false,
                one_speaker: false,
                live_coverage: None,
                import_version: original.version,
                import_duration: original.duration,
                import_cancelled: false,
                relabel_speaker_model: None,
                speaker_intent: None,
                speaker_request_generation: 0,
                relabel_parent: None,
                relabel_audio: None,
                source: JobSource::File(original.path),
                selection: selection.clone(),
                retention,
            },
            false,
        )?;
        let dir = tmp.keep();
        sync_dir(&self.jobs)?;
        self.get(dir.file_name().unwrap().to_str().unwrap())
    }

    /// Repeated recovery of one take always returns the original job, even if settings have since changed. Use `reselect` for an intentional pending-job retry with new settings.
    pub fn enqueue_take(&self, take_id: &str, selection: &EngineSelection) -> io::Result<Job> {
        self.enqueue_take_inner(take_id, selection, None, None, false)
    }

    pub fn enqueue_take_with_retention(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        policy: RetentionPolicy,
    ) -> io::Result<Job> {
        self.enqueue_stopped_take(take_id, selection, policy, None)
    }

    /// First submission after a restart. The original receipt takes precedence. Without one, only an explicit choice for this take can add text to History; current preferences are never evidence.
    pub fn enqueue_recovered_take(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        legacy_text: Option<retention::RetentionWindow>,
    ) -> io::Result<Job> {
        let dir = self.directory(&format!("take-{take_id}"))?;
        let fallback = match regular_file(&dir.join("result.json")) {
            // Some older Notes jobs have an immutable result without a manifest. Publishing a managed manifest over it would hide that result or prevent its explicit repair.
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
        self.enqueue_take_inner(take_id, selection, fallback, None, false)
    }

    pub fn enqueue_stopped_take(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        policy: RetentionPolicy,
        live_coverage: Option<crate::live::StoppedLiveCoverage>,
    ) -> io::Result<Job> {
        self.enqueue_streamed_take(take_id, selection, policy, live_coverage, false)
    }

    pub fn enqueue_streamed_take(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        policy: RetentionPolicy,
        live_coverage: Option<crate::live::StoppedLiveCoverage>,
        stream_final: bool,
    ) -> io::Result<Job> {
        policy.validate()?;
        self.enqueue_take_inner(take_id, selection, Some(policy), live_coverage, stream_final)
    }

    fn enqueue_take_inner(
        &self,
        take_id: &str,
        selection: &EngineSelection,
        retention: Option<RetentionPolicy>,
        live_coverage: Option<crate::live::StoppedLiveCoverage>,
        stream_final: bool,
    ) -> io::Result<Job> {
        validate_take_id(take_id)?;
        let id = format!("take-{take_id}");
        let dir = self.directory(&id)?;
        // A pre-existing job owns its snapshot; a newly submitted live take gets its policy from registration, even through the old enqueue API.
        match self.get(&id) {
            Ok(existing) => return Ok(existing),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        validate_selection(selection)?;
        let mut selection = selection.clone();
        let (retention, one_speaker) = if let Some(capture) =
            crate::recording::capture_consent::snapshot(&self.root, take_id)?
        {
            selection.language = capture.language;
            (Some(capture.policy), capture.one_speaker)
        } else {
            (retention, false)
        };
        private_directory(&dir)?;
        let manifest = Manifest {
            primary_timing: None,
            stream_final,
            one_speaker,
            playback_tracks: if retention.is_some_and(|policy| policy.audio.is_some()) {
                playback_tracks(&self.root, take_id)
            } else {
                Vec::new()
            },
            live_coverage,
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
        };
        match publish(&dir, "job.json", &manifest, false) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            other => other?,
        }
        sync_dir(&self.jobs)?;
        self.get(&id)
    }

    pub fn list(&self) -> io::Result<Vec<Job>> {
        Ok(self.scan()?.jobs)
    }

    /// Read every raw job manifest for engine executable references, including
    /// jobs with damaged results or otherwise unavailable full job records.
    /// Any unreadable or malformed manifest fails the whole scan so engine
    /// cleanup can skip deletion instead of guessing.
    pub fn referenced_engine_paths(&self) -> io::Result<BTreeSet<PathBuf>> {
        let mut referenced = BTreeSet::new();
        for entry in fs::read_dir(&self.jobs)? {
            let entry = entry?;
            let dir = entry.path();
            let metadata = fs::symlink_metadata(&dir)?;
            if is_link(&metadata) {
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
            if is_link(&manifest_metadata) || !manifest_metadata.is_file() {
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
        import_recovery::sweep(&dir, || {
            let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
            if !manifest.source.is_import() {
                return Err(invalid("Expected an imported file job."));
            }
            // A damaged result is reported separately. It cannot extend the lifetime of pending words.
            if retention::status(&self.root, id, now).ok().flatten().is_some_and(|s| s.completed) {
                return Ok(None);
            }
            Ok(manifest.retention.and_then(|policy| policy.text))
        }, now)
    }

    pub fn scan(&self) -> io::Result<JobListing> {
        let mut listing = JobListing::default();
        let now = unix_now()?;
        for entry in fs::read_dir(&self.jobs)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || is_link(&fs::symlink_metadata(entry.path())?) {
                continue;
            }
            let id = entry.file_name();
            let Some(id) = id.to_str().filter(|s| valid_job_id(s)) else {
                continue;
            };
            match self.maintain_import_recovery(id, now) {
                Ok(Some(deadline)) => listing.import_expiries.push((deadline, id.to_owned())),
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    listing.unavailable.push((id.to_owned(), format!("Import recovery cleanup: {error}")));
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
                    // A legacy delete persists its explicit receipt before unlinking the old payload. Finish just that authorized cleanup on reopening.
                    if retention::transcript_deleted(&self.root, id).unwrap_or_default()
                        && regular_file(&entry.path().join("result.json")).is_ok()
                        && let Err(error) = self.delete_transcript(id)
                    {
                        listing.unavailable.push((id.to_owned(), format!("Transcript deletion cleanup: {error}")));
                    }
                    listing.jobs.push(job);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {} // creation interrupted before publishing a job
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
        if manifest.playback_tracks.is_empty() && let JobSource::Take(take) = manifest.source {
            return Ok(playback_tracks(&self.root, &take));
        }
        Ok(manifest.playback_tracks)
    }

    /// Inspect without moving, repairing, or starting inference. A completed text-off or expired job stays completed; visible but malformed text leaves the source in recovery.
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
        // No legacy fallback even if a managed job's publication was interrupted before the retention receipt was written.
        match regular_file(&dir.join("job.json")) {
            Ok(f) => {
                let manifest: Manifest = serde_json::from_reader(f)?;
                if manifest.retention.is_some() {
                    return Ok(None);
                }
            }
            // A standalone immutable result is a supported legacy Notes input.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        legacy_result(&dir)
    }

    /// Delete an explicitly selected result. A legacy result first gets a content-free completion receipt so a restart or ordinary retry cannot recreate it.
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
            if owned_labels { fs::remove_file(labels)?; }
            fs::remove_file(dir.join("result.json"))?;
            sync_dir(&dir)?;
        }
        retention::delete_transcript(&self.root, id)?;
        if manifest.source.is_import() {
            import_recovery::clear(&dir)?;
        }
        Ok(())
    }

    /// Save a user stop or explicit retry under the normal job lock. If completion won, leave the published result untouched.
    pub fn set_import_cancelled(&self, id: &str, cancelled: bool) -> io::Result<Job> {
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut job = self.get(id)?;
        if !job.source.is_import() {
            return Err(invalid("Expected an imported file job."));
        }
        if job.status != JobStatus::Completed && job.import_cancelled != cancelled {
            let mut manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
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
        let changed_import = manifest.source.is_import() && manifest.selection != *selection;
        manifest.selection = selection.clone();
        manifest.live_coverage = None;
        publish(&dir, "job.json", &manifest, true)?;
        if changed_import {
            import_recovery::clear(&dir)?;
        }
        self.get(id)
    }

    /// Blocking worker entry point. A duplicate concurrent run gets WouldBlock. A retry after publication simply reads the original result.
    pub fn run(&self, id: &str, vocabulary: &Vocabulary) -> io::Result<JobResult> {
        self.run_inner(id, vocabulary, None, None, None, None)
    }

    pub fn run_with_retention(
        &self,
        id: &str,
        vocabulary: &Vocabulary,
        policy: RetentionPolicy,
    ) -> io::Result<JobResult> {
        policy.validate()?;
        self.run_inner(id, vocabulary, Some(policy), None, None, None)
    }

    fn run_inner(
        &self,
        id: &str,
        vocabulary: &Vocabulary,
        requested: Option<RetentionPolicy>,
        session_model: Option<(&EngineSelection, SessionAudio)>,
        progress: Option<&ProgressObserver>,
        live_progress: Option<&LiveProgress>,
    ) -> io::Result<JobResult> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        if manifest.import_cancelled {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "This import was cancelled. Retry it explicitly."));
        }
        let now = unix_now()?;
        let managed = retention::status_with_consent(&self.root, id, now)?;
        if let Some((selection, _)) = session_model {
            if !managed.as_ref().is_some_and(|(assets, text_off)| assets.completed && *text_off)
                || !matches!(&manifest.source, JobSource::Take(take) if format!("take-{take}") == id)
            {
                return Err(invalid("Session recovery requires a completed take with an explicit text-off receipt."));
            }
            // In-memory selection only. Preserve the take's language and never change its manifest, receipt, or journal.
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
            Ok(Some(existing)) => {
                if manifest.source.is_import() {
                    let _ = import_recovery::clear(&dir);
                }
                return Ok(existing);
            }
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
            if manifest.source.is_import() {
                let _ = import_recovery::clear(&dir);
            }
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
        // Repairing a legacy result preserves its immutable-result contract. For a pending migration, current preferences are only an upper bound; the original capture receipt, if any, is the evidence for keeping assets.
        if let Some(policy) = requested
            && damaged.is_none()
        {
            let original = match (&manifest.retention, &manifest.source) {
                (Some(snapshot), _) => Some(*snapshot),
                (None, JobSource::Take(take)) => crate::recording::capture_consent::read(&self.root, take)?,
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
                if manifest.source.is_import() {
                    import_recovery::retire_stale(&dir, snapshot.text, now)?;
                }
                manifest.retention = Some(snapshot);
                publish(&dir, "job.json", &manifest, true)?;
            }
        }
        let mut primary_timing = None;
        let mut import_timing = None;
        let mut used_timed_words = false;
        let mut replay = ReplayEvidence::Unchecked;
        let speaker_proof = self.speaker_proof.as_ref().filter(|proof| proof.matches(id));
        let (raw, recovery_warning) = match &manifest.source {
            JobSource::File(_) | JobSource::RecoveredTake(_) => {
                // A managed publication already in progress may have a narrower or expired text grant. Let its existing receipt govern the result independently.
                let checkpoint_window = if managed.is_none() && damaged.is_none() {
                    manifest.retention.and_then(|policy| policy.text)
                } else {
                    None
                };
                let transcribe = |original: &ImportReference| import_recovery::transcribe(
                    self, &dir, &manifest, original, checkpoint_window, progress,
                );
                let recognized = if let JobSource::RecoveredTake(take) = &manifest.source {
                    self.with_relabel_audio(take, manifest.relabel_audio.as_ref(), &dir, transcribe)?
                } else {
                    transcribe(&manifest.import_reference().expect("file source"))?
                };
                if let Some(attempt) = &self.import_attempt {
                    attempt.finish_audio();
                    attempt.store_timing(recognized.timing.clone());
                }
                import_timing = recognized.timing;
                (recognized.text, None)
            }
            JobSource::Take(_) if matches!(session_model, Some((_, SessionAudio::RetainedPrimary))) => {
                // Only track zero belongs to the primary recognition route. Recheck the receipt and expiry at use, even if the detail view is stale.
                let (format, mut audio, frames) = retention::verified_asset(&self.root, id, 0, unix_now()?)?
                    .ok_or_else(|| invalid("The retained primary audio is unavailable or has expired."))?;
                let engine = self.engine(&manifest.selection, false)?;
                let words = match format {
                    retention::AudioFormat::Wav => {
                        let mut signature = [0; 4];
                        audio.read_exact(&mut signature)?;
                        audio.rewind()?;
                        if &signature == b"RF64" {
                            // The packaged demuxer reads the 64-bit ds64 sizes and source sample rate from this already-open asset. Recognition consumes bounded resampled windows without a working WAV.
                            engine.transcribe_media_file(audio)
                        } else {
                            inspect_wav(&mut audio)?;
                            engine.transcribe_wav_file(audio)
                        }
                    }
                    retention::AudioFormat::M4aAacLc => engine.transcribe_media_prefix(audio, frames),
                }.map_err(io::Error::other)?;
                if !retention::status_with_consent(&self.root, id, unix_now()?)?.is_some_and(|(assets, text_off)| assets.completed && text_off && assets.audio_tracks.contains(&0)) {
                    return Err(invalid("The retained primary audio expired or was removed during transcription."));
                }
                (words, None)
            }
            JobSource::Take(take_id) => {
                // With no Stop proof recognition is mandatory. Report a missing selected engine before accessing the journal, as in the original public retry path.
                let mut engine = if manifest.live_coverage.is_none() {
                    Some(self.engine(&manifest.selection, false)?)
                } else {
                    None
                };
                let source = speaker_proof.and_then(|_| SpeakerSource::read(&self.root, take_id).ok());
                let mut recovered = Store::open(&self.root)?.recover(take_id)?;
                let summary = recovered.summary();
                primary_timing = Some(RecordedTiming {
                    frames: summary.frames,
                    sample_rate: summary.format.sample_rate,
                });
                let warning = match (summary.state, summary.tail) {
                    (_, Tail::Short(_) | Tail::Damaged(_)) => Some("Transcribed only the recoverable prefix; the original journal is unchanged.".into()),
                    (State::Interrupted, _) => Some("Transcribed an interrupted take up to its last saved frame.".into()),
                    _ => None,
                };
                let proof_present = manifest.live_coverage.is_some();
                let matched_proof = manifest
                    .live_coverage
                    .as_ref()
                    .filter(|proof| proof.matches(&self.root, take_id, &manifest.selection));
                let mut proof_diagnostics = ProofDiagnostics::default();
                let mut verified = if let Some(proof) = matched_proof {
                    let (result, diagnostics) = proof.verify_live_detailed(&mut recovered);
                    proof_diagnostics = diagnostics;
                    match result {
                        Ok(verified) => verified,
                        Err(_) => {
                            proof_diagnostics.rejection = ProofRejection::JournalMismatch;
                            None
                        }
                    }
                } else {
                    None
                };
                let proof_accepted = verified.is_some();
                let proof_outcome = live_progress.map_or(
                    crate::finalization::LiveProofOutcome::Absent,
                    |live| {
                        live.context.proof_outcome(
                            proof_present,
                            matched_proof.is_some(),
                            proof_accepted,
                        )
                    },
                );
                // Only bypass an otherwise valid prefix if the existing label path can receive the replacement clock. A persisted intent by itself cannot consume that clock.
                let speakers_need_full_pass = verified.is_some()
                    && matched_proof.is_some_and(|proof| proof.is_timed_prefix())
                    && source.is_some();
                if speakers_need_full_pass {
                    verified = None;
                }
                let format = summary.format;
                let mut failed_remainder = false;
                if let Some(prefix) = verified.as_mut().filter(|prefix| prefix.has_repair_work()) {
                    let frames = if prefix.tail_frames > 0 {
                        prefix.tail_frames
                    } else {
                        prefix.tail.len() as u64 / u64::from(format.channels)
                    };
                    let timed_repair = matched_proof.is_some_and(|proof| proof.is_timed_prefix());
                    let reused_suffix_frames = prefix.suffix_frames;
                    if let Some(live) = live_progress {
                        live.start_with_reused_suffix(
                            SpeechPassKind::Remainder,
                            frames,
                            format.sample_rate,
                            reused_suffix_frames,
                        );
                    }
                    let decoder = self.engine(&manifest.selection, false)?;
                    let decoded = if let Some(proof) = matched_proof.filter(|proof| proof.is_timed_prefix()) {
                        let publish = |text: &str| {
                            if let Some(observe) = progress {
                                observe(JobProgress::Caption(text.to_owned()));
                            }
                        };
                        let mut repair_decode = |pcm: &[i16], window: crate::live::RepairWindow| {
                            if let Some(live) = live_progress {
                                live.entered_decoder();
                            }
                            let observe_timed = |event| {
                                live_progress::forward_repair_event(
                                    event,
                                    live_progress,
                                    progress,
                                    window,
                                    frames,
                                    format.sample_rate,
                                    reused_suffix_frames,
                                )
                            };
                            let words = decoder.transcribe_timed_pcm16_with_events(
                                pcm,
                                summary.format.sample_rate,
                                summary.format.channels,
                                &observe_timed,
                            )
                            .map_err(io::Error::other)?;
                            if !proof.matches(&self.root, take_id, &manifest.selection) {
                                return Err(invalid("The timed recognition inputs changed while decoding the suffix."));
                            }
                            Ok(words)
                        };
                        if prefix.uses_streaming_plan() {
                            prefix.decode_repair_streaming(
                                &mut recovered,
                                summary.format.sample_rate,
                                &self.cancellation,
                                &mut repair_decode,
                                publish,
                            )
                        } else {
                            prefix.decode_repair(
                                summary.format.sample_rate,
                                &mut repair_decode,
                                publish,
                            )
                        }
                    } else {
                        if let Some(live) = live_progress {
                            live.entered_decoder();
                        }
                        match (progress, live_progress) {
                            (None, None) => decoder.transcribe_pcm16(&prefix.tail, format.sample_rate, format.channels),
                            _ => decoder.transcribe_pcm16_with_events(
                                &prefix.tail, summary.format.sample_rate, summary.format.channels,
                                &|event| match event {
                                    local_asr::DecodeEvent::Progress(DecodeProgress::RESET) => {
                                        if let Some(live) = live_progress {
                                            live.restart_if_measured(SpeechPassKind::Remainder, frames, format.sample_rate);
                                        }
                                    }
                                    local_asr::DecodeEvent::Progress(sample) => {
                                        if let Some(live) = live_progress { live.advance(sample); }
                                        if let Some(observe) = progress { observe(JobProgress::Decoder(sample)); }
                                    }
                                    local_asr::DecodeEvent::Caption(caption) => {
                                        if let Some(observe) = progress { observe(JobProgress::Caption(caption)); }
                                    }
                                },
                            ),
                        }.map_err(io::Error::other)
                    };
                    match decoded {
                        Ok(tail) => {
                            let tail = tail.trim();
                            if !prefix.text.is_empty() && !tail.is_empty() {
                                prefix.text.push(' ');
                            }
                            prefix.text.push_str(tail);
                            if !timed_repair && let Some(observe) = progress {
                                observe(JobProgress::Caption(prefix.text.clone()));
                            }
                        }
                        Err(_) => {
                            // A short boundary can need more context, and PCM-only limits do not apply to full-file recognition.
                            self.cancellation.check()?;
                            verified = None;
                            failed_remainder = true;
                            engine = Some(decoder);
                        }
                    }
                }
                let raw = if let Some(prefix) = verified {
                    used_timed_words = matched_proof.is_some_and(|proof| proof.is_timed() && !proof.is_timed_prefix());
                    if let Some(live) = live_progress {
                        live.diagnostics(LiveFinalizationDiagnostics {
                            joins: live.context.join_diagnostics,
                            proof: proof_outcome,
                            rejection: proof_diagnostics.rejection,
                            gap_count: proof_diagnostics.gap_count,
                            gap_frames: proof_diagnostics.gap_frames,
                            gap_samples: proof_diagnostics.gap_samples,
                            full_pass: None,
                        });
                        live.finish_reuse();
                    }
                    if let Some(observe) = progress {
                        observe(JobProgress::Decoder(DecodeProgress { completed: 1, total: 1 }));
                    }
                    prefix.text
                } else {
                    let pass_kind = live_progress.map(|live| {
                        if speakers_need_full_pass {
                            SpeechPassKind::SpeakerTiming
                        } else {
                            live.context.full_pass_kind(proof_outcome, failed_remainder)
                        }
                    });
                    if let Some((live, kind)) = live_progress.zip(pass_kind) {
                        live.start(kind, summary.frames, format.sample_rate);
                        live.diagnostics(LiveFinalizationDiagnostics {
                            joins: live.context.join_diagnostics,
                            proof: proof_outcome,
                            rejection: proof_diagnostics.rejection,
                            gap_count: proof_diagnostics.gap_count,
                            gap_frames: proof_diagnostics.gap_frames,
                            gap_samples: proof_diagnostics.gap_samples,
                            full_pass: Some(kind),
                        });
                    }
                    let forward_sample = |sample| {
                        if let Some((live, kind)) = live_progress.zip(pass_kind) {
                            if sample == DecodeProgress::RESET {
                                live.restart_if_measured(kind, summary.frames, format.sample_rate);
                            } else {
                                live.advance(sample);
                            }
                        }
                        if let Some(observe) = progress { observe(JobProgress::Decoder(sample)); }
                    };
                    if let Some(observe) = progress {
                        observe(JobProgress::Decoder(DecodeProgress::RESET));
                    }
                    let engine = match engine {
                        Some(engine) => engine,
                        None => self.engine(&manifest.selection, false)?,
                    };
                    let mut stream_attempted = false;
                    let streamed = if manifest.stream_final && engine.has_resident_session()
                        && summary.state == State::Completed && summary.tail == Tail::Clean
                        && let Some(observe) = progress
                    {
                        stream_attempted = true;
                        let forward_stream = |event| match event {
                            JobProgress::Decoder(sample) => forward_sample(sample),
                            event => observe(event),
                        };
                        let streamed = match self.stream_finalized(&mut recovered, &forward_stream, source.is_some(), |pcm, want_timing, events| {
                            if let Some(live) = live_progress {
                                live.entered_decoder();
                            }
                            let format = summary.format;
                            if want_timing {
                                engine.transcribe_resident_pcm16_with_timing_events(
                                    pcm,
                                    format.sample_rate,
                                    format.channels,
                                    events,
                                )
                            } else {
                                engine.transcribe_resident_pcm16_with_events(
                                    pcm,
                                    format.sample_rate,
                                    format.channels,
                                    events,
                                ).map(|text| (text, None))
                            }.map_err(io::Error::other)
                        }) {
                            Ok(raw) => raw,
                            Err(_) => {
                                self.cancellation.check()?;
                                observe(JobProgress::Decoder(DecodeProgress::RESET));
                                None
                            }
                        };
                        if streamed.is_none()
                            && let Some((live, kind)) = live_progress.zip(pass_kind)
                        {
                            live.restart_stream_fallback(kind, summary.frames, format.sample_rate);
                        }
                        streamed
                    } else {
                        None
                    };
                    if streamed.is_none() && !stream_attempted
                        && let Some((live, kind)) = live_progress.zip(pass_kind)
                    {
                        live.restart_if_measured(kind, summary.frames, format.sample_rate);
                    }
                    if let Some(stream) = streamed {
                        replay = self.checked_replay(take_id, source, stream.words);
                        stream.text
                    } else {
                        check_take_size(summary)?;
                        // A hard exit can strand this deterministic export. Discovery or a later attempt reclaims it under the same job lock.
                        remove_export(&dir)?;
                        let mut wav = tempfile::Builder::new()
                            .prefix("working")
                            .suffix(".wav")
                            .rand_bytes(0)
                            .tempfile_in(&dir)?;
                        recovered.write_wav(wav.as_file_mut())?;
                        drop(recovered);
                        let forward = |event| match event {
                            local_asr::DecodeEvent::Progress(sample) => forward_sample(sample),
                            local_asr::DecodeEvent::Caption(caption) => {
                                if let Some(observe) = progress { observe(JobProgress::Caption(caption)); }
                            },
                        };
                        if let Some(live) = live_progress {
                            live.entered_decoder();
                        }
                        let raw = if let Some(source) = source.filter(|_| summary.state == State::Completed && summary.tail == Tail::Clean) {
                            let (raw, words) = engine.transcribe_wav_with_timing(
                                wav.path(), progress.map(|_| &forward as &(dyn Fn(local_asr::DecodeEvent) + Sync))
                            ).map_err(io::Error::other)?;
                            replay = self.checked_replay(take_id, Some(source), words);
                            raw
                        } else {
                            match progress {
                                Some(_) => engine.transcribe_wav_with_events(wav.path(), &forward),
                                None => engine.transcribe_wav(wav.path()),
                            }.map_err(io::Error::other)?
                        };
                        if let Some(live) = live_progress {
                            live.advance(DecodeProgress { completed: 1, total: 1 });
                        }
                        wav.close()?;
                        raw
                    }
                };
                (raw, warning)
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
        if session_model.is_some() { return Ok(result); }
        if let Some(attempt) = &self.import_attempt {
            attempt.begin_publication()?;
            if let Some(observe) = progress {
                observe(JobProgress::Publishing);
            }
        }
        if let Some(version) = damaged {
            replace_damaged_result(&dir, version, &result)?;
        } else if let Some(policy) = manifest.retention {
            let now = unix_now()?;
            let published = retention::publish_result_with_status(&self.root, id, policy, now, &result)?;
            if published && let Some(timing) = import_timing.as_ref() {
                let _ = retention::publish_import_timing(&self.root, id, now, timing);
            }
            if published && let Some(proof) = speaker_proof {
                if used_timed_words { proof.published(id); }
                proof.publish_replay(replay);
            }
            // Timing is optional metadata for Statistics. A failed metadata update or a crash here must never take a completed transcript away or rerun recognition.
            if manifest.primary_timing.is_none() && primary_timing.is_some() {
                manifest.primary_timing = primary_timing;
                let _ = publish(&dir, "job.json", &manifest, true);
            }
            // A crash can leave a fully written text payload just before the completion marker. The retention store preserves those first bytes; deliver that same committed version on resume.
            if managed.is_some()
                && let Some(existing) = self.result(id)?
            {
                return Ok(existing);
            }
        } else {
            publish(&dir, "result.json", &result, false)?;
            if let Some(proof) = speaker_proof {
                if used_timed_words { proof.published(id); }
                proof.publish_replay(replay);
            }
        }
        if manifest.source.is_import() {
            // Once publication commits, ordinary retries observe the result. A crash before this cleanup is reconciled by discovery under the same lock.
            let _ = import_recovery::clear(&dir);
        }
        Ok(result)
    }

    fn stream_finalized(
        &self,
        take: &mut capture_store::Recovered,
        observe: &(dyn Fn(JobProgress) + Send + Sync),
        want_timing: bool,
        mut decode_window: impl FnMut(
            &[i16],
            bool,
            &(dyn Fn(local_asr::DecodeEvent) + Sync),
        ) -> io::Result<(String, Option<Vec<TimedWord>>)>,
    ) -> io::Result<Option<FinalStream>> {
        let summary = take.summary();
        let mut raw = String::new();
        let mut words = want_timing.then(Vec::new);
        let mut remaining_word_bytes = MAX_STREAM_WORD_BYTES;
        let last_progress = std::sync::atomic::AtomicU64::new(0);
        let used = final_stream::decode(take, || self.cancellation.check(), |pcm, frames| {
            let completed = frames.end;
            if pcm.iter().any(|&sample| sample != 0) {
                let window_observer = |event: local_asr::DecodeEvent| match event {
                    local_asr::DecodeEvent::Progress(sample) => {
                        if let Some(mapped) =
                            live_progress::map_stream_progress(sample, frames.clone(), summary.frames)
                        {
                            let previous = last_progress.fetch_max(mapped.completed, std::sync::atomic::Ordering::Relaxed);
                            if mapped.completed > previous {
                                observe(JobProgress::Decoder(mapped));
                            }
                        }
                    }
                    local_asr::DecodeEvent::Caption(_) => {}
                };
                let (text, timing) = decode_window(pcm, words.is_some(), &window_observer)?;
                observe(JobProgress::Caption(text.clone()));
                let joined = !raw.is_empty();
                let text = text.trim();
                if let Some(all) = &mut words {
                    // Valid timed pieces reconstruct exactly this text and its separator. Any missing, invalid, or over-budget window invalidates the optional sequence only.
                    let bytes = text.len() + usize::from(joined);
                    let window = timing.filter(|window| window.len() <= MAX_STREAM_WORDS - all.len() && bytes <= remaining_word_bytes)
                        .and_then(|window| final_stream::offset_words(window, text, frames.clone(), summary.format.sample_rate, joined));
                    match window {
                        Some(window) => {
                            remaining_word_bytes -= bytes;
                            all.extend(window);
                        }
                        None => words = None,
                    }
                }
                if joined { raw.push(' '); }
                raw.push_str(text);
            }
            if frames.end > last_progress.fetch_max(frames.end, std::sync::atomic::Ordering::Relaxed) {
                observe(JobProgress::Decoder(DecodeProgress { completed, total: summary.frames }));
            }
            Ok(())
        })?;
        Ok((used && !raw.is_empty()).then_some(FinalStream { text: raw, words }))
    }

    fn checked_replay(
        &self,
        take: &str,
        source: Option<SpeakerSource>,
        words: Option<Vec<TimedWord>>,
    ) -> ReplayEvidence {
        let Some(source) = source else { return ReplayEvidence::Unchecked; };
        // Check the journal and PCM part identities even if the decoder returned no word timing. A replacement must not become eligible for legacy labeling merely because timing was unavailable.
        match SpeakerSource::read(&self.root, take) {
            Ok(after) if after != source => ReplayEvidence::SourceChanged,
            Ok(_) => match words {
                Some(words) => ReplayEvidence::Timed(ReplayWords { source, words }),
                None => ReplayEvidence::Legacy(source),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => ReplayEvidence::SourceChanged,
            // An indeterminate check cannot authorize fast replay. The legacy path must reverify the original before decoding its export.
            Err(_) => ReplayEvidence::Legacy(source),
        }
    }

    /// Explicit, read-only recovery from the original journal. A timed-out History window is not permission to recreate its former text.
    pub fn recover_for_session(&self, id: &str, vocabulary: &Vocabulary, selection: &EngineSelection) -> io::Result<JobResult> {
        self.recover_session_audio(id, vocabulary, selection, SessionAudio::Journal)
    }

    pub fn recover_session_audio(&self, id: &str, vocabulary: &Vocabulary, selection: &EngineSelection, source: SessionAudio) -> io::Result<JobResult> {
        self.run_inner(id, vocabulary, None, Some((selection, source)), None, None)
    }

    /// Explicitly start a detached-from-capture worker. Retain the handle to receive its result or error; dropping a handle does not cancel a job.
    pub fn spawn(
        &self,
        id: &str,
        vocabulary: Vocabulary,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        self.spawn_inner(id, vocabulary, None, None, None)
    }

    pub fn spawn_with_retention(
        &self,
        id: &str,
        vocabulary: Vocabulary,
        policy: RetentionPolicy,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        policy.validate()?;
        self.spawn_inner(id, vocabulary, Some(policy), None, None)
    }

    /// Observe only actual decoder work in the final pass, never speculative or replayed live captions.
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
        self.spawn_inner(id, vocabulary, policy, Some(Box::new(observe)), None)
    }

    /// Stop-only observer. Existing retry and import observers keep their own progress contract.
    pub fn spawn_with_live_progress(
        &self,
        id: &str,
        vocabulary: Vocabulary,
        policy: Option<RetentionPolicy>,
        context: LiveSpeechContext,
        observe: impl Fn(SpeechPassEvent) + Send + Sync + 'static,
        caption: impl Fn(String) + Send + Sync + 'static,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        if let Some(policy) = policy {
            policy.validate()?;
        }
        let progress = move |event| {
            if let JobProgress::Caption(words) = event {
                caption(words);
            }
        };
        self.spawn_inner(id, vocabulary, policy, Some(Box::new(progress)), Some(LiveProgress::new(context, observe)))
    }

    fn spawn_inner(
        &self,
        id: &str,
        vocabulary: Vocabulary,
        policy: Option<RetentionPolicy>,
        progress: Option<Box<ProgressObserver>>,
        live_progress: Option<LiveProgress>,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        let store = self.clone();
        let id = id.to_owned();
        thread::Builder::new()
            .name("utterlane-transcription".into())
            .spawn(move || store.run_inner(&id, &vocabulary, policy, None, progress.as_deref(), live_progress.as_ref()))
    }

    /// Label a whole imported file from its accepted in-memory word clock. A stale or missing clock starts one fresh timed pass over the verified original; a text-off result remains in memory and never writes labels or timing to disk.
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
            return Err(invalid("Speaker labels were turned off or superseded before they started."));
        }
        if plain.raw.trim().is_empty() {
            return Err(invalid("Speaker labels require a non-empty accepted transcript."));
        }
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let original = manifest.import_reference().ok_or_else(|| invalid("Speaker labels require a verified file import."))?;
        let retained = self.result(id)?;
        if let Some(existing) = &retained
            && existing.raw != plain.raw
        {
            return Err(invalid("The retained transcript changed before speaker labeling."));
        }
        // Session-only labels have no durable annotation to serialize; skip the durable worker lock file as well.
        let _lock = retained.as_ref().map(|_| lock_worker(&dir, "speaker.lock")).transpose()?;
        let persist = retained.is_some();
        let (label_text, timing, fresh_raw) = match attempt.timing().filter(|timing| timing.binds(&plain.raw)) {
            Some(timing) => (plain.raw.clone(), timing, None),
            None => {
                let mut fresh = import_recovery::transcribe_fresh_timed(self, &manifest, &original)?;
                let timing = fresh
                    .timing
                    .take()
                    .ok_or_else(|| invalid("Fresh timed transcript has no complete word clock."))?;
                if persist && fresh.text != plain.raw {
                    return Err(invalid(
                        "Fresh timed transcription differs from the saved transcript; the plain transcript is unchanged.",
                    ));
                }
                let fresh_raw = (fresh.text != plain.raw).then_some(fresh.text.clone());
                (fresh.text, timing, fresh_raw)
            }
        };
        let mut segments = timing.label(&original, &label_text, speaker_model, &self.cancellation)?;
        if !segments.iter().any(|span| span.speaker.is_some()) {
            // No speaker evidence: leave the already accepted plain transcript as the visible result.
            return Ok(ImportSpeakerLabels { segments: Vec::new(), fresh_raw: None, persisted: persist });
        }
        for segment in &mut segments {
            segment.text = segment.text.trim().to_owned();
        }
        let receipt = SpeakerReceipt::from_segments(id, &segments);
        if receipt.restore(id, &label_text)? != segments {
            return Err(invalid("The timed speaker evidence does not match the transcript."));
        }
        if persist {
            let published = attempt
                .publish_import_labels(speaker_model, generation, || {
                    self.publish_speaker_segments(id, plain, &dir, receipt, segments.clone())
                })?
                .ok_or_else(|| invalid("Speaker labels were turned off or superseded before publication."))?;
            return Ok(ImportSpeakerLabels { segments: published, fresh_raw: None, persisted: true });
        }
        attempt
            .publish_import_labels(speaker_model, generation, || Ok(()))?
            .ok_or_else(|| invalid("Speaker labels were turned off or superseded before publication."))?;
        // With text retention off, neither labels nor the word clock are written to disk; they live only with the session result.
        Ok(ImportSpeakerLabels { segments, fresh_raw, persisted: false })
    }

    /// Read optional labels for this job's retained raw result, without scanning, repairing, or starting a worker. An error here does not invalidate the separately readable plain result.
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
                    // This annotation depends only on the declared choice and retained text, so recovery does not require an annotation write or the original audio.
                    self.check_plain(id, plain)?;
                    return single_speaker_segment(manifest.primary_timing.and_then(|timing| timing.duration()), plain)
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

    /// An explicit one-speaker take needs no speaker model or additional audio pass. Its label covers the verified primary source duration.
    pub fn run_single_speaker_labels(&self, id: &str, plain: &JobResult) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_worker(&dir, "speaker.lock")?;
        if let Some(existing) = self.speaker_labels(id, plain)? {
            return Ok(existing);
        }
        self.check_plain(id, plain)?;
        let job = self.get(id)?;
        let duration = job.recorded_duration.filter(|_| matches!(job.source, JobSource::Take(_)));
        let segments = vec![single_speaker_segment(duration, plain)?];
        let receipt = SpeakerReceipt::from_segments(id, &segments);
        self.publish_speaker_segments(id, plain, &dir, receipt, segments)
    }

    /// Finalize a take whose live Meeting labels were switched on or off during
    /// capture. Each bounded session contributes labels only for its own audio
    /// interval; intervals without a successful session remain unlabelled in
    /// the receipt. No full-take relabel or retroactive annotation is allowed.
    pub fn run_speaker_labels_segmented(
        &self,
        id: &str,
        plain: &JobResult,
        live: Vec<crate::live_speakers::LiveSpeakerResult>,
        live_progress: Option<std::sync::Arc<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_worker(&dir, "speaker.lock")?;
        if let Some(existing) = self.speaker_labels(id, plain)? {
            return Ok(existing);
        }
        self.check_plain(id, plain)?;
        let mut replay_words = None;
        let mut source_changed = false;
        for live in &live {
            match live.take_replay(id) {
                ReplayEvidence::Timed(replay) if !replay.words.is_empty() => {
                    replay_words = Some(replay.words);
                }
                ReplayEvidence::SourceChanged => source_changed = true,
                _ => {}
            }
        }
        if source_changed {
            for live in live {
                live.cancel();
            }
            return Err(changed_source());
        }
        let rate = serde_json::from_reader::<_, Manifest>(
            io::BufReader::new(regular_file(&dir.join("job.json"))?),
        )
        .ok()
        .and_then(|manifest| manifest.primary_timing)
        .map(|timing| timing.sample_rate)
        .filter(|rate| *rate > 0);
        let transcript = if let Some(words) = replay_words {
            // The final timed decode owns the clock when it exists. A missing
            // rate or divergent pieces leave the transcript unalignable so the
            // merge drops labels instead of substituting another clock.
            match rate {
                Some(rate) => words
                    .into_iter()
                    .map(|word| SegmentedSpeakerWord {
                        start_ms: u64::from(word.start_frame).saturating_mul(1000)
                            / u64::from(rate),
                        text: word.text,
                    })
                    .collect(),
                None => Vec::new(),
            }
        } else {
            live.iter()
                .map(LiveSpeakerResult::transcript_words)
                .find(|words| !words.is_empty())
                .unwrap_or_default()
                .into_iter()
                .map(|word| SegmentedSpeakerWord {
                    start_ms: word.start_ms,
                    text: word.text,
                })
                .collect()
        };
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
                // Speaker labeling is optional. A failed session contributes no
                // labels while successful sessions and the plain take survive.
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
        let segments = merge_segmented_speaker_spans(
            &plain.raw,
            sessions,
            duration_ms,
            &transcript,
        )?;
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

    /// Explicit background action, independent of the core transcription worker. Call after plain delivery, either for an opted-in Meeting or an explicit label/retry request. Surface thread errors as optional failures; do not retry from scan or startup.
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
        self.run_speaker_labels_with_live(id, speaker_model, plain, None)
    }

    /// Qualification only. Runs against the same published words without
    /// consulting or replacing the product's speaker annotations.
    #[cfg(feature = "speaker-cli-oracle")]
    pub fn run_legacy_speaker_oracle(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_worker(&dir, "speaker.lock")?;
        self.check_plain(id, plain)?;
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        let artifact = MODEL_CATALOG.iter().find(|model| model.kind == ModelKind::Speaker)
            .ok_or_else(|| invalid("No verified speaker model is available in the catalog."))?;
        let pinned = match &manifest.source {
            JobSource::Take(take) => Some((take, crate::live_speakers::SpeakerSource::read(&self.root, take)?)),
            JobSource::File(_) | JobSource::RecoveredTake(_) => None,
        };
        let result = self.cli_speaker_segments(id, &dir, &manifest, speaker_model, plain, artifact, pinned.as_ref().map(|(_, source)| source))?;
        if let Some((take, source)) = pinned {
            source.check(&self.root, take)?;
        }
        Ok(result)
    }

    pub fn run_speaker_labels_with_live(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
        live: Option<crate::live_speakers::LiveSpeakerResult>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.run_speaker_labels_with_live_progress(id, speaker_model, plain, live, None, None)
    }

    /// A controller can forward final-pass and live-drain progress to the finishing estimate
    /// without changing the transcript path.
    pub fn run_speaker_labels_with_live_progress(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
        live: Option<crate::live_speakers::LiveSpeakerResult>,
        progress: Option<std::sync::Arc<dyn Fn(u64, u64) + Send + Sync>>,
        live_progress: Option<std::sync::Arc<dyn Fn(u64, u64) + Send + Sync>>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        let artifact = MODEL_CATALOG
            .iter()
            .find(|model| model.kind == ModelKind::Speaker)
            .ok_or_else(|| invalid("No verified speaker model is available in the catalog."))?;
        self.label_with_artifact_progress(
            id,
            speaker_model,
            plain,
            artifact,
            live,
            false,
            progress.as_deref(),
            live_progress.as_deref(),
        )
    }

    #[cfg(test)]
    fn label_with_artifact(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
        artifact: &ModelArtifact,
        live: Option<crate::live_speakers::LiveSpeakerResult>,
        cli_oracle: bool,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.label_with_artifact_progress(id, speaker_model, plain, artifact, live, cli_oracle, None, None)
    }

    fn label_with_artifact_progress(
        &self,
        id: &str,
        speaker_model: &Path,
        plain: &JobResult,
        _artifact: &ModelArtifact,
        live: Option<crate::live_speakers::LiveSpeakerResult>,
        _cli_oracle: bool,
        progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
        live_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_worker(&dir, "speaker.lock")?;
        if let Some(existing) = self.speaker_labels(id, plain)? {
            return Ok(existing);
        }
        self.check_plain(id, plain)?;
        #[cfg(any(test, feature = "speaker-cli-oracle"))]
        let mut legacy_source = None;
        if let Some(live) = live {
            let timed = if live.owns_transcript(id) {
                Some(live.wait_observed(&self.cancellation, live_progress)?)
            } else {
                match live.take_replay(id) {
                    ReplayEvidence::Timed(replay) => {
                        let take = id.strip_prefix("take-").ok_or_else(|| invalid("The job does not own this audio source."))?;
                        Some(live.label_replay(&self.root, take, replay, &self.cancellation, progress)?)
                    }
                    ReplayEvidence::SourceChanged => {
                        live.cancel();
                        return Err(changed_source());
                    }
                    ReplayEvidence::Legacy(source) => {
                        live.cancel();
                        let take = id.strip_prefix("take-").ok_or_else(|| invalid("The job does not own this audio source."))?;
                        source.check(&self.root, take)?;
                        #[cfg(any(test, feature = "speaker-cli-oracle"))]
                        {
                            legacy_source = Some(source);
                        }
                        None
                    }
                    ReplayEvidence::Unchecked => {
                        live.cancel();
                        None
                    }
                }
            };
            if let Some(mut segments) = timed {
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
                return Err(invalid("The timed speaker evidence does not match the retained transcript."));
            }
        }
        let manifest: Manifest = serde_json::from_reader(regular_file(&dir.join("job.json"))?)?;
        if manifest.source.is_import()
            && let Some(timing) = retention::read_import_timing(&self.root, id, unix_now()?)?
        {
            if local_asr::speaker_stream::active_speaker_stream().is_none() {
                return Err(invalid("The streaming speaker worker is required for this import's verified word clock."));
            }
            let label = |original: &ImportReference| timing.label(original, &plain.raw, speaker_model, &self.cancellation);
            let mut segments = if let JobSource::RecoveredTake(take) = &manifest.source {
                self.with_relabel_audio(take, manifest.relabel_audio.as_ref(), &dir.join("speaker-work"), label)?
            } else {
                label(&manifest.import_reference().expect("file source"))?
            };
            if !segments.iter().any(|span| span.speaker.is_some()) {
                return Ok(Vec::new());
            }
            for segment in &mut segments {
                segment.text = segment.text.trim().to_owned();
            }
            let receipt = SpeakerReceipt::from_segments(id, &segments);
            if receipt.restore(id, &plain.raw)? != segments {
                return Err(invalid("The timed speaker evidence does not match the retained transcript."));
            }
            return self.publish_speaker_segments(id, plain, &dir, receipt, segments);
        }
        #[cfg(any(test, feature = "speaker-cli-oracle"))]
        if _cli_oracle {
            let segments = self.cli_speaker_segments(id, &dir, &manifest, speaker_model, plain, _artifact, legacy_source.as_ref())?;
            let receipt = SpeakerReceipt::from_segments(id, &segments);
            return self.publish_speaker_segments(id, plain, &dir, receipt, segments);
        }
        Err(invalid("Speaker labels require verified word timing from this result's speech decode."))
    }

    #[cfg(any(test, feature = "speaker-cli-oracle"))]
    fn cli_speaker_segments(
        &self,
        id: &str,
        dir: &Path,
        manifest: &Manifest,
        speaker_model: &Path,
        plain: &JobResult,
        artifact: &ModelArtifact,
        legacy_source: Option<&crate::live_speakers::SpeakerSource>,
    ) -> io::Result<Vec<SpeakerSegment>> {
        let work = dir.join("speaker-work");
        private_directory(&work)?;
        clear_speaker_scratch(&work)?;
        let pinned = PinnedSpeaker::open(speaker_model, artifact.bytes)?;
        self.cancellation.check()?;
        artifact
            .verify_file(&pinned.file)
            .map_err(io::Error::other)?;
        let model = &pinned.path;
        let engine = manifest.selection.engine(&self.cancellation)?;
        pinned.check_unchanged()?;
        let segments = match &manifest.source {
            JobSource::Take(take_id) if id.strip_prefix("take-") == Some(take_id) => {
                let mut recovered = Store::open(&self.root)?.recover(take_id)?;
                check_take_size(recovered.summary())?;
                let mut wav = speaker_temp(&work, ".wav")?;
                recovered.write_wav(wav.as_file_mut())?;
                drop(recovered);
                if let Some(source) = legacy_source {
                    source.check(&self.root, take_id)?;
                }
                let wav = wav.into_temp_path();
                let segments = engine.label_verified_wav_file(
                    File::open(&wav)?, model, &pinned.file, &plain.raw,
                ).map_err(io::Error::other);
                wav.close()?;
                segments?
            }
            JobSource::File(_) if id.starts_with("file-") => {
                manifest.import_reference().expect("file source").with_file(|mut file| {
                    if is_riff_wave(&mut file)? {
                        engine.label_verified_wav_file(file, model, &pinned.file, &plain.raw).map_err(io::Error::other)
                    } else {
                        engine.label_verified_media_file(file, model, &pinned.file, &plain.raw).map_err(io::Error::other)
                    }
                })?
            }
            _ => return Err(invalid("The job does not own this audio source.")),
        };
        pinned.check_unchanged()?;
        Ok(segments)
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
        // Text may have expired while inference ran. No new annotations may be published against an unavailable result.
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

    fn directory(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_job_id(id) {
            return Err(invalid("Invalid transcription job ID."));
        }
        let dir = self.jobs.join(id);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if is_link(&meta) || !meta.is_dir() => {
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

struct FinalStream {
    text: String,
    words: Option<Vec<TimedWord>>,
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

fn unix_now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|t| t.as_secs())
        .map_err(io::Error::other)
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

/// The caller owns the core worker lock and has successfully recognized the source. Preserve the damaged bytes and retire any previous speaker ranges before switching to different words.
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
    // Re-read the exact file about to be backed up. Even a replacement with matching timestamps and size must not overwrite a now-valid transcript.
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
        // serde_json maps truncated input to UnexpectedEof. Keep actual storage errors distinct from malformed payloads.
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

fn regular_file(path: &Path) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) || !meta.is_file() {
        return Err(invalid("Expected a regular private job file."));
    }
    File::open(path)
}

fn speaker_temp(dir: &Path, suffix: &str) -> io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new()
        .prefix("pass-")
        .rand_bytes(12)
        .suffix(suffix)
        .tempfile_in(dir)
}

/// Only the speaker lock owner may reclaim these random, job-private names after an abrupt process exit. Neither a core export nor an unrelated file is a cleanup target.
fn clear_speaker_scratch(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if is_link(&meta) || !meta.is_dir() {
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
            if !is_link(&meta) && meta.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

/// Keep pathname-based native inference tied to the verified bytes. Windows share modes prevent replacement or writes while the engine reopens the path; elsewhere use a bounded, private snapshot rather than trusting advisory locking by an external file's writer.
pub(crate) struct PinnedSpeaker {
    pub(crate) path: PathBuf,
    pub(crate) file: File,
    version: ImportVersion,
}

impl PinnedSpeaker {
    pub(crate) fn open(path: &Path, limit: u64) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(invalid("Select an absolute local file."));
        }
        let path = checked_path(path)?;
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(invalid("Select a regular local file."));
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1); // FILE_SHARE_READ only.
        }
        let file = options.open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > limit {
            return Err(invalid("Input exceeds the speaker pass file limit."));
        }
        let version = ImportVersion::from_metadata(&meta)?;
        Ok(Self { path, file, version })
    }

    // On Unix a reader cannot deny writes. Keep the verified file open and reject results if the file or the name changed instead of staging a second model.
    pub(crate) fn check_unchanged(&self) -> io::Result<()> {
        if ImportVersion::from_metadata(&self.file.metadata()?)? != self.version
            || ImportVersion::from_metadata(&fs::symlink_metadata(&self.path)?)? != self.version
        {
            return Err(invalid("The speaker model changed during processing. Choose it again."));
        }
        Ok(())
    }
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

pub(crate) fn valid_job_id(id: &str) -> bool {
    (id.starts_with("take-") || id.starts_with("file-"))
        && (6..=105).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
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
    if !meta.is_dir() || is_link(&meta) {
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
        Ok(meta) if is_link(&meta) || !meta.is_file() => {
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

pub fn run_command(
    root: &Path,
    settings: &Settings,
    command: &str,
    args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(command, "transcribe" | "import") && !settings.keep_history {
        // Never create a job namespace for a new or legacy history-off command. Only the original, verifiable audio-only take can authorize this explicit recovery.
        let audio_only_recovery = match (command, args) {
            ("transcribe", [id]) => {
                crate::recording::capture_consent::read(root, id)?
                    .is_some_and(|policy| policy.text.is_none() && policy.audio.is_some())
                    && crate::recording::inspect(root, id)?.can_export()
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
            // Resuming a previously enqueued take uses its durable selection, even when current settings are unavailable.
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
                    // Pending legacy jobs have no snapshot. The same managed retry path consults their capture receipt or permits neither asset.
                    retry_policy = Some(settings.retention_policy());
                    pending.push(current_selection_for_retry(&jobs, job, settings)?);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // A prepared Notes command consumes the finished text in a separate process. Do not silently complete that job with text available only on this invocation's stdout.
                    if !keep_legacy_text
                        && crate::notes::has_plan(root, id)?
                        && crate::recording::capture_consent::read(root, id)?.is_none()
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
                    Some(job) if job.import_cancelled => Err(invalid("This import was cancelled. Use Retry on the job in the workspace.")),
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
    // The explicit CLI command is itself the foreground worker. GUI callers use spawn or their own background queue.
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

fn current_selection_for_retry(jobs: &JobStore, job: Job, settings: &Settings) -> io::Result<Job> {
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
