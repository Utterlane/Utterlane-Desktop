//! Independent History assets for managed transcription jobs. The private, versioned directory and any receipt-owned annotation are writable here. A content-free receipt survives text expiry and deletion, so a completed job never becomes pending again. Callers hold the normal AppData instance lock and run disk work off the UI thread.

use crate::transcription::JobResult;
pub mod compressed;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const TEXT_TOMBSTONE: &str = "text-expired";
const IMPORT_TIMING: &str = "import-timing.json";
const IMPORT_TIMING_PART: &str = "import-timing.part";
// Empty markers are ordinary expiry. Older readers use only the marker's presence.
const EXPLICIT_TEXT_DELETION: &[u8] = b"deleted";

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub enum RetentionWindow {
    #[default]
    OneHour,
    SixHours,
    OneDay,
    SevenDays,
    ThirtyDays,
    NinetyDays,
    Forever,
}

impl RetentionWindow {
    pub fn seconds(self) -> Option<u64> {
        let hours = match self {
            Self::OneHour => 1,
            Self::SixHours => 6,
            Self::OneDay => 24,
            Self::SevenDays => 168,
            Self::ThirtyDays => 720,
            Self::NinetyDays => 2160,
            Self::Forever => return None,
        };
        Some(hours * 3600)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum AudioFormat {
    Wav,
    #[default]
    M4aAacLc,
}

/// Missing audio_format in existing receipts and capture consent means WAV.
pub(crate) fn legacy_wav() -> AudioFormat {
    AudioFormat::Wav
}

impl AudioFormat {
    fn is_wav(&self) -> bool {
        *self == Self::Wav
    }

    pub fn extension(self) -> &'static str {
        match self { Self::Wav => "wav", Self::M4aAacLc => "m4a" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionPolicy {
    pub text: Option<RetentionWindow>,
    pub audio: Option<RetentionWindow>,
    #[serde(default = "legacy_wav", skip_serializing_if = "AudioFormat::is_wav")]
    pub audio_format: AudioFormat,
    pub import_max_seconds: Option<f64>,
    /// Decimal MB, including the file header; None means unlimited and zero is a real cap.
    pub import_max_mb: Option<f64>,
}

impl RetentionPolicy {
    /// Import preferences control only the lifetime of the text. Leave already-published receipts and their independently owned legacy tracks alone.
    pub(crate) fn for_import(self) -> Self {
        Self {
            audio: None,
            audio_format: AudioFormat::Wav,
            import_max_seconds: None,
            import_max_mb: None,
            ..self
        }
    }

    /// Intersect a pending job's snapshot with subsequent settings; a more permissive setting cannot grant retention retroactively.
    pub fn restrict(&mut self, next: Self) {
        fn cap(a: Option<f64>, b: Option<f64>) -> Option<f64> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a.min(b)),
                _ => a.or(b),
            }
        }
        self.text = self.text.min(next.text);
        self.audio = self.audio.min(next.audio);
        self.import_max_seconds = cap(self.import_max_seconds, next.import_max_seconds);
        self.import_max_mb = cap(self.import_max_mb, next.import_max_mb);
    }

    pub(crate) fn validate(self) -> io::Result<()> {
        if [self.import_max_mb, self.import_max_seconds]
            .into_iter()
            .flatten()
            .any(|cap| !cap.is_finite() || cap < 0.0)
        {
            return Err(invalid(
                "Import limits must be finite, nonnegative numbers.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum ArchiveOutcome {
    Stored,
    AlreadyStored,
    NotRetained,
    DurationLimit,
    SizeLimit,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct RetainedStatus {
    pub completed: bool,
    pub has_text: bool,
    pub audio_tracks: Vec<u16>,
    /// True when an `audio-expired` marker already authorizes removing leftover receipt-owned audio files.
    pub audio_cleanup_pending: bool,
    /// True only while a retained transcript is explicitly pinned against expiry.
    pub text_pinned: bool,
    /// True only while a retained audio track is explicitly pinned against expiry.
    pub audio_pinned: bool,
    /// Earliest future policy deadline in Unix seconds, including optional audio still being archived.
    pub next_expiry: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u8,
    id: String,
    published: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_published: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    awaiting_text: bool,
    policy: RetentionPolicy,
    /// An older sidecar already present at first publication is never adopted.
    #[serde(default)]
    manage_speaker_labels: bool,
    /// Manual history pins keep an asset indefinitely until explicitly unpinned or deleted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    text_pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    audio_pinned: bool,
    /// Start of a fresh countdown after unpinning. Existing receipts without these fields start at publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text_unpinned_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_unpinned_at: Option<u64>,
}

impl Receipt {
    fn audio_deadline(&self) -> Option<u64> {
        if self.audio_pinned {
            return None;
        }
        let start = self
            .audio_unpinned_at
            .unwrap_or_else(|| self.audio_published.unwrap_or(self.published));
        Some(start.saturating_add(self.policy.audio?.seconds()?))
    }

    fn text_deadline(&self, window: Option<RetentionWindow>) -> Option<u64> {
        if self.text_pinned {
            return None;
        }
        window?.seconds().map(|seconds| {
            self.text_unpinned_at
                .unwrap_or(self.published)
                .saturating_add(seconds)
        })
    }

    /// A pinned transcript remains available regardless of its original countdown.
    fn text_available(&self, window: Option<RetentionWindow>, now: u64) -> bool {
        window.is_some()
            && (self.text_pinned || self.text_deadline(window).is_none_or(|end| now < end))
    }

    fn has_text(&self, dir: &Path, now: u64) -> io::Result<bool> {
        Ok(self.text_available(self.policy.text, now)
            && !exists(&dir.join(TEXT_TOMBSTONE), false)?
            && exists(&dir.join("text.json"), false)?)
    }

    fn allows_audio(&self, dir: &Path, now: u64) -> io::Result<bool> {
        Ok(self.policy.audio.is_some()
            && self.audio_deadline().is_none_or(|end| now < end)
            && !exists(&dir.join("audio-expired"), false)?)
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Fail closed on links (including Windows junctions), directories in file slots and other unexpected objects. A broken link is not an absent entry.
fn exists(path: &Path, directory: bool) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid("Linked retention paths are not supported."));
        }
    }
    if meta.is_symlink() || (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(invalid("Unexpected retention path type."));
    }
    Ok(true)
}

pub(crate) fn managed_dir(root: &Path, id: &str) -> io::Result<PathBuf> {
    if !(6..=105).contains(&id.len())
        || !(id.starts_with("file-") || id.starts_with("take-"))
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(invalid("Invalid transcription job ID."));
    }
    let jobs = root.join("transcription-jobs");
    let job = jobs.join(id);
    for dir in [root, jobs.as_path(), job.as_path()] {
        if !exists(dir, true)? {
            return Err(io::ErrorKind::NotFound.into());
        }
    }
    Ok(job.join("retention-v1"))
}

fn read_receipt(dir: &Path, id: &str) -> io::Result<Option<Receipt>> {
    if !exists(dir, true)? {
        return Ok(None);
    }
    let path = dir.join("receipt.json");
    if !exists(&path, false)? {
        return Err(invalid("Retention directory has no ownership receipt."));
    }
    let file = File::open(path)?;
    if file.metadata()?.len() > 4096 {
        return Err(invalid("Invalid retention receipt size."));
    }
    let receipt: Receipt = serde_json::from_reader(file)?;
    if receipt.version != 1 || receipt.id != id {
        return Err(invalid("Unrecognized retention receipt."));
    }
    receipt.policy.validate()?;
    Ok(Some(receipt))
}

fn completed_receipt(dir: &Path, id: &str) -> io::Result<Option<Receipt>> {
    // Read the marker first. Once present the policy is immutable, even if an earlier attempt crashed and its consent was narrowed on retry.
    if !exists(dir, true)? || !exists(&dir.join("completed"), false)? {
        return Ok(None);
    }
    read_receipt(dir, id)
}

fn sync_dir(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}

fn new_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn initialize(dir: &Path, id: &str, policy: RetentionPolicy, now: u64, audio_first: bool) -> io::Result<Receipt> {
    let job = dir.parent().unwrap();
    if exists(&job.join("result.json"), false)? {
        return Err(invalid(
            "A legacy result already exists; it cannot be adopted for expiry.",
        ));
    }
    if let Some(receipt) = read_receipt(dir, id)? {
        return Ok(receipt);
    }
    let manage_speaker_labels = match fs::symlink_metadata(job.join("speaker-labels.json")) {
        Ok(_) => false,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => return Err(e),
    };
    let receipt = Receipt {
        version: 1,
        id: id.into(),
        published: now,
        audio_published: audio_first.then_some(now),
        awaiting_text: audio_first,
        policy,
        manage_speaker_labels,
        text_pinned: false,
        audio_pinned: false,
        text_unpinned_at: None,
        audio_unpinned_at: None,
    };
    install_receipt(dir, receipt, false)
}

fn install_receipt(dir: &Path, receipt: Receipt, legacy_deletion: bool) -> io::Result<Receipt> {
    let job = dir.parent().unwrap();
    // Atomically claim the namespace before any transcript or audio is written. An interruption here can strand metadata but no user content.
    let staging = tempfile::tempdir_in(job)?;
    let metadata = new_file(&staging.path().join("receipt.json"))?;
    serde_json::to_writer(&metadata, &receipt)?;
    metadata.sync_all()?;
    drop(metadata);
    new_file(&staging.path().join("text.lock"))?.sync_all()?;
    new_file(&staging.path().join("audio.lock"))?.sync_all()?;
    if legacy_deletion {
        // The entire barrier must appear in one rename; a receipt without completion would make a legacy job look pending after a crash.
        new_file(&staging.path().join("completed"))?.sync_all()?;
        let mut tombstone = new_file(&staging.path().join(TEXT_TOMBSTONE))?;
        tombstone.write_all(EXPLICIT_TEXT_DELETION)?;
        tombstone.sync_all()?;
    }
    sync_dir(staging.path())?;
    match fs::rename(staging.path(), dir) {
        Ok(()) => {
            // The directory now has its published name. Disarm tempfile's cleanup of the old path.
            let _ = staging.keep();
            sync_dir(job)?;
            Ok(receipt)
        }
        Err(error) => read_receipt(dir, &receipt.id)?.ok_or(error),
    }
}

/// Publish only a content-free deletion barrier for a verified legacy result. JobStore must hold the job worker lock, verify `result.json`, and own any subsequent legacy unlink.
pub(crate) fn prepare_legacy_transcript_deletion(
    root: &Path,
    id: &str,
    now: u64,
) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    let job = dir.parent().unwrap();
    if !exists(&job.join("result.json"), false)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    if !exists(&dir, true)? {
        let receipt = Receipt {
            version: 1,
            id: id.into(),
            published: now,
            audio_published: None,
            awaiting_text: false,
            policy: RetentionPolicy {
                text: None,
                audio: None,
                audio_format: AudioFormat::Wav,
                import_max_seconds: None,
                import_max_mb: None,
            },
            manage_speaker_labels: false,
            text_pinned: false,
            audio_pinned: false,
            text_unpinned_at: None,
            audio_unpinned_at: None,
        };
        install_receipt(&dir, receipt, true)?;
    }
    let receipt =
        completed_receipt(&dir, id)?.ok_or_else(|| invalid("Missing legacy deletion receipt."))?;
    if receipt.policy.text.is_some()
        || receipt.policy.audio.is_some()
        || receipt.manage_speaker_labels
        || !has_explicit_text_tombstone(&dir)?
    {
        return Err(invalid("Cannot replace an existing retention receipt."));
    }
    // Retry a directory sync if the first installation renamed the receipt but did not make it durable.
    sync_dir(job)
}

/// A live encoder can finish without a configured recognizer. Claim only the capture's original grant. A future speech job uses the same private namespace.
pub fn begin_compressed_audio(root: &Path, take: &str, now: u64) -> io::Result<()> {
    let policy = crate::recording::capture_consent::read(root, take)?.ok_or_else(|| invalid("Missing live audio consent."))?;
    if policy.audio.is_none() || policy.audio_format != AudioFormat::M4aAacLc {
        return Err(invalid("This capture did not opt in to compressed audio."));
    }
    let id = format!("take-{take}");
    let parent = root.join("transcription-jobs");
    for directory in [&parent, &parent.join(&id)] {
        if !exists(directory,true)? {
            match fs::create_dir(directory) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && exists(directory,true)? => (),
                result => result?,
            }
            sync_dir(directory.parent().unwrap())?;
        }
    }
    initialize(&managed_dir(root,&id)?,&id,policy,now,true)?;
    Ok(())
}

/// Audio-only entries without a speech job also need expiry and a place in History after restart.
pub fn independent_audio_jobs(root: &Path) -> io::Result<Vec<String>> {
    let mut jobs = Vec::new();
    let parent = root.join("transcription-jobs");
    if !exists(&parent,true)? { return Ok(jobs); }
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name.to_str().filter(|s| s.starts_with("take-"))
            && let Ok(dir) = managed_dir(root,id)
            && let Ok(Some(r)) = read_receipt(&dir,id)
            && r.audio_published.is_some() {
            jobs.push(id.to_owned());
        }
    }
    Ok(jobs)
}

