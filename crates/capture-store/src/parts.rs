//! New captures keep PCM only in regular WAV parts. The index commits a part number, byte count and PCM checksum after the part itself is durable. Offsets within a part are implicit and contiguous.
use crate::{PcmFormat, State, Summary, Tail, check_file, invalid, journal};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};

const WAV_HEADER: u64 = 44;
pub(super) const DISCARD_MARK: &str = "discarded-index.ulc";

pub(super) fn directory_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Ok(meta) if meta.is_dir() && !crate::redirected(&meta) => Ok(true),
        Ok(_) => Err(invalid("expected a private capture part directory")),
        Err(e) => Err(e),
    }
}

fn part_name(number: u32) -> String {
    format!("part-{number}.wav")
}

fn part_number(name: &std::ffi::OsStr) -> Option<u32> {
    let name = name.to_str()?;
    let number = name
        .strip_prefix("part-")?
        .strip_suffix(".wav")?
        .parse()
        .ok()?;
    (name == part_name(number)).then_some(number)
}

/// Only canonical numbered WAV names belong to the capture. Do not follow links or remove unrecognized contents even after explicit discard.
pub(super) fn files(dir: &Path, discarding: bool, limit: usize) -> io::Result<Vec<(u32, PathBuf)>> {
    if !directory_exists(dir)? {
        return Ok(Vec::new());
    }
    let mut parts = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        check_file(&entry.path())?;
        if discarding && name == DISCARD_MARK {
            continue;
        }
        let number = part_number(&name)
            .ok_or_else(|| invalid("unrecognized entry in capture part directory"))?;
        if parts.len() == limit {
            return Err(invalid("capture part inventory exceeds the evidence limit"));
        }
        parts.push((number, entry.path()));
    }
    parts.sort_unstable_by_key(|(n, _)| *n);
    Ok(parts)
}

pub(super) struct Writer {
    dir: PathBuf,
    format: PcmFormat,
    file: Option<File>,
    number: u32,
    size: u64,
    limit: u64,
}

impl Writer {
    pub(super) fn follow(&self, committed: u64) -> (Watermark, Follower) {
        let bytes = Arc::new(AtomicU64::new(committed));
        let (wake, receiver) = mpsc::sync_channel(1);
        let reader = Follower {
            dir: self.dir.clone(),
            bytes: bytes.clone(),
            receiver,
            consumed: 0,
            part: 0,
            offset: 0,
            file: None,
        };
        (Watermark { bytes, wake }, reader)
    }

    /// Follow only bytes committed from this instant onward. A live mode
    /// switch uses this so an optional speaker worker never receives earlier
    /// audio from the journal.
    pub(super) fn follow_current(&self, committed: u64) -> (Watermark, Follower) {
        let bytes = Arc::new(AtomicU64::new(committed));
        let (wake, receiver) = mpsc::sync_channel(1);
        let reader = Follower {
            dir: self.dir.clone(),
            bytes: bytes.clone(),
            receiver,
            consumed: committed,
            part: self.number,
            offset: self.size,
            file: None,
        };
        (Watermark { bytes, wake }, reader)
    }

    pub(super) fn create(dir: PathBuf, format: PcmFormat) -> io::Result<Self> {
        fs::create_dir(&dir)?;
        // Rotate at about a minute (at most 16 MiB). Keep each already-bounded input block whole so that acknowledging it needs only one index checkpoint.
        let per_minute = u64::from(format.sample_rate) * u64::from(format.block_align()) * 60;
        Ok(Self {
            dir,
            format,
            file: None,
            number: 0,
            size: 0,
            limit: per_minute.min(16 << 20),
        })
    }

