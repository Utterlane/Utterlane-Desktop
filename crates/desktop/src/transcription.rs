//! Utterlane Mobile's standard streaming transcription pipeline, ported to Rust.
//!
//! Source of truth (Mobile commit `93c4bfacc2a060790a1263ff64ac6984ec6538b2`, 2026-12-22):
//! `app/src/main/java/io/github/lrq3000/utterlane/asr/AudioSegmenter.kt`,
//! `SeamReconciler.kt`, `TranscriptionSession.kt`, `RecognitionBackend.kt`,
//! `RecognitionCallQueue.kt`, `RecognitionSessionPreparation.kt`,
//! `RecognitionProgressReporter.kt` and `RecordingPipeline.kt`.
//!
//! This module holds the bounded-window streaming core only. Desktop's durable
//! job/import surfaces live beside it in this module tree; none of the retired
//! Desktop final-decode, receipt, remainder-repair or finishing-estimate paths
//! are part of this pipeline.

pub mod backend;
pub mod corrections;
pub mod imports;
pub mod jobs;
pub mod queue;
pub mod relabel;
pub mod seam;
pub mod segmenter;
pub mod session;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use crate::settings::DecodeResources;
use local_asr::{Cancellation, CrispAsr};
use std::{
    fs,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Checked local engine and model selection with immutable language/resource settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineSelection {
    pub executable: PathBuf,
    pub model: PathBuf,
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "DecodeResources::automatic")]
    pub resources: DecodeResources,
}

impl EngineSelection {
    pub(crate) fn engine(&self, cancellation: &Cancellation) -> io::Result<CrispAsr> {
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

pub use backend::{
    decode_plain_window, decode_window, RecognitionBackend, WindowDecode, WindowResult,
};
pub use corrections::StreamingCorrections;
pub use imports::{ImportAttempt, ImportAudioProgress};
pub use jobs::{
    Discovery, ImportReference, ImportSpeakerLabels, Job, JobListing, JobProgress, JobSource,
    JobStatus, JobStore, PlaybackTrack, SessionAudio, discover, discover_imports,
    import_queue_eta, import_queue_eta_at, run_command,
};
#[cfg(feature = "controller-test-fixtures")]
pub use jobs::write_pending_import_fixture;
pub use queue::{CallQueue, RecognitionSessionPreparation, TurnCancel};
pub use relabel::SpeakerIntent;
pub use seam::SeamReconciler;
pub use segmenter::{
    AudioSegmenter, AudioWindow, StreamingOptions, WindowText, Word, DEFAULT_SAMPLE_RATE,
};
pub use session::{CommittedSegment, TranscriptionSession};

/// Immutable result of one transcription job, retained in History.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobResult {
    pub raw: String,
    pub corrected: String,
    pub recovery_warning: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub(crate) enum ImportClock {
    Codec,
    Wav { rate: u32 },
}

impl ImportClock {
    fn rate(self) -> u32 {
        match self {
            Self::Codec => local_asr::media::PLAYBACK_PCM_RATE,
            Self::Wav { rate } => rate,
        }
    }
}

pub(crate) type StoredWord = (u32, Option<u32>, String);

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ImportTiming {
    pub(crate) clock: ImportClock,
    pub(crate) frames: u64,
    pub(crate) pcm_sha256: [u8; 32],
    pub(crate) words: Vec<StoredWord>,
}

impl ImportTiming {
    pub(crate) fn rate(&self) -> u32 {
        self.clock.rate()
    }

    pub(crate) fn frames(&self) -> u64 {
        self.frames
    }
}

/// Identity of one file version: size, modification time and platform file identity.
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
    pub(crate) fn from_metadata(meta: &fs::Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        let nanos = |time: SystemTime| match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos() as i128,
            Err(error) => -(error.duration().as_nanos() as i128),
        };
        Ok(Self {
            len: meta.len(),
            modified_ns: nanos(meta.modified()?),
            #[cfg(unix)]
            inode: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            created: meta.creation_time(),
            #[cfg(windows)]
            file_id: None,
        })
    }

    pub(crate) fn imported(file: &fs::File) -> io::Result<Self> {
        let version = Self::from_metadata(&file.metadata()?)?;
        #[cfg(windows)]
        let version = Self {
            file_id: Some(crate::recording::tracks::release::windows_file_id(file)?),
            ..version
        };
        Ok(version)
    }
}

/// Keep pathname-based native inference tied to verified bytes. Windows share
/// modes prevent replacement while the engine reopens the path; elsewhere keep
/// the verified file open and reject results if the file or name changed.
pub(crate) struct PinnedSpeaker {
    pub(crate) path: PathBuf,
    pub(crate) file: fs::File,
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
        let mut options = fs::File::options();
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
        Ok(Self {
            path,
            file,
            version,
        })
    }

    pub(crate) fn check_unchanged(&self) -> io::Result<()> {
        if ImportVersion::from_metadata(&self.file.metadata()?)? != self.version
            || ImportVersion::from_metadata(&fs::symlink_metadata(&self.path)?)? != self.version
        {
            return Err(invalid(
                "The speaker model changed during processing. Choose it again.",
            ));
        }
        Ok(())
    }
}

pub(crate) fn valid_job_id(id: &str) -> bool {
    (id.starts_with("take-") || id.starts_with("file-"))
        && (6..=105).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

pub(crate) fn checked_path_for_import(path: &Path) -> io::Result<PathBuf> {
    checked_path(path)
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

/// True for symbolic links and Windows junctions. Shared with Notes path checks.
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