fn writer(dir: &Path, name: &str) -> io::Result<File> {
    let path = dir.join(name);
    if !exists(&path, false)? {
        return Err(invalid("Missing retention lock."));
    }
    let lock = OpenOptions::new().read(true).write(true).open(path)?;
    lock.lock()?;
    Ok(lock)
}

pub(crate) fn lock_audio(root: &Path, id: &str) -> io::Result<File> {
    writer(&managed_dir(root, id)?, "audio.lock")
}

fn remove_regular(path: &Path) -> io::Result<()> {
    if exists(path, false)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Deterministic partial names let expiry or retry account for a process killed mid-write. Never truncate an existing file, even a hard link.
fn payload(
    dir: &Path,
    partial: &str,
    destination: &Path,
    write: impl FnOnce(&mut File) -> io::Result<ArchiveOutcome>,
) -> io::Result<ArchiveOutcome> {
    if exists(destination, false)? {
        return Ok(ArchiveOutcome::AlreadyStored);
    }
    let partial = dir.join(partial);
    remove_regular(&partial)?;
    let mut file = new_file(&partial)?;
    let outcome = write(&mut file);
    if matches!(outcome, Ok(ArchiveOutcome::Stored)) {
        file.sync_all()?;
        drop(file);
        fs::rename(partial, destination)?;
        sync_dir(dir)?;
        if destination.parent() != Some(dir) {
            sync_dir(destination.parent().unwrap())?;
        }
    } else {
        drop(file);
        remove_regular(&partial)?;
    }
    outcome
}

fn mark(dir: &Path, name: &str) -> io::Result<()> {
    let path = dir.join(name);
    if !exists(&path, false)? {
        new_file(&path)?.sync_all()?;
    }
    // A previous attempt may have created the marker but failed to sync its directory.
    sync_dir(dir)
}

fn has_explicit_text_tombstone(dir: &Path) -> io::Result<bool> {
    let path = dir.join(TEXT_TOMBSTONE);
    if !exists(&path, false)? {
        return Ok(false);
    }
    let mut reason = Vec::new();
    File::open(path)?
        .take(EXPLICIT_TEXT_DELETION.len() as u64 + 1)
        .read_to_end(&mut reason)?;
    match reason.as_slice() {
        [] => Ok(false),
        EXPLICIT_TEXT_DELETION => Ok(true),
        _ => Err(invalid("Unrecognized text tombstone.")),
    }
}

fn mark_explicit_text_deletion(dir: &Path) -> io::Result<()> {
    if !has_explicit_text_tombstone(dir)? {
        // Atomically upgrade an existing expiry marker without reopening the text visibility window.
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        staged.write_all(EXPLICIT_TEXT_DELETION)?;
        staged.as_file().sync_all()?;
        staged.persist(dir.join(TEXT_TOMBSTONE))?;
    }
    sync_dir(dir)
}

/// Publish a new managed result instead of writing legacy `result.json`. Retries reuse the first policy/deadlines and never recreate a completed transcript. `now` is wall-clock Unix seconds throughout this module.
pub fn publish_result(
    root: &Path,
    id: &str,
    policy: RetentionPolicy,
    now: u64,
    result: &JobResult,
) -> io::Result<()> {
    publish_result_with_status(root, id, policy, now, result).map(|_| ())
}

/// True only if this invocation published new, retained text bytes.
pub(crate) fn publish_result_with_status(
    root: &Path,
    id: &str,
    policy: RetentionPolicy,
    now: u64,
    result: &JobResult,
) -> io::Result<bool> {
    let dir = managed_dir(root, id)?;
    policy.validate()?;
    let policy = if id.starts_with("file-") { policy.for_import() } else { policy };
    initialize(&dir, id, policy, now, false)?;
    // Complete-receipt writers always take text.lock before audio.lock. Holding both for the whole read-modify-write prevents a concurrent pin or completion update from being discarded by another full receipt.json replacement.
    let _guard = writer(&dir, "text.lock")?;
    let _audio_guard = writer(&dir, "audio.lock")?;
    if exists(&dir.join("completed"), false)? {
        return Ok(false);
    }
    let mut receipt =
        read_receipt(&dir, id)?.ok_or_else(|| invalid("Missing retention receipt."))?;
    let old = receipt.policy;
    let first_text = receipt.awaiting_text;
    if first_text {
        receipt.published = now;
        receipt.awaiting_text = false;
    }
    receipt.policy.restrict(policy);
    if old.audio != receipt.policy.audio
        && !receipt.allows_audio(&dir, now)?
    {
        expire_audio(&dir, receipt.policy.audio_format)?;
    }
    let keep_text = receipt.text_available(receipt.policy.text, now)
        && !exists(&dir.join(TEXT_TOMBSTONE), false)?
        && !result.corrected.trim().is_empty();
    if !keep_text {
        // A retry may disable text after a crash just before completion. First remove and sync the old content, then durably narrow its policy.
        remove_regular(&dir.join("text.part"))?;
        remove_regular(&dir.join("text.json"))?;
        sync_dir(&dir)?;
    }
    if old != receipt.policy || first_text {
        let file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(file.as_file(), &receipt)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("receipt.json"))?;
        sync_dir(&dir)?;
    }
    let publish = if keep_text {
        payload(&dir, "text.part", &dir.join("text.json"), |file| {
            serde_json::to_writer(file, result)?;
            Ok(ArchiveOutcome::Stored)
        })? == ArchiveOutcome::Stored
    } else {
        false
    };
    if receipt.policy.text.is_none()
        && let Some(take) = id.strip_prefix("take-").filter(|take| take.starts_with("notes-"))
    {
        // The authorized Notes copy is independent of History. Preserve the immediate result even if the private Notes directory itself is inaccessible.
        let _ = crate::notes::stage_for_delivery(root, take, &result.corrected);
    }
    mark(&dir, "completed")?;
    Ok(publish)
}

