//! Local storage for active capture. Give the recorder to a dedicated storage worker: writes synchronize the file before acknowledging, so do not call them on the microphone callback or GUI thread. Retain or report any input that the worker has not acknowledged.
//!
//! ```no_run
//! use capture_store::{PcmFormat, Record, Store};
//! # fn example(private_dir: &std::path::Path) -> std::io::Result<()> {
//! let store = Store::open(private_dir)?; // existing private application-data directory
//! let mut recorder = store.start("meeting-123", PcmFormat { sample_rate: 16_000, channels: 1 })?;
//! let frames = recorder.append_pcm(&[320, -128])?;
//! recorder.commit_segment(0, frames, "Hello")?;
//! recorder.finish()?; // explicit Stop, independent of model success
//!
//! for id in store.discover()? {
//!     let mut session = match store.recover(&id) {
//!         Ok(session) => session,
//!         Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue, // active capture
//!         Err(e) => { /* show a recovery error for this ID; retain its file */ continue; }
//!     };
//!     let summary = session.summary(); // completed or interrupted; excluded suffix length
//!     session.visit(|record| {
//!         if let Record::Segment { text, .. } = record { /* deliver text to GUI */ }
//!         Ok(())
//!     })?;
//!     // On explicit export: choose a new destination, call session.write_wav(&mut file)?, then file.sync_all()?.
//! }
//! # Ok(()) }
//! ```
//!
//! **Guarantee:** a successful append or stop has passed `File::sync_all`. Dropping or losing the process never deletes or finalizes a session. An I/O failure leaves the status of the last attempted record uncertain: stop that writer and inspect recovery rather than retrying on it. Previously valid records remain available, even if the final record was torn. Input still at the device, queued in RAM, or in an incomplete record is outside this guarantee.
//!
//! The root must be a trusted, private directory on a local filesystem supporting OS file locks. Keep it stable; all application processes must use this API rather than modifying its files directly. Files contain unencrypted audio and text; the host owns access control, user-selected retention, and explicit export. On Unix the parent directory is synchronized on session creation and removal. Machine power loss, unsupported filesystems and faulty storage are distinct from process death, particularly for directory-entry durability on Windows.

#![forbid(unsafe_code)]

mod journal;
mod parts;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Interleaved signed 16-bit little-endian PCM; frame offsets always count all channels together.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl PcmFormat {
    fn validate(self) -> io::Result<()> {
        let align = self.channels.checked_mul(2).filter(|&v| v != 0);
        if self.sample_rate == 0
            || align
                .and_then(|v| self.sample_rate.checked_mul(v as u32))
                .is_none()
        {
            return Err(invalid(
                "invalid channel count, sample rate or PCM byte rate",
            ));
        }
        Ok(())
    }

