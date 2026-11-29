//! Independent History assets for newly managed transcription jobs. Only the private, versioned directory under an existing job is writable here. Its content-free receipt survives expiry, so a completed job never becomes pending again. Callers hold the normal AppData instance lock and run disk work off the UI thread.

use crate::transcription::JobResult;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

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

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionPolicy {
    pub text: Option<RetentionWindow>,
    pub audio: Option<RetentionWindow>,
    pub import_max_seconds: Option<f64>,
    /// Decimal MB, including the file header; None means unlimited and zero is a real cap.
    pub import_max_mb: Option<f64>,
}

impl RetentionPolicy {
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
    /// Earliest future policy deadline in Unix seconds, including optional audio still being archived.
    pub next_expiry: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u8,
    id: String,
    published: u64,
    policy: RetentionPolicy,
    /// An older sidecar already present at first publication is never adopted.
    #[serde(default)]
    manage_speaker_labels: bool,
}

impl Receipt {
    fn deadline(&self, window: Option<RetentionWindow>) -> Option<u64> {
        window?.seconds().map(|s| self.published.saturating_add(s))
    }

    fn eligible(&self, window: Option<RetentionWindow>, now: u64) -> bool {
        window.is_some() && self.deadline(window).is_none_or(|end| now < end)
    }

    fn has_text(&self, dir: &Path, now: u64) -> io::Result<bool> {
        Ok(self.eligible(self.policy.text, now)
            && !exists(&dir.join("text-expired"), false)?
            && exists(&dir.join("text.json"), false)?)
    }

    fn allows_audio(&self, dir: &Path, now: u64) -> io::Result<bool> {
        Ok(self.eligible(self.policy.audio, now) && !exists(&dir.join("audio-expired"), false)?)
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

fn managed_dir(root: &Path, id: &str) -> io::Result<PathBuf> {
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

fn initialize(dir: &Path, id: &str, policy: RetentionPolicy, now: u64) -> io::Result<Receipt> {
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
        policy,
        manage_speaker_labels,
    };
    // Atomically claim the namespace before any transcript or audio is written. An interruption here can strand metadata but no user content.
    let staging = tempfile::tempdir_in(job)?;
    let metadata = new_file(&staging.path().join("receipt.json"))?;
    serde_json::to_writer(&metadata, &receipt)?;
    metadata.sync_all()?;
    drop(metadata);
    new_file(&staging.path().join("text.lock"))?.sync_all()?;
    new_file(&staging.path().join("audio.lock"))?.sync_all()?;
    sync_dir(staging.path())?;
    match fs::rename(staging.path(), dir) {
        Ok(()) => {
            // The directory now has its published name. Disarm tempfile's cleanup of the old path.
            let _ = staging.keep();
            sync_dir(job)?;
            Ok(receipt)
        }
        Err(error) => read_receipt(dir, id)?.ok_or(error),
    }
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
        sync_dir(dir)?;
    }
    Ok(())
}

/// Publish a new managed result instead of writing legacy `result.json`. Retries reuse the first policy/deadlines and never recreate a completed transcript. `now` is wall-clock Unix seconds throughout this module.
pub fn publish_result(
    root: &Path,
    id: &str,
    policy: RetentionPolicy,
    now: u64,
    result: &JobResult,
) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    policy.validate()?;
    initialize(&dir, id, policy, now)?;
    let _guard = writer(&dir, "text.lock")?;
    if exists(&dir.join("completed"), false)? {
        return Ok(());
    }
    let mut receipt =
        read_receipt(&dir, id)?.ok_or_else(|| invalid("Missing retention receipt."))?;
    let old = receipt.policy;
    receipt.policy.restrict(policy);
    let keep_text = receipt.eligible(receipt.policy.text, now)
        && !exists(&dir.join("text-expired"), false)?
        && !result.corrected.trim().is_empty();
    if !keep_text {
        // A retry may disable text after a crash just before completion. First remove and sync the old content, then durably narrow its policy.
        remove_regular(&dir.join("text.part"))?;
        remove_regular(&dir.join("text.json"))?;
        sync_dir(&dir)?;
    }
    if old != receipt.policy {
        let file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(file.as_file(), &receipt)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("receipt.json"))?;
        sync_dir(&dir)?;
    }
    if keep_text {
        payload(&dir, "text.part", &dir.join("text.json"), |file| {
            serde_json::to_writer(file, result)?;
            Ok(ArchiveOutcome::Stored)
        })?;
    }
    mark(&dir, "completed")
}

fn track_name(track: u16) -> String {
    format!("track-{track}.wav")
}