fn track_name(track: u16) -> String {
    format!("track-{track}.wav")
}

fn track_entries(dir: &Path, format: AudioFormat) -> io::Result<Vec<(u16, String)>> {
    let mut tracks = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(index) = name
            .strip_prefix("track-")
            .and_then(|s| s.split_once('.').map(|(ordinal, _)| ordinal))
            .and_then(|s| s.parse::<u16>().ok())
            && (name == track_name(index) || (format == AudioFormat::M4aAacLc && (name == format!("track-{index}.m4a") || name == format!("track-{index}.aac.json"))))
            && exists(&entry.path(), false)?
        {
            tracks.push((index, name.to_owned()));
        }
    }
    tracks.sort_unstable();
    Ok(tracks)
}

fn tracks(dir: &Path, format: AudioFormat) -> io::Result<Vec<u16>> {
    let mut tracks = Vec::new();
    for (index, name) in track_entries(dir,format)? {
        if name == track_name(index) || (name.ends_with(".m4a") && exists(&dir.join(format!("track-{index}.aac.json")), false)?) {
            tracks.push(index);
        }
    }
    tracks.dedup();
    Ok(tracks)
}

/// The `audio-expired` marker authorizes cleanup even when a later pin or receipt narrowing would otherwise hide or skip the remaining audio files. Only actual leftovers count.
fn pending_audio_cleanup(dir: &Path, format: AudioFormat) -> io::Result<bool> {
    if !exists(&dir.join("audio-expired"), false)? {
        return Ok(false);
    }
    Ok(exists(&dir.join("audio.part"), false)?
        || (format == AudioFormat::M4aAacLc && exists(&dir.join("descriptor.part"), false)?)
        || !track_entries(dir, format)?.is_empty())
}