    fn block_align(self) -> u16 {
        self.channels * 2
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum State {
    /// A validated explicit stop record exists. This is capture completion, not transcription completion.
    Completed,
    /// The writer no longer owns the session and no validated explicit stop was found.
    Interrupted,
}

/// The suffix excluded from replay, measured from the end of the last validated record. No recovery operation removes these bytes.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Tail {
    Clean,
    /// EOF inside a record.
    Short(u64),
    /// Invalid checksum, structure, content or data following a stop. Includes all subsequent bytes.
    Damaged(u64),
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Summary {
    pub format: PcmFormat,
    pub frames: u64,
    pub segments: u64,
    pub state: State,
    pub tail: Tail,
}

fn valid_id(id: &str) -> bool {
    (1..=100).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// A collection of journals. Opening a store never repairs, expires or deletes recordings.
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Use an existing, app-owned directory. The caller controls its location and permissions.
    pub fn open(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref().canonicalize()?;
        if !root.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Self { root })
    }

    fn path(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_id(id) {
            return Err(invalid(
                "session ID requires 1–100 lowercase ASCII letters, digits, hyphens or underscores",
            ));
        }
        Ok(self.root.join(format!("capture-{id}.ulc")))
    }

    // Serialize name creation/open/removal. Locking the journal alone leaves a gap between create_new and locking, and on Unix a stale open inode could otherwise authorize removing a replacement name.
    fn namespace_lock(&self) -> io::Result<File> {
        let path = self.root.join(".capture-store.lock");
        // Existing sessions must still be readable if the medium becomes read-only.
        let lock = match File::open(&path) {
            Ok(lock) => lock,
            Err(e) if e.kind() == io::ErrorKind::NotFound => OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?,
            Err(e) => return Err(e),
        };
        lock.lock()?;
        Ok(lock)
    }

    fn sync_directory(&self) -> io::Result<()> {
        #[cfg(unix)]
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }

    /// Exclusively create a fresh ID. Existing sessions, including interrupted or damaged ones, are never replaced or reopened for recording.
    pub fn start(&self, id: &str, format: PcmFormat) -> io::Result<Recorder> {
        format.validate()?;
        let path = self.path(id)?;
        let _namespace = self.namespace_lock()?;
        let dir = path.with_extension("parts");
        if parts::directory_exists(&dir)? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "existing capture parts must be recovered or discarded",
            ));
        }
        let mut journal = File::create_new(&path)?;
        journal.try_lock()?;
        journal::write_header(&mut journal, format)?;
        let parts = parts::Writer::create(dir, format)?;
        self.sync_directory()?;
        Ok(Recorder {
            journal,
            parts,
            format,
            frames: 0,
            failed: false,
            payload: Vec::new(),
            followers: Vec::new(),
            pcm_ended: false,
        })
    }

    /// Sorted IDs, including busy and damaged sessions. Recover each independently so a damaged file cannot hide the rest.
    pub fn discover(&self) -> io::Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let id = name
                .to_str()
                .and_then(|s| s.strip_prefix("capture-"))
                .and_then(|s| s.strip_suffix(".ulc"));
            if let Some(id) = id.filter(|s| valid_id(s))
                && entry.file_type()?.is_file()
            {
                ids.push(id.to_owned());
            } else if let Some(id) = name
                .to_str()
                .and_then(|n| n.strip_prefix("capture-")?.strip_suffix(".parts"))
                && valid_id(id)
                && entry.file_type()?.is_dir()
            {
                // A crash during a requested multi-file discard leaves a retryable ID until its last sample has been unlinked.
                ids.push(id.to_owned());
            }
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    fn open_for_read(&self, id: &str) -> io::Result<(PathBuf, File)> {
        let path = self.path(id)?;
        let file = {
            let _namespace = self.namespace_lock()?;
            if let Err(error) = check_file(&path) {
                let dir = path.with_extension("parts");
                if error.kind() == io::ErrorKind::NotFound
                    && parts::directory_exists(&dir)?
                    && dir.join(parts::DISCARD_MARK).try_exists()?
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Discard was interrupted. Select Discard again to finish removing this recording.",
                    ));
                }
                return Err(error);
            }
            let file = File::open(&path)?;
            file.try_lock_shared()?;
            file
        };
        Ok((path, file))
    }

    /// Inspect a stable snapshot on a background worker. A live recorder returns `WouldBlock`; initialization damage returns an error. The returned shared lock prevents explicit discard while reading.
    pub fn recover(&self, id: &str) -> io::Result<Recovered> {
        let (path, mut file) = self.open_for_read(id)?;
        let (format, has_parts) = journal::read_header(&mut file)?;
        let parts_dir = has_parts.then(|| path.with_extension("parts"));
        let len = file.metadata()?.len();
        let audio = parts_dir.as_deref().map_or(journal::Audio::Inline, journal::Audio::WavParts);
        let (summary, valid_end) = journal::scan(&mut file, format, len, audio, |_| Ok(()))?;
        Ok(Recovered {
            file,
            parts_dir,
            summary,
            valid_end,
        })
    }

    /// Replay checksummed text from the contiguous valid index prefix. A WAV payload may be unavailable even though its durable checkpoint and subsequent text survived. This API never attests to audio bytes, duration or Stop.
    pub fn visit_committed_text(
        &self,
        id: &str,
        mut visit: impl FnMut(u64, u64, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let (_, mut file) = self.open_for_read(id)?;
        let (format, has_parts) = journal::read_header(&mut file)?;
        let len = file.metadata()?.len();
        let audio = if has_parts { journal::Audio::CheckpointsOnly } else { journal::Audio::Inline };
        journal::scan(&mut file, format, len, audio, |record| match record {
            Record::Segment { start_frame, end_frame, text } => visit(start_frame, end_frame, text),
            Record::Pcm(_) => Ok(()),
        })?;
        Ok(())
    }

    /// Permanently remove one explicitly selected session. Fails with `WouldBlock` while a recorder or recovery reader owns the journal.
    pub fn discard(&self, id: &str) -> io::Result<()> {
        self.discard_checked(id, |_, _| Ok(()))
    }

    /// For an automated release, check the index (`None`) and every surviving numbered part under the namespace lock before removing any. Applies equally to a new discard and a retry after detachment.
    pub fn discard_checked(
        &self,
        id: &str,
        verify: impl FnMut(Option<u32>, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        self.discard_checked_bounded(id, usize::MAX, verify)
    }

    /// A sealed release can bound the inventory by its original part count, including on a retry where the index has already been detached.
    pub fn discard_checked_bounded(
        &self,
        id: &str,
        max_parts: usize,
        mut verify: impl FnMut(Option<u32>, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let path = self.path(id)?;
        let _namespace = self.namespace_lock()?;
        let dir = path.with_extension("parts");
        if !parts::directory_exists(&dir)? {
            check_file(&path)?;
            let file = File::open(&path)?;
            file.try_lock()?;
            verify(None, &path)?;
            fs::remove_file(path)?;
            return self.sync_directory();
        }
        let marker = dir.join(parts::DISCARD_MARK);
        let has_index = path.try_exists()?;
        let entries = parts::files(&dir, !has_index, max_parts)?;
        for (n, file) in &entries {
            verify(Some(*n), file)?;
        }
        if has_index {
            check_file(&path)?;
            let mut index = File::open(&path)?;
            index.try_lock()?;
            verify(None, &path)?;
            match journal::read_header(&mut index) {
                Ok((_, false)) => return Err(invalid("legacy journal does not own WAV parts")),
                Err(e)
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    return Err(e);
                }
                _ => (), // Explicit discard also applies to a damaged capture within its own private, preflighted namespace.
            }
            // Detach the index under the same lock as capture creation. If unlinking fails or the process dies, this marker is the durable discard intent. A new capture cannot reuse the name while the directory exists.
            fs::rename(&path, &marker)?;
            self.sync_directory()?;
            #[cfg(unix)]
            File::open(&dir)?.sync_all()?;
        } else if marker.try_exists()? {
            verify(None, &marker)?;
        } else {
            if !entries.is_empty() {
                return Err(invalid("capture parts without discard authorization"));
            }
            fs::remove_dir(dir)?;
            return self.sync_directory();
        }
        for (_, file) in entries {
            fs::remove_file(file)?;
        }
        fs::remove_file(marker)?;
        fs::remove_dir(dir)?;
        self.sync_directory()
    }
}

fn check_file(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || redirected(&meta) {
        return Err(invalid("expected a regular capture journal"));
    }
    Ok(())
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

/// Current versions of every owned WAV part, for binding a replay or release to a specific capture. A v1 inline journal has no part files. Call under the application's capture namespace or an existing reader lease when a stable snapshot is needed.
pub fn part_files(root: &Path, id: &str) -> io::Result<Vec<PathBuf>> {
    part_files_bounded(root, id, usize::MAX)
}

/// Like `part_files`, but fail before collecting more entries than the caller's evidence budget. Never return a truncated inventory.
pub fn part_files_bounded(root: &Path, id: &str, limit: usize) -> io::Result<Vec<PathBuf>> {
    if !valid_id(id) {
        return Err(invalid("invalid capture ID"));
    }
    Ok(
        parts::files(&root.join(format!("capture-{id}.parts")), false, limit)?
            .into_iter()
            .map(|(_, path)| path)
            .collect(),
    )
}

/// Unique append owner. Send it to one storage worker and serialize input from the device and committed recognition results there.
pub struct Recorder {
    journal: File,
    parts: parts::Writer,
    format: PcmFormat,
    frames: u64,
    failed: bool,
    payload: Vec<u8>,
    followers: Vec<parts::Watermark>,
    pcm_ended: bool,
}

impl Recorder {
    /// Follow acknowledged PCM with an independent offset. Parts hold the backlog; each reader has one coalesced wakeup.
    pub fn follow_pcm(&mut self) -> PcmFollower {
        let (watermark, reader) = self
            .parts
            .follow(self.frames * u64::from(self.format.block_align()));
        if !self.pcm_ended {
            self.followers.push(watermark);
        }
        reader
    }

    /// Follow only audio committed from this instant onward.
    pub fn follow_pcm_from_current(&mut self) -> PcmFollower {
        let (watermark, reader) = self
            .parts
            .follow_current(self.frames * u64::from(self.format.block_align()));
        if !self.pcm_ended {
            self.followers.push(watermark);
        }
        reader
    }

    /// Release readers after their saved prefix. The writer may still checkpoint recognition before Stop.
    pub fn end_pcm_followers(&mut self) {
        self.pcm_ended = true;
        self.followers.clear();
    }

    fn ensure_writable(&self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other(
                "capture storage failed; release recorder and recover the journal",
            ));
        }
        Ok(())
    }

    fn commit(&mut self, kind: u8) -> io::Result<()> {
        self.ensure_writable()?;
        if let Err(error) = journal::append(&mut self.journal, kind, &self.payload) {
            // Another append after a partial write would be unreachable on replay, even if it succeeded on disk.
            self.failed = true;
            return Err(error);
        }
        Ok(())
    }

    /// Commit a nonempty, whole-frame block (at most 1 MiB of PCM). Returns cumulative durable frames. Split larger host buffers at frame boundaries.
    pub fn append_pcm(&mut self, samples: &[i16]) -> io::Result<u64> {
        self.ensure_writable()?;
        if self.pcm_ended {
            return Err(invalid("PCM input already ended"));
        }
        let channels = self.format.channels as usize;
        if samples.is_empty()
            || samples.len() > journal::MAX_PAYLOAD / 2
            || !samples.len().is_multiple_of(channels)
        {
            return Err(invalid(
                "expected 1 to 1048576 PCM bytes in whole sample frames",
            ));
        }
        self.payload.clear();
        self.payload.reserve(samples.len() * 2);
        for sample in samples {
            self.payload.extend_from_slice(&sample.to_le_bytes());
        }
        let result = self
            .parts
            .append(&self.payload)
            .and_then(|record| journal::append(&mut self.journal, journal::PCM, &record));
        if let Err(error) = result {
            self.failed = true;
            return Err(error);
        }
        self.frames += (samples.len() / channels) as u64;
        let bytes = self.frames * u64::from(self.format.block_align());
        self.followers.retain(|follower| follower.advance(bytes));
        Ok(self.frames)
    }

    /// Append a nonempty UTF-8 transcript segment against already committed frames `[start_frame, end_frame)`. Existing text is never rewritten; late or overlapping segments retain append order.
    pub fn commit_segment(
        &mut self,
        start_frame: u64,
        end_frame: u64,
        text: &str,
    ) -> io::Result<()> {
        self.ensure_writable()?;
        if !journal::valid_segment(start_frame, end_frame, self.frames, text) {
            return Err(invalid(
                "segment requires committed frame range and nonempty UTF-8 payload within 1 MiB",
            ));
        }
        self.payload.clear();
        self.payload.extend_from_slice(&start_frame.to_le_bytes());
        self.payload.extend_from_slice(&end_frame.to_le_bytes());
        self.payload.extend_from_slice(text.as_bytes());
        self.commit(journal::SEGMENT)
    }

    /// Explicit stop. No destructor calls this; an abandoned recorder is recoverable as interrupted.
    pub fn finish(mut self) -> io::Result<()> {
        self.payload.clear();
        self.commit(journal::STOP)
    }
}
pub use parts::Follower as PcmFollower;