fn tracks(dir: &Path) -> io::Result<Vec<u16>> {
    let mut tracks = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(index) = name
            .strip_prefix("track-")
            .and_then(|s| s.strip_suffix(".wav"))
            .and_then(|s| s.parse::<u16>().ok())
            && name == track_name(index)
            && exists(&entry.path(), false)?
        {
            tracks.push(index);
        }
    }
    tracks.sort_unstable();
    Ok(tracks)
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
    let assets = RetainedStatus {
        completed,
        has_text: completed && r.has_text(&dir, now)?,
        audio_tracks: if completed && r.allows_audio(&dir, now)? {
            tracks(&dir)?
        } else {
            vec![]
        },
        next_expiry: [r.deadline(r.policy.text), r.deadline(r.policy.audio)]
            .into_iter()
            .flatten()
            .filter(|end| *end > now)
            .min(),
    };
    Ok(Some((assets, r.policy.text.is_none())))
}

pub fn read_text(root: &Path, id: &str, now: u64) -> io::Result<Option<JobResult>> {
    let dir = managed_dir(root, id)?;
    let Some(r) = completed_receipt(&dir, id)? else {
        return Ok(None);
    };
    let path = dir.join("text.json");
    if !r.has_text(&dir, now)? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_reader(io::BufReader::new(
        File::open(path)?,
    ))?))
}

pub fn open_audio(root: &Path, id: &str, track: u16, now: u64) -> io::Result<Option<File>> {
    let dir = managed_dir(root, id)?;
    let Some(r) = completed_receipt(&dir, id)? else {
        return Ok(None);
    };
    let path = dir.join(track_name(track));
    if !r.allows_audio(&dir, now)? || !exists(&path, false)? {
        return Ok(None);
    }
    Ok(Some(File::open(path)?))
}

fn archive(
    root: &Path,
    id: &str,
    track: u16,
    now: u64,
    write: impl FnOnce(&mut File, RetentionPolicy) -> io::Result<ArchiveOutcome>,
) -> io::Result<ArchiveOutcome> {
    let dir = managed_dir(root, id)?;
    let Some(r) = completed_receipt(&dir, id)? else {
        return Ok(ArchiveOutcome::NotRetained);
    };
    if !r.eligible(r.policy.audio, now) {
        return Ok(ArchiveOutcome::NotRetained);
    }
    let _guard = writer(&dir, "audio.lock")?;
    if exists(&dir.join("audio-expired"), false)? {
        return Ok(ArchiveOutcome::NotRetained);
    }
    payload(&dir, "audio.part", &dir.join(track_name(track)), |file| {
        write(file, r.policy)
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

/// For the finalized PCM/float RIFF files accepted by import. Use frame count and sample rate, not the advisory byte-rate header; skip metadata chunks without reading them into memory.
fn wav_seconds(file: &mut File) -> io::Result<f64> {
    file.rewind()?;
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    let end = 8 + u64::from(u32::from_le_bytes(header[4..8].try_into().unwrap()));
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" || end > file.metadata()?.len() {
        return Err(invalid("Cannot determine imported WAV duration."));
    }
    let mut pos = 12;
    let (mut format, mut data) = (None, None);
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
            b"fmt " if size >= 16 && format.is_none() => {
                let mut fmt = [0; 16];
                file.read_exact(&mut fmt)?;
                format = Some((
                    u32::from_le_bytes(fmt[4..8].try_into().unwrap()),
                    u16::from_le_bytes(fmt[12..14].try_into().unwrap()),
                ));
            }
            b"data" if data.is_none() => data = Some(size),
            b"data" | b"fmt " => return Err(invalid("Ambiguous WAV duration.")),
            _ => (),
        }
        pos += size % 2;
    }
    match (format, data) {
        (Some((rate, align)), Some(size))
            if rate > 0 && align > 0 && size > 0 && size.is_multiple_of(u64::from(align)) =>
        {
            Ok((size / u64::from(align)) as f64 / f64::from(rate))
        }
        _ => Err(invalid("Unknown WAV duration.")),
    }
}

/// Copy the caller's validated import read-only. Size is measured in decimal MB and duration in seconds. The original path is never persisted in the receipt or used by expiry.
pub fn archive_import(
    root: &Path,
    id: &str,
    now: u64,
    source: &Path,
) -> io::Result<ArchiveOutcome> {
    archive_import_checked(root, id, now, source, |_| Ok(()))
}