/// Additional receipt evidence for recovery without changing the public asset status returned by `status`.
#[cfg(feature = "workspace-ui")]
#[derive(Debug, Default, Eq, PartialEq)]
pub struct RecoveryStatus {
    pub assets: RetainedStatus,
    /// Set only by an explicit text-off receipt, never by a missing or expired payload.
    pub text_was_disabled: bool,
}

#[cfg(feature = "workspace-ui")]
impl std::ops::Deref for RecoveryStatus {
    type Target = RetainedStatus;
    fn deref(&self) -> &RetainedStatus { &self.assets }
}

#[cfg(feature = "workspace-ui")]
impl RecoveryStatus {
    pub fn can_retry_archived_take(&self) -> bool {
        self.completed && self.text_was_disabled && self.audio_tracks.contains(&0)
    }
}

pub fn status(root: &Path, id: &str, now: u64) -> io::Result<Option<RetainedStatus>> {
    Ok(status_with_consent(root, id, now)?.map(|(assets, _)| assets))
}

#[cfg(feature = "workspace-ui")]
pub fn recovery_status(root: &Path, id: &str, now: u64) -> io::Result<Option<RecoveryStatus>> {
    Ok(status_with_consent(root, id, now)?.map(|(assets, text_was_disabled)| RecoveryStatus { assets, text_was_disabled }))
}

/// Return live assets and whether the receipt explicitly disabled text; expiry alone does not establish consent.
pub fn status_with_consent(root: &Path, id: &str, now: u64) -> io::Result<Option<(RetainedStatus, bool)>> {
    let dir = managed_dir(root, id)?;
    if !exists(&dir, true)? {
        return Ok(None);
    }
    let completed = exists(&dir.join("completed"), false)?;
    let r = read_receipt(&dir, id)?.ok_or_else(|| invalid("Missing retention receipt."))?;
    let has_text = completed && r.has_text(&dir, now)?;
    let audio_tracks = if (completed || r.audio_published.is_some()) && r.allows_audio(&dir, now)? {
        tracks(&dir, r.policy.audio_format)?
    } else {
        vec![]
    };
    let audio_cleanup_pending = pending_audio_cleanup(&dir, r.policy.audio_format)?;
    let audio_pinned = !audio_tracks.is_empty() && r.audio_pinned;
    let assets = RetainedStatus {
        completed,
        has_text,
        text_pinned: has_text && r.text_pinned,
        audio_tracks,
        audio_cleanup_pending,
        audio_pinned,
        next_expiry: [
            (!r.awaiting_text).then(|| r.text_deadline(r.policy.text)).flatten(),
            r.audio_deadline(),
        ]
            .into_iter()
            .flatten()
            .filter(|end| *end > now)
            .min(),
    };
    Ok(Some((assets, r.policy.text.is_none())))
}

pub fn read_text(root: &Path, id: &str, now: u64) -> io::Result<Option<JobResult>> {
    retained_text_file(root, id, now)?
        .map(|file| serde_json::from_reader(io::BufReader::new(file)).map_err(io::Error::from))
        .transpose()
}

fn retained_text_file(root: &Path, id: &str, now: u64) -> io::Result<Option<File>> {
    let dir = managed_dir(root, id)?;
    let Some(r) = completed_receipt(&dir, id)? else {
        return Ok(None);
    };
    let path = dir.join("text.json");
    if !r.has_text(&dir, now)? {
        return Ok(None);
    }
    Ok(Some(File::open(path)?))
}