    pub(super) fn append(&mut self, data: &[u8]) -> io::Result<[u8; 12]> {
        if self.file.is_some() && self.size + data.len() as u64 > self.limit {
            self.number = self
                .number
                .checked_add(1)
                .ok_or_else(|| invalid("too many WAV parts"))?;
            self.file = None;
            self.size = 0;
        }
        if self.file.is_none() {
            let mut file = File::create_new(self.dir.join(part_name(self.number)))?;
            file.write_all(&journal::wav_header(Summary {
                format: self.format,
                frames: 0,
                segments: 0,
                state: State::Interrupted,
                tail: Tail::Clean,
            })?)?;
            #[cfg(unix)]
            File::open(&self.dir)?.sync_all()?;
            self.file = Some(file);
        }
        let file = self.file.as_mut().expect("opened part");
        file.seek(SeekFrom::Start(WAV_HEADER + self.size))?;
        file.write_all(data)?;
        self.size += data.len() as u64;
        // A standalone reader gets a conventional header after every acknowledgement. Recovery does not use either mutable length field.
        let size = self.size as u32;
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&(36 + size).to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&size.to_le_bytes())?;
        file.sync_all()?;
        let mut record = [0; 12];
        record[..4].copy_from_slice(&self.number.to_le_bytes());
        record[4..8].copy_from_slice(&(data.len() as u32).to_le_bytes());
        record[8..].copy_from_slice(&journal::checksum(&[data]).to_le_bytes());
        Ok(record)
    }
}

pub(super) struct Watermark {
    bytes: Arc<AtomicU64>,
    wake: mpsc::SyncSender<()>,
}

impl Watermark {
    pub(super) fn advance(&self, committed: u64) -> bool {
        self.bytes.store(committed, Ordering::Release);
        !matches!(self.wake.try_send(()), Err(mpsc::TrySendError::Disconnected(())))
    }
}

pub struct Follower {
    dir: PathBuf,
    bytes: Arc<AtomicU64>,
    receiver: mpsc::Receiver<()>,
    consumed: u64,
    part: u32,
    offset: u64,
    file: Option<File>,
}

impl Read for Follower {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_pcm(buf, true).map(|result| result.expect("blocking follower waits for input"))
    }
}

impl Follower {
    /// Absolute byte position in the concatenated part payload. Starts at zero
    /// for `follow_pcm()` and at the current committed byte count for a
    /// current-position follower.
    pub fn position(&self) -> u64 {
        self.consumed
    }

    /// `None` means the recorder is still open but has no further acknowledged bytes. `Some(0)` means end of input.
    pub fn read_ready(&mut self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        self.read_pcm(buf, false)
    }

    fn read_pcm(&mut self, buf: &mut [u8], wait: bool) -> io::Result<Option<usize>> {
        if buf.is_empty() {
            return Ok(Some(0));
        }
        loop {
            let available = self.bytes.load(Ordering::Acquire) - self.consumed;
            if available == 0 {
                let closed = if wait {
                    self.receiver.recv().is_err()
                } else {
                    match self.receiver.try_recv() {
                        Ok(()) => false,
                        Err(mpsc::TryRecvError::Disconnected) => true,
                        Err(mpsc::TryRecvError::Empty) => return Ok(None),
                    }
                };
                if closed && self.bytes.load(Ordering::Acquire) == self.consumed {
                    return Ok(Some(0));
                }
                continue;
            }
            if self.file.is_none() {
                let path = self.dir.join(part_name(self.part));
                if !directory_exists(&self.dir)? {
                    return Err(io::ErrorKind::NotFound.into());
                }
                check_file(&path)?;
                let mut file = File::open(path)?;
                file.seek(SeekFrom::Start(WAV_HEADER + self.offset))?;
                self.offset = 0;
                self.file = Some(file);
            }
            let limit = available.min(buf.len() as u64) as usize;
            let read = self.file.as_mut().unwrap().read(&mut buf[..limit])?;
            if read != 0 {
                self.consumed += read as u64;
                return Ok(Some(read));
            }
            // The writer published more bytes after syncing them. EOF here therefore means rotation, not a reason to wait on the capture writer.
            self.part = self
                .part
                .checked_add(1)
                .ok_or_else(|| invalid("too many WAV parts"))?;
            self.file = None;
        }
    }
}

pub(super) struct Reader<'a> {
    dir: &'a Path,
    current: Option<(u32, File)>,
    leftover: bool,
    pcm: Vec<u8>,
}

/// Validate the structure of the index's PCM checkpoint independently of the payload it describes.
pub(super) fn checkpoint(record: &[u8], align: u16) -> Option<(u32, usize)> {
    let &[a, b, c, d, e, f, g, h, ..]: &[u8; 12] = record.try_into().ok()?;
    let number = u32::from_le_bytes([a, b, c, d]);
    let size = u32::from_le_bytes([e, f, g, h]) as usize;
    (size > 0 && size <= journal::MAX_PAYLOAD && size.is_multiple_of(usize::from(align)))
        .then_some((number, size))
}