/// `check` compares the opened source to its submitted identity. Both checks surround the actual copy and run before `archive` can publish the staged file.
pub(crate) fn archive_import_checked(
    root: &Path,
    id: &str,
    now: u64,
    source: &Path,
    check: impl Fn(&File) -> io::Result<()>,
) -> io::Result<ArchiveOutcome> {
    if !id.starts_with("file-") {
        return Err(invalid("Expected an imported file job."));
    }
    archive(root, id, 0, now, |out, p| {
        // The input was checked at discovery, but a parent can have been replaced by a junction while transcription was pending.
        let source = std::path::absolute(source)?;
        #[cfg(windows)]
        if let Some(std::path::Component::Prefix(prefix)) = source.components().next()
            && !matches!(
                prefix.kind(),
                std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
            )
        {
            return Err(invalid("A local imported file is required."));
        }
        for parent in source
            .ancestors()
            .skip(1)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            if !exists(parent, true)? {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
        if !exists(&source, false)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1); // FILE_SHARE_READ: deny writes and replacements while copying.
        }
        let mut input = options.open(source)?;
        check(&input)?;
        let len = input.metadata()?.len();
        if p.import_max_mb
            .is_some_and(|mb| (len as f64 / 1_000_000.0) > mb)
        {
            return Ok(ArchiveOutcome::SizeLimit);
        }
        if let Some(seconds) = p.import_max_seconds {
            if wav_seconds(&mut input)? > seconds {
                return Ok(ArchiveOutcome::DurationLimit);
            }
            input.rewind()?;
        }
        let copied = io::copy(&mut (&mut input).take(len), out)?;
        if copied == 0 || copied != len || len != input.metadata()?.len() {
            return Err(invalid("Imported audio changed while archiving."));
        }
        if let Some(seconds) = p.import_max_seconds
            && wav_seconds(out)? > seconds
        {
            return Ok(ArchiveOutcome::DurationLimit);
        }
        check(&input)?;
        Ok(ArchiveOutcome::Stored)
    })
}

#[cfg(test)]
mod archive_tests {
    use super::*;
    use crate::settings::Settings;
    use std::cell::Cell;

    #[test]
    fn a_failed_identity_check_after_the_copy_never_publishes_the_staged_audio() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let id = "file-staged";
        let job = root.join("transcription-jobs").join(id);
        fs::create_dir_all(&job).unwrap();
        let source = root.join("import.wav");
        let bytes = b"synthetic archive input without a duration limit";
        fs::write(&source, bytes).unwrap();
        let policy = Settings {
            keep_audio: true,
            ..Settings::default()
        }
        .retention_policy(false);
        let plain = JobResult {
            raw: "words".into(),
            corrected: "words".into(),
            recovery_warning: None,
        };
        publish_result(root, id, policy, 100, &plain).unwrap();
        let checks = Cell::new(0);
        let result = archive_import_checked(root, id, 100, &source, |mut input| {
            assert!(open_audio(root, id, 0, 100)?.is_none());
            let n = checks.replace(checks.get() + 1);
            if n == 0 {
                assert_eq!(input.stream_position()?, 0);
                return Ok(());
            }
            assert_eq!(input.stream_position()?, bytes.len() as u64);
            Err(invalid("Changed during copy"))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(checks.get(), 2);
        assert!(!job.join("retention-v1/audio.part").exists());
        assert!(open_audio(root, id, 0, 100).unwrap().is_none());
        assert_eq!(read_text(root, id, 100).unwrap(), Some(plain));
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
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

/// Physically unlink only expired managed payloads. Missing/legacy receipts grant no deletion authority. A damaged receipt or linked entry is an error, never a reason for recursive cleanup.
pub fn expire(root: &Path, id: &str, now: u64) -> io::Result<()> {
    let dir = managed_dir(root, id)?;
    let Some(r) = read_receipt(&dir, id)? else {
        return Ok(());
    };
    let text_due = r.deadline(r.policy.text).is_some_and(|end| now >= end);
    let audio_due = r.deadline(r.policy.audio).is_some_and(|end| now >= end);
    let text = (|| -> io::Result<()> {
        if !text_due {
            return Ok(());
        }
        {
            let _guard = writer(&dir, "text.lock")?;
            mark(&dir, "text-expired")?;
            remove_regular(&dir.join("text.part"))?;
            remove_regular(&dir.join("text.json"))?;
            sync_dir(&dir)?;
        }
        if r.manage_speaker_labels {
            let job = dir.parent().unwrap();
            let lock_path = job.join("speaker.lock");
            if exists(&lock_path, false)? {
                // Do not wait on optional inference or invert its lock order. A busy worker needs a subsequent expiry pass, including if it started before the deadline.
                let lock = OpenOptions::new().read(true).write(true).open(lock_path)?;
                lock.try_lock()?;
                remove_regular(&dir.join("labels.part"))?;
                remove_regular(&job.join("speaker-labels.json"))?;
                sync_dir(&dir)?;
                sync_dir(job)?;
            } else if exists(&job.join("speaker-labels.json"), false)? {
                return Err(invalid(
                    "Skipping a speaker sidecar without its worker lock.",
                ));
            }
        }
        Ok(())
    })();
    // A text cleanup error must not keep an independent audio copy alive.
    if audio_due {
        let _guard = writer(&dir, "audio.lock")?;
        mark(&dir, "audio-expired")?;
        remove_regular(&dir.join("audio.part"))?;
        for track in tracks(&dir)? {
            remove_regular(&dir.join(track_name(track)))?;
        }
        sync_dir(&dir)?;
    }
    text
}