pub(crate) fn publish_import_timing(
    root: &Path, id: &str, now: u64, timing: &crate::transcription::ImportTiming,
) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    let _guard = writer(&dir, "text.lock")?;
    if retained_text_file(root, id, now)?.is_some() {
        payload(&dir, IMPORT_TIMING_PART, &dir.join(IMPORT_TIMING), |file| {
            serde_json::to_writer(file, timing)?;
            Ok(ArchiveOutcome::Stored)
        })?;
    }
    Ok(())
}

pub(crate) fn read_import_timing(
    root: &Path, id: &str, now: u64,
) -> io::Result<Option<crate::transcription::ImportTiming>> {
    let dir = managed_dir(root, id)?;
    if retained_text_file(root, id, now)?.is_none() {
        return Ok(None);
    }
    let path = dir.join(IMPORT_TIMING);
    if !exists(&path, false)? {
        return Ok(None);
    }
    const LIMIT: u64 = 8 * 1024 * 1024;
    let file = File::open(path)?;
    if file.metadata()?.len() > LIMIT {
        return Err(invalid("Import timing exceeds its storage limit."));
    }
    Ok(Some(serde_json::from_reader(io::BufReader::new(file.take(LIMIT)))?))
}

pub fn open_audio(root: &Path, id: &str, track: u16, now: u64) -> io::Result<Option<File>> {
    Ok(open_asset(root,id,track,now)?.map(|(_, file)| file))
}

pub fn open_asset(root: &Path, id: &str, track: u16, now: u64) -> io::Result<Option<(AudioFormat, File)>> {
    Ok(verified_asset(root, id, track, now)?.map(|(format, file, _)| (format, file)))
}

pub fn asset_format(root: &Path, id: &str, track: u16, now: u64) -> io::Result<Option<AudioFormat>> {
    Ok(open_asset_candidate(root, id, track, now)?.map(|(format, _, _)| format))
}

/// Open the retained bytes for playback. Verified AAC timing also enables indexed seeks for archives predating the playback manifest.
pub fn open_playback_asset(
    root: &Path, id: &str, track: u16, now: u64, cancel: &local_asr::Cancellation,
) -> io::Result<Option<(AudioFormat, File, Option<std::time::Duration>)>> {
    cancel.check()?;
    let Some((format, mut file, descriptor)) = open_asset_candidate(root, id, track, now)? else {
        return Ok(None);
    };
    let duration = if let Some(descriptor) = descriptor {
        descriptor.verify_playback(&mut file, cancel)?;
        let frames = descriptor.recognition_frames()?;
        Some(std::time::Duration::new(frames / 16_000, (frames % 16_000) as u32 * 62_500))
    } else {
        None
    };
    Ok(Some((format, file, duration)))
}

pub(crate) fn verified_asset(root: &Path, id: &str, track: u16, now: u64) -> io::Result<Option<(AudioFormat, File, Option<u64>)>> {
    let Some((format, mut file, descriptor)) = open_asset_candidate(root, id, track, now)? else {
        return Ok(None);
    };
    let frames = if let Some(descriptor) = descriptor {
        descriptor.verify_asset(&mut file)?;
        Some(descriptor.recognition_frames()?)
    } else {
        None
    };
    Ok(Some((format, file, frames)))
}

pub(crate) fn open_asset_candidate(
    root: &Path, id: &str, track: u16, now: u64,
) -> io::Result<Option<(AudioFormat, File, Option<compressed::Descriptor>)>> {
    let dir = managed_dir(root, id)?;
    let Some(r) = read_receipt(&dir, id)? else {
        return Ok(None);
    };
    if (!exists(&dir.join("completed"),false)? && r.audio_published.is_none()) || !r.allows_audio(&dir, now)? {
        return Ok(None);
    }
    // An independently saved lossless fallback takes precedence over a failed compressed publication.
    let wav = dir.join(track_name(track));
    if exists(&wav, false)? {
        return Ok(Some((AudioFormat::Wav, File::open(wav)?, None)));
    }
    let m4a = dir.join(format!("track-{track}.m4a"));
    if r.policy.audio_format != AudioFormat::M4aAacLc || !exists(&m4a, false)? {
        return Ok(None);
    }
    let descriptor = compressed::read_descriptor(&dir, id, track)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1 | 4); // Deny in-place writes; an authorized expiry may still unlink the name.
    }
    Ok(Some((AudioFormat::M4aAacLc, options.open(m4a)?, Some(descriptor))))
}

fn archive(
    root: &Path,
    id: &str,
    track: u16,
    now: u64,
    write: impl FnOnce(&mut File, RetentionPolicy) -> io::Result<ArchiveOutcome>,
) -> io::Result<ArchiveOutcome> {
    let started = std::time::Instant::now();
    let dir = managed_dir(root, id)?;
    if !exists(&dir, true)? {
        return Ok(ArchiveOutcome::NotRetained);
    }
    let _guard = writer(&dir, "audio.lock")?;
    let Some(r) = read_receipt(&dir, id)? else {
        return Ok(ArchiveOutcome::NotRetained);
    };
    if (r.audio_published.is_none() && !exists(&dir.join("completed"), false)?)
        || !r.allows_audio(&dir, now)?
    {
        return Ok(ArchiveOutcome::NotRetained);
    }
    payload(&dir, "audio.part", &dir.join(track_name(track)), |file| {
        let outcome = write(file, r.policy)?;
        if r.allows_audio(&dir, now.saturating_add(started.elapsed().as_secs()))? {
            Ok(outcome)
        } else {
            Ok(ArchiveOutcome::NotRetained)
        }
    })
}