/// Borrowed contents of a verified record. PCM bytes are interleaved s16le.
pub enum Record<'a> {
    Pcm(&'a [u8]),
    Segment {
        start_frame: u64,
        end_frame: u64,
        text: &'a str,
    },
}

pub struct Recovered {
    file: File,
    parts_dir: Option<PathBuf>,
    summary: Summary,
    valid_end: u64,
}

impl Recovered {
    pub fn summary(&self) -> Summary {
        self.summary
    }

    /// Replay the validated prefix from the beginning on each call, in append order. Memory is bounded by the largest record, independent of total capture duration.
    pub fn visit(&mut self, visitor: impl FnMut(Record<'_>) -> io::Result<()>) -> io::Result<()> {
        let (_, end) = journal::scan(
            &mut self.file,
            self.summary.format,
            self.valid_end,
            self.parts_dir.as_deref().map_or(journal::Audio::Inline, journal::Audio::WavParts),
            visitor,
        )?;
        if end != self.valid_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "journal changed during replay",
            ));
        }
        Ok(())
    }

    /// Visit only validated PCM bytes intersecting sorted, non-overlapping frame ranges.
    /// Callbacks receive the exact clipped s16le bytes and absolute start frame for each
    /// intersecting range slice. Index records through the last requested span are
    /// checksummed, returned PCM blocks are checksummed, and unrequested WAV part payloads
    /// are skipped without being read; use `visit` when whole-journal verification is needed.
    pub fn visit_pcm_ranges(
        &mut self,
        ranges: &[Range<u64>],
        visit: impl FnMut(u64, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut previous_end = 0u64;
        for (index, range) in ranges.iter().enumerate() {
            if range.start >= range.end {
                return Err(invalid("PCM ranges must be nonempty"));
            }
            if index > 0 && range.start < previous_end {
                return Err(invalid("PCM ranges must be sorted and non-overlapping"));
            }
            if range.end > self.summary.frames {
                return Err(invalid("PCM range exceeds the verified frame count"));
            }
            previous_end = range.end;
        }
        if ranges.is_empty() {
            return Ok(());
        }
        journal::scan_pcm_ranges(
            &mut self.file,
            self.summary.format,
            self.valid_end,
            self.parts_dir
                .as_deref()
                .map_or(journal::Audio::Inline, journal::Audio::WavParts),
            ranges,
            visit,
        )
    }

    /// Stream the recoverable PCM to a caller-owned WAV destination (classic RIFF, or RF64 when the 32-bit RIFF size would overflow). Write and flush errors may leave partial output but never alter the journal. The caller owns final file synchronization and publication.
    pub fn write_wav(&mut self, destination: &mut impl Write) -> io::Result<()> {
        destination.write_all(&journal::wav_header(self.summary)?)?;
        self.visit(|record| {
            if let Record::Pcm(bytes) = record {
                destination.write_all(bytes)?;
            }
            Ok(())
        })?;
        destination.flush()
    }
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_followers_keep_the_same_saved_prefix_and_observe_eof_before_stop() {
        use std::io::Read;
        let root = common::Sandbox::new();
        let store = Store::open(&root.0).unwrap();
        let mut writer = store.start("two-readers", PcmFormat { sample_rate: 8, channels: 1 }).unwrap();
        writer.append_pcm(&[1, 2]).unwrap();
        let mut archive = writer.follow_pcm();
        let mut speech = writer.follow_pcm();
        writer.append_pcm(&[3, 4]).unwrap();
        writer.end_pcm_followers();
        for reader in [&mut archive, &mut speech] {
            let mut pcm = Vec::new();
            reader.read_to_end(&mut pcm).unwrap();
            assert_eq!(pcm, [1, 0, 2, 0, 3, 0, 4, 0]);
        }
        assert!(writer.append_pcm(&[5]).is_err());
        writer.commit_segment(0, 4, "recognized after input ended").unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn a_current_position_follower_receives_only_audio_committed_after_it_starts() {
        use std::io::Read;
        let root = common::Sandbox::new();
        let store = Store::open(&root.0).unwrap();
        let mut writer = store
            .start(
                "switch-origin",
                PcmFormat {
                    sample_rate: 8,
                    channels: 1,
                },
            )
            .unwrap();
        writer.append_pcm(&[1, 2]).unwrap();
        let mut live = writer.follow_pcm_from_current();
        assert_eq!(live.position(), 4);
        writer.append_pcm(&[3, 4]).unwrap();
        writer.end_pcm_followers();
        let mut pcm = Vec::new();
        live.read_to_end(&mut pcm).unwrap();
        assert_eq!(pcm, [3, 0, 4, 0]);
        writer.finish().unwrap();
    }

    #[test]
    fn follower_delivers_committed_pcm_while_live_and_drains_backlog_after_stop() {
        use std::io::Read;
        let root = common::Sandbox::new();
        let store = Store::open(&root.0).unwrap();
        let mut writer = store
            .start(
                "rolling",
                PcmFormat {
                    sample_rate: 8,
                    channels: 2,
                },
            )
            .unwrap();
        writer.append_pcm(&[1, -2]).unwrap();
        let mut reader = writer.follow_pcm();
        let mut prefix = [0; 4];
        reader.read_exact(&mut prefix).unwrap();
        assert_eq!(prefix, [1, 0, 254, 255]);
        // More than a minute; several whole parts and the last partial part are queued on disk, not in the reader.
        for i in 0..13i16 {
            writer.append_pcm(&[i; 240]).unwrap();
        }
        writer.finish().unwrap();
        let mut tail = vec![];
        reader.read_to_end(&mut tail).unwrap();
        let expected: Vec<_> = (0..13i16)
            .flat_map(|i| i.to_le_bytes().repeat(240))
            .collect();
        assert_eq!(tail, expected);
    }

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn writes_accepted_by_the_os_but_failing_sync_are_not_acknowledged() {
        #[cfg(windows)]
        let null_device = r"\\.\NUL";
        #[cfg(target_os = "linux")]
        let null_device = "/dev/null";
        let mut unsyncable = OpenOptions::new().write(true).open(null_device).unwrap();
        unsyncable.write_all(b"fixture").unwrap();
        assert!(unsyncable.sync_all().is_err());
        let sandbox = common::Sandbox::new();
        let store = Store::open(&sandbox.0).unwrap();
        let mut recorder = store
            .start(
                "sync-failure",
                PcmFormat {
                    sample_rate: 8_000,
                    channels: 1,
                },
            )
            .unwrap();
        recorder.append_pcm(&[88]).unwrap();
        let original = std::mem::replace(&mut recorder.journal, unsyncable);
        assert!(recorder.append_pcm(&[99]).is_err());
        recorder.journal = original;
        assert!(recorder.finish().is_err());
        let summary = store.recover("sync-failure").unwrap().summary();
        assert_eq!((summary.frames, summary.state), (1, State::Interrupted));
    }
    #[test]
    fn ranged_pcm_visitor_verifies_index_records_and_stops_at_last_range() {
        let sandbox = common::Sandbox::new();
        let store = Store::open(&sandbox.0).unwrap();
        let format = PcmFormat { sample_rate: 10, channels: 1 };
        let mut recorder = store.start("range-index", format).unwrap();
        for sample in 1..=4i16 {
            recorder.append_pcm(&[sample]).unwrap();
        }
        recorder.finish().unwrap();
        let summary = store.recover("range-index").unwrap().summary();
        assert_eq!(summary.frames, 4);
        let journal_path = sandbox.0.join("capture-range-index.ulc");
        let mut bytes = fs::read(&journal_path).unwrap();
        // Header (18) plus one 21-byte WAV-checkpoint PCM record; flip the second record's trailer.
        bytes[18 + 21 + 17] ^= 0x01;
        fs::write(&journal_path, &bytes).unwrap();
        let mut recovered = Recovered {
            file: File::open(&journal_path).unwrap(),
            parts_dir: Some(sandbox.0.join("capture-range-index.parts")),
            summary,
            valid_end: bytes.len() as u64,
        };
        let mut visited = Vec::new();
        recovered
            .visit_pcm_ranges(&[0..1], |start, pcm| {
                visited.push((start, pcm.to_vec()));
                Ok(())
            })
            .unwrap();
        assert_eq!(visited, vec![(0, 1i16.to_le_bytes().to_vec())]);
        let error = recovered
            .visit_pcm_ranges(&[1..2], |_, _| Ok(()))
            .expect_err("an index checksum mismatch before the requested block must fail closed");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn failed_write_never_advances_the_capture_or_accepts_a_later_commit() {
        let sandbox = common::Sandbox::new();
        let store = Store::open(&sandbox.0).unwrap();
        let mut recorder = store
            .start(
                "failure",
                PcmFormat {
                    sample_rate: 8_000,
                    channels: 1,
                },
            )
            .unwrap();
        recorder.append_pcm(&[1, 2]).unwrap();
        recorder.commit_segment(0, 2, "kept").unwrap();
        // An actual read-only OS descriptor makes the next journal write fail even under an administrator account.
        let original = std::mem::replace(
            &mut recorder.journal,
            fs::File::open(sandbox.0.join("capture-failure.ulc")).unwrap(),
        );
        assert!(recorder.append_pcm(&[3]).is_err());
        recorder.journal = original;
        assert!(recorder.append_pcm(&[4]).is_err());
        assert!(recorder.commit_segment(0, 1, "not saved").is_err());
        assert!(recorder.finish().is_err());
        let s = store.recover("failure").unwrap().summary();
        assert_eq!(
            (s.frames, s.segments, s.state, s.tail),
            (2, 1, State::Interrupted, Tail::Clean)
        );
    }
}