/// Reads only the checkpointed WAV blocks a ranged PCM visitor actually needs.
/// Unrequested payloads are neither opened nor read; requested blocks must be
/// present and match the durable checksum in their index checkpoint.
pub(super) struct RangeReader<'a> {
    dir: &'a Path,
    current: Option<(u32, File)>,
}

impl<'a> RangeReader<'a> {
    pub(super) fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            current: None,
        }
    }

    pub(super) fn read_verified(
        &mut self,
        number: u32,
        offset: u64,
        size: usize,
        expected_checksum: u32,
        pcm: &mut Vec<u8>,
    ) -> io::Result<()> {
        if self.current.as_ref().map(|(n, _)| *n) != Some(number) {
            let path = self.dir.join(part_name(number));
            let file = match check_file(&path).and_then(|()| File::open(&path)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "a requested capture WAV part is missing",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "a requested capture WAV part is not a regular file",
                    ));
                }
                result => result?,
            };
            self.current = Some((number, file));
        }
        let position = WAV_HEADER
            .checked_add(offset)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "capture WAV part offset overflowed"))?;
        let file = &mut self.current.as_mut().unwrap().1;
        file.seek(SeekFrom::Start(position))?;
        pcm.resize(size, 0);
        match file.read_exact(pcm) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a requested capture WAV block is truncated",
                ));
            }
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        if journal::checksum(&[pcm]) != expected_checksum {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a requested capture WAV block fails its checksum",
            ));
        }
        Ok(())
    }
}

impl<'a> Reader<'a> {
    pub(super) fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            current: None,
            leftover: false,
            pcm: Vec::new(),
        }
    }

    fn current_exhausted(&mut self) -> io::Result<bool> {
        match &mut self.current {
            Some((_, file)) => Ok(file.stream_position()? == file.metadata()?.len()),
            None => Ok(true),
        }
    }

    pub(super) fn fully_accounted(&mut self) -> io::Result<bool> {
        let count = self.current.as_ref().map_or(0, |(n, _)| u64::from(*n) + 1);
        if self.leftover || !self.current_exhausted()? {
            return Ok(false);
        }
        if !directory_exists(self.dir)? {
            return Ok(count == 0);
        }
        // An unexplained entry prevents certifying Stop, but cannot invalidate PCM and text already checked against the index. Do not open it. Discard still preflights the strict inventory.
        let mut seen = 0u64;
        for entry in fs::read_dir(self.dir)? {
            let entry = entry?;
            if !part_number(&entry.file_name()).is_some_and(|n| u64::from(n) < count) {
                return Ok(false);
            }
            seen += 1;
        }
        Ok(seen == count)
    }

    /// Missing or torn sample bytes mark the end of the verified prefix. Other OS errors (such as permissions or media removal) propagate rather than presenting them as permanent data loss.
    pub(super) fn block(&mut self, record: &[u8], align: u16) -> io::Result<Option<&[u8]>> {
        let Some((number, size)) = checkpoint(record, align) else {
            return Ok(None);
        };
        if self.current.as_ref().map(|(n, _)| *n) != Some(number) {
            self.leftover |= !self.current_exhausted()?;
            let next = self
                .current
                .as_ref()
                .map_or(Some(0), |(n, _)| n.checked_add(1));
            if next != Some(number) || !directory_exists(self.dir)? {
                return Ok(None);
            }
            let path = self.dir.join(part_name(number));
            let mut file = match check_file(&path).and_then(|()| File::open(path)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                result => result?,
            };
            file.seek(SeekFrom::Start(WAV_HEADER))?;
            self.current = Some((number, file));
        }
        self.pcm.resize(size, 0);
        match self.current.as_mut().unwrap().1.read_exact(&mut self.pcm) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e),
            Ok(()) if record[8..] == journal::checksum(&[&self.pcm]).to_le_bytes() => {
                Ok(Some(&self.pcm))
            }
            Ok(()) => Ok(None),
        }
    }
}