/// Stream one independently captured WAV track. The callback receives only a new app-owned file; import size/duration limits do not apply to live audio.
pub fn archive_live_track(
    root: &Path,
    id: &str,
    track: u16,
    now: u64,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<ArchiveOutcome> {
    if !id.starts_with("take-") {
        return Err(invalid("Expected a live take job."));
    }
    archive(root, id, track, now, |out, _| {
        write(out)?;
        if out.metadata()?.len() == 0 {
            return Err(invalid("No audio track was supplied."));
        }
        Ok(ArchiveOutcome::Stored)
    })
}

/// Compatibility entry point for older clients. Imported recordings belong to their external source, including when a legacy receipt still allows audio.
pub fn archive_import(
    _root: &Path,
    id: &str,
    _now: u64,
    _source: &Path,
) -> io::Result<ArchiveOutcome> {
    if !id.starts_with("file-") {
        return Err(invalid("Expected an imported file job."));
    }
    Ok(ArchiveOutcome::NotRetained)
}

/// Publish only ranges/timing while the caller holds this job's speaker.lock. The worker's lock order is speaker.lock then text.lock; this function never reacquires the speaker lock.
pub fn publish_speaker_labels<T: Serialize + ?Sized>(
    root: &Path,
    id: &str,
    now: u64,
    labels: &T,
) -> io::Result<ArchiveOutcome> {
    let dir = managed_dir(root, id)?;
    let Some(r) = completed_receipt(&dir, id)? else {
        return Ok(ArchiveOutcome::NotRetained);
    };
    let _guard = writer(&dir, "text.lock")?;
    if !r.has_text(&dir, now)? || !r.manage_speaker_labels {
        return Ok(ArchiveOutcome::NotRetained);
    }
    let sidecar = dir.parent().unwrap().join("speaker-labels.json");
    if !exists(&dir.parent().unwrap().join("speaker.lock"), false)? {
        return Err(invalid("Speaker worker lock is missing."));
    }
    payload(&dir, "labels.part", &sidecar, |file| {
        serde_json::to_writer(file, labels)?;
        Ok(ArchiveOutcome::Stored)
    })
}

pub fn read_speaker_labels<T: serde::de::DeserializeOwned>(
    root: &Path,
    id: &str,
    now: u64,
) -> io::Result<Option<T>> {
    let dir = managed_dir(root, id)?;
    let Some(r) = completed_receipt(&dir, id)? else {
        return Ok(None);
    };
    let path = dir.parent().unwrap().join("speaker-labels.json");
    if !r.has_text(&dir, now)? || !r.manage_speaker_labels || !exists(&path, false)? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_reader(io::BufReader::new(
        File::open(path)?,
    ))?))
}

/// Whether explicit deletion was recorded for a completed managed job, independently of expiry or original retention consent. Missing and legacy jobs return false.
pub fn transcript_deleted(root: &Path, id: &str) -> io::Result<bool> {
    let dir = match managed_dir(root, id) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !exists(&dir, true)? || !has_explicit_text_tombstone(&dir)? {
        return Ok(false);
    }
    if completed_receipt(&dir, id)?.is_none() {
        return Err(invalid("Explicit text deletion has no completion receipt."));
    }
    Ok(true)
}

/// Delete a completed managed transcript and any annotation it owns. The receipt and completion marker stay intact, as do audio and source files.
///
/// A cleanup error can occur after text becomes unavailable; retry the same operation to finish unlinking. Legacy jobs without a receipt are unsupported here.
pub fn delete_transcript(root: &Path, id: &str) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    if !exists(&dir, true)? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This job has no managed transcript receipt.",
        ));
    }
    let _guard = writer(&dir, "text.lock")?;
    let receipt = completed_receipt(&dir, id)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Transcription has not completed.",
        )
    })?;
    mark_explicit_text_deletion(&dir)?;
    unlink_retired_text(&dir, &receipt)
}

/// Persist a changed pin/countdown receipt while the caller already holds the asset lock.
fn save_receipt(dir: &Path, receipt: &Receipt) -> io::Result<()> {
    let file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file(), receipt)?;
    file.as_file().sync_all()?;
    file.persist(dir.join("receipt.json"))?;
    sync_dir(dir)
}

/// Pin keeps a retained transcript indefinitely; unpinning starts a new countdown from `now` using this take's recorded text retention window.
pub fn set_text_pinned(root: &Path, id: &str, pinned: bool, now: u64) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    if !exists(&dir, true)? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This job has no managed transcript receipt.",
        ));
    }
    let _guard = writer(&dir, "text.lock")?;
    let _audio_guard = writer(&dir, "audio.lock")?;
    let mut receipt = read_receipt(&dir, id)?.ok_or_else(|| invalid("Missing retention receipt."))?;
    if !exists(&dir.join("completed"), false)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Transcript has not completed.",
        ));
    }
    if receipt.text_pinned == pinned {
        return Ok(());
    }
    if !receipt.has_text(&dir, now)? {
        return Err(io::Error::other("The transcript is no longer retained."));
    }
    if pinned {
        receipt.text_pinned = true;
        receipt.text_unpinned_at = None;
    } else {
        receipt.text_pinned = false;
        receipt.text_unpinned_at = Some(now);
    }
    save_receipt(&dir, &receipt)
}

/// Pin keeps retained audio tracks indefinitely; unpinning starts a new countdown from `now` using this take's recorded audio retention window.
pub fn set_audio_pinned(root: &Path, id: &str, pinned: bool, now: u64) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    if !exists(&dir, true)? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This job has no managed audio receipt.",
        ));
    }
    let _guard = writer(&dir, "text.lock")?;
    let _audio_guard = writer(&dir, "audio.lock")?;
    let mut receipt = read_receipt(&dir, id)?.ok_or_else(|| invalid("Missing retention receipt."))?;
    if receipt.audio_pinned == pinned {
        return Ok(());
    }
    if receipt.policy.audio.is_none()
        || !receipt.allows_audio(&dir, now)?
        || tracks(&dir, receipt.policy.audio_format)?.is_empty()
    {
        return Err(io::Error::other("Audio is no longer retained."));
    }
    if pinned {
        receipt.audio_pinned = true;
        receipt.audio_unpinned_at = None;
    } else {
        receipt.audio_pinned = false;
        receipt.audio_unpinned_at = Some(now);
    }
    save_receipt(&dir, &receipt)
}

/// Explicitly delete retained audio while leaving the transcript, labels, original import and timeout receipt available.
pub fn delete_audio(root: &Path, id: &str) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    if !exists(&dir, true)? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This job has no managed audio receipt.",
        ));
    }
    let _guard = writer(&dir, "audio.lock")?;
    let receipt = read_receipt(&dir, id)?.ok_or_else(|| invalid("Missing retention receipt."))?;
    let cleanup_pending = pending_audio_cleanup(&dir, receipt.policy.audio_format)?;
    if !cleanup_pending
        && ((receipt.audio_published.is_none() && !exists(&dir.join("completed"), false)?)
            || receipt.policy.audio.is_none()
            || tracks(&dir, receipt.policy.audio_format)?.is_empty())
    {
        return Err(io::Error::other("Audio is no longer retained."));
    }
    expire_audio(&dir, receipt.policy.audio_format)
}

/// The caller holds text.lock and has persisted the tombstone that readers and publishers will respect after an interrupted cleanup or a clock change.
fn unlink_retired_text(dir: &Path, receipt: &Receipt) -> io::Result<()> {
    remove_regular(&dir.join("text.json"))?;
    remove_regular(&dir.join("text.part"))?;
    remove_regular(&dir.join(IMPORT_TIMING))?;
    remove_regular(&dir.join(IMPORT_TIMING_PART))?;
    if receipt.manage_speaker_labels {
        remove_regular(&dir.join("labels.part"))?;
        let job = dir.parent().unwrap();
        let sidecar = job.join("speaker-labels.json");
        if exists(&sidecar, false)? {
            let lock_path = job.join("speaker.lock");
            if !exists(&lock_path, false)? {
                return Err(invalid(
                    "Skipping a speaker sidecar without its worker lock.",
                ));
            }
            // The speaker worker takes its lock before text.lock. Only try it here, so neither deletion nor expiry waits in the reverse order.
            let lock = OpenOptions::new().read(true).write(true).open(lock_path)?;
            lock.try_lock()?;
            remove_regular(&sidecar)?;
        }
        sync_dir(job)?;
    }
    sync_dir(dir)
}

/// Physically unlink expired managed payloads and resume unfinished text deletion. Missing/legacy receipts grant no deletion authority. A damaged receipt or linked entry is an error, never a reason for recursive cleanup.
pub fn expire(root: &Path, id: &str, now: u64) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    let Some(r) = read_receipt(&dir, id)? else {
        return Ok(());
    };
    let text_due = (!r.text_pinned
        && !r.awaiting_text
        && r.text_deadline(r.policy.text).is_some_and(|end| now >= end))
        || exists(&dir.join(TEXT_TOMBSTONE), false)?;
    let audio_due = (!r.audio_pinned && r.audio_deadline().is_some_and(|end| now >= end))
        || pending_audio_cleanup(&dir, r.policy.audio_format)?;
    expire_planned(&dir, id, now, text_due, audio_due)
}

/// Complete an expiry attempt planned from an earlier receipt snapshot. Each phase re-reads `receipt.json` under its own asset lock so a concurrent complete-receipt writer that pinned an asset after the snapshot cannot be overwritten or have its asset deleted. The phases never nest locks: complete-receipt writers take `text.lock` then `audio.lock`, while expiry takes one lock at a time.
fn expire_planned(
    dir: &Path,
    id: &str,
    now: u64,
    text_planned: bool,
    audio_planned: bool,
) -> io::Result<()> {
    let text = (|| -> io::Result<()> {
        if !text_planned {
            return Ok(());
        }
        let _guard = writer(dir, "text.lock")?;
        let Some(current) = read_receipt(dir, id)? else {
            return Ok(());
        };
        let text_due = !current.text_pinned
            && !current.awaiting_text
            && current
                .text_deadline(current.policy.text)
                .is_some_and(|end| now >= end);
        // A tombstone also covers explicit deletion, even when the original text policy was Forever.
        if !text_due && !exists(&dir.join(TEXT_TOMBSTONE), false)? {
            return Ok(());
        }
        mark(dir, TEXT_TOMBSTONE)?;
        unlink_retired_text(dir, &current)
    })();
    // A text cleanup error must not keep an independent audio copy alive.
    if audio_planned {
        let _guard = writer(dir, "audio.lock")?;
        if let Some(current) = read_receipt(dir, id)? {
            let audio_due = (!current.audio_pinned
                && current.audio_deadline().is_some_and(|end| now >= end))
                || pending_audio_cleanup(dir, current.policy.audio_format)?;
            if audio_due {
                expire_audio(dir, current.policy.audio_format)?;
            }
        }
    }
    text
}

fn expire_audio(dir: &Path, format: AudioFormat) -> io::Result<()> {
    mark(dir, "audio-expired")?;
    remove_audio_file(&dir.join("audio.part"))?;
    if format == AudioFormat::M4aAacLc { remove_audio_file(&dir.join("descriptor.part"))?; }
    for (_, name) in track_entries(dir,format)? { remove_audio_file(&dir.join(name))?; }
    sync_dir(dir)
}

/// Playback closes its file handle asynchronously after Stop. Retry a transient
/// Windows sharing violation briefly so an explicit audio deletion completes.
fn remove_audio_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    for attempt in 0..80 {
        match remove_regular(path) {
            Err(error)
                if attempt < 79
                    && (matches!(
                        error.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
                    ) || matches!(error.raw_os_error(), Some(32 | 33))) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            result => return result,
        }
    }
    remove_regular(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_deletion_barrier_keeps_legacy_files_for_their_owner_to_unlink() {
        let app = tempfile::tempdir().unwrap();
        let root = app.path();
        let id = "take-legacy-deletion";
        let job = root.join("transcription-jobs").join(id);
        fs::create_dir_all(&job).unwrap();
        let result = job.join("result.json");
        let labels = job.join("speaker-labels.json");
        let legacy_result = serde_json::to_vec(&JobResult {
            raw: "synthetic raw words".into(),
            corrected: "Synthetic legacy result.".into(),
            recovery_warning: None,
        })
        .unwrap();
        fs::write(&result, &legacy_result).unwrap();
        fs::write(&labels, b"unclassified legacy sidecar").unwrap();

        prepare_legacy_transcript_deletion(root, id, 1).unwrap();
        prepare_legacy_transcript_deletion(root, id, 2).unwrap();

        let assets = status(root, id, 2).unwrap().unwrap();
        assert!(assets.completed && !assets.has_text && assets.audio_tracks.is_empty());
        assert!(transcript_deleted(root, id).unwrap());
        assert!(!job.join("retention-v1/text.json").exists());
        delete_transcript(root, id).unwrap();
        assert_eq!(fs::read(result).unwrap(), legacy_result);
        assert_eq!(fs::read(labels).unwrap(), b"unclassified legacy sidecar");
    }

    #[test]
    fn audio_pin_survives_first_text_publication_and_receipt_writers_hold_both_locks() {
        use std::sync::mpsc;
        use std::time::Duration;

        let app = tempfile::tempdir().unwrap();
        let root = app.path();
        let id = "take-audio-first-pin";
        fs::create_dir_all(root.join("transcription-jobs").join(id)).unwrap();
        let dir = managed_dir(root, id).unwrap();
        let policy = RetentionPolicy {
            text: Some(RetentionWindow::OneHour),
            audio: Some(RetentionWindow::OneHour),
            audio_format: AudioFormat::Wav,
            import_max_seconds: None,
            import_max_mb: None,
        };
        initialize(&dir, id, policy, 100, true).unwrap();
        archive_live_track(root, id, 0, 100, |out| out.write_all(b"audio")).unwrap();
        set_audio_pinned(root, id, true, 101).unwrap();

        // First-text publication is a complete-receipt writer: it must wait for the audio lock instead of racing an audio pin and replacing receipt.json with a stale copy. A sequential regression also proves the pin survives.
        let guard = writer(&dir, "audio.lock").unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker_root = root.to_owned();
        let worker = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            let result = publish_result_with_status(
                &worker_root,
                "take-audio-first-pin",
                policy,
                102,
                &JobResult {
                    raw: "first text".into(),
                    corrected: "First text.".into(),
                    recovery_warning: None,
                },
            );
            done_tx.send(result).unwrap();
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "first-text publication must wait for audio.lock"
        );
        drop(guard);
        assert!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap());
        worker.join().unwrap();
        let after_publish = status(root, id, 110).unwrap().unwrap();
        assert!(after_publish.has_text && after_publish.audio_tracks == [0]);
        assert!(after_publish.audio_pinned, "first-text publication must preserve the audio pin");

        // A transcript pin also rewrites the complete receipt and therefore waits for audio.lock.
        let guard = writer(&dir, "audio.lock").unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker_root = root.to_owned();
        let worker = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            let result = set_text_pinned(&worker_root, "take-audio-first-pin", true, 120);
            done_tx.send(result).unwrap();
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "transcript pin writes must wait for audio.lock"
        );
        drop(guard);
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        worker.join().unwrap();
        assert!(status(root, id, 120).unwrap().unwrap().text_pinned);

        // An audio pin waits for text.lock in the same order, so no pair of complete-receipt writers can observe each other's stale fields.
        let guard = writer(&dir, "text.lock").unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker_root = root.to_owned();
        let worker = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            let result = set_audio_pinned(&worker_root, "take-audio-first-pin", false, 121);
            done_tx.send(result).unwrap();
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "audio pin writes must wait for text.lock"
        );
        drop(guard);
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        worker.join().unwrap();
        let after_unpin = status(root, id, 121).unwrap().unwrap();
        assert!(after_unpin.text_pinned && !after_unpin.audio_pinned);
    }

    #[test]
    fn expiry_revalidates_pins_from_a_fresh_receipt_under_each_lock() {
        for (pin_text, pin_audio) in [(true, true), (false, true), (true, false)] {
            let app = tempfile::tempdir().unwrap();
            let root = app.path();
            let id = "take-expiry-pin-race";
            fs::create_dir_all(root.join("transcription-jobs").join(id)).unwrap();
            let dir = managed_dir(root, id).unwrap();
            let policy = RetentionPolicy {
                text: Some(RetentionWindow::OneHour),
                audio: Some(RetentionWindow::OneHour),
                audio_format: AudioFormat::Wav,
                import_max_seconds: None,
                import_max_mb: None,
            };
            let result = JobResult {
                raw: "old words".into(),
                corrected: "Old words.".into(),
                recovery_warning: None,
            };
            publish_result(root, id, policy, 100, &result).unwrap();
            archive_live_track(root, id, 0, 100, |out| out.write_all(b"audio")).unwrap();
            let now = 3700;
            let stale = read_receipt(&dir, id).unwrap().unwrap();
            let text_plan = !stale.text_pinned
                && !stale.awaiting_text
                && stale
                    .text_deadline(stale.policy.text)
                    .is_some_and(|end| now >= end);
            let audio_plan = (!stale.audio_pinned
                && stale.audio_deadline().is_some_and(|end| now >= end))
                || pending_audio_cleanup(&dir, stale.policy.audio_format).unwrap();
            assert!(text_plan && audio_plan, "both assets are due from the pre-lock snapshot");
            // A complete-receipt writer pins before expiry acquires its asset lock.
            if pin_text {
                set_text_pinned(root, id, true, 3699).unwrap();
            }
            if pin_audio {
                set_audio_pinned(root, id, true, 3699).unwrap();
            }
            expire_planned(&dir, id, now, text_plan, audio_plan).unwrap();
            let status = status(root, id, now).unwrap().unwrap();
            assert_eq!(status.text_pinned, pin_text, "pin_text={pin_text} pin_audio={pin_audio}");
            assert_eq!(status.has_text, pin_text, "pin_text={pin_text} pin_audio={pin_audio}");
            assert_eq!(status.audio_pinned, pin_audio, "pin_text={pin_text} pin_audio={pin_audio}");
            assert_eq!(
                status.audio_tracks,
                if pin_audio { vec![0] } else { Vec::new() },
                "pin_text={pin_text} pin_audio={pin_audio}"
            );
            assert_eq!(
                read_text(root, id, now).unwrap().is_some(),
                pin_text,
                "pin_text={pin_text} pin_audio={pin_audio}"
            );
            assert_eq!(
                open_audio(root, id, 0, now).unwrap().is_some(),
                pin_audio,
                "pin_text={pin_text} pin_audio={pin_audio}"
            );
            if pin_text {
                assert!(!dir.join(TEXT_TOMBSTONE).exists(), "pinned text must not receive an expiry tombstone");
            } else {
                assert!(dir.join(TEXT_TOMBSTONE).is_file());
            }
            if pin_audio {
                assert!(!dir.join("audio-expired").exists(), "pinned audio must not receive an expiry marker");
            }
        }
    }
}
