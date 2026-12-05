//! Explicit opt-in recovery-spool release for new live groups in a trusted private desktop workspace. Run on a worker under the normal AppData instance lease. A missing delivery acknowledgement always preserves the source.

use super::{
    EndReceipt, MAX_ROUTES, MultiTrackTake, Prepared, TrackEnd, TrackOutcome, group_dir, load_receipt,
    namespace_lock, publish, read_end, read_json,
};
use crate::{recording::Evidence, retention};
use capture_store::{State, Store, Tail};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const PREFIX: &str = "capture-release-";
// Release evidence grows with WAV rotations across all routes. Allow 65,536 part identities per group; the wire budget leaves room for their widest numeric fields and later archive confirmations.
const MAX_PLAN_PARTS: usize = 65_536;
const MAX_PLAN_BYTES: u64 = 16 << 20;

// Reject oversized arrays while decoding, especially an archives array of cheap JSON nulls that would expand into many Option<Stamp>s in RAM.
fn bounded_vec<'de, D, T, const LIMIT: usize>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct List<T, const LIMIT: usize>(Vec<T>);
    impl<'de, T: Deserialize<'de>, const LIMIT: usize> serde::de::Visitor<'de> for List<T, LIMIT> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "at most {LIMIT} release evidence entries")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            mut self,
            mut seq: A,
        ) -> Result<Vec<T>, A::Error> {
            while self.0.len() < LIMIT {
                match seq.next_element()? {
                    Some(value) => self.0.push(value),
                    None => return Ok(self.0),
                }
            }
            if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::invalid_length(LIMIT + 1, &self));
            }
            Ok(self.0)
        }
    }
    deserializer.deserialize_seq(List::<T, LIMIT>(Vec::new()))
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Release evidence is missing, inconsistent or belongs to another track group.",
    )
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseKey {
    id: String,
    generation: String,
}

impl ReleaseKey {
    pub fn take_id(&self) -> &str {
        &self.id
    }

    fn paths(&self, root: &Path) -> io::Result<(PathBuf, PathBuf, PathBuf)> {
        let dir = group_dir(root, &self.id)?;
        if self.generation.len() != 24
            || !self.generation.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err(invalid());
        }
        Ok((
            root.join(format!("{PREFIX}{}.json", self.id)),
            dir,
            root.join(format!("released-{}.{}", self.id, self.generation)),
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    TextDelivered,
    ArchiveStored { ordinal: usize },
    SpeakersDone,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    Waiting,
    Released,
    Absent,
}

fn present(path: &Path, directory: bool) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(invalid());
        }
    }
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(invalid());
    }
    Ok(true)
}

/// A name or PCM length is not file identity. Check the OS file ID as well as the version observed at explicit Stop.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stamp {
    volume: u64,
    file: u128,
    length: u64,
    modified: SystemTime,
}

impl Stamp {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        if !present(path, false)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        Self::from_file(&File::open(path)?)
    }

    fn from_file(handle: &File) -> io::Result<Self> {
        let meta = handle.metadata()?;
        #[cfg(unix)]
        let (volume, file) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), u128::from(meta.ino()))
        };
        #[cfg(windows)]
        let (volume, file) = windows_file_id(handle)?;
        if file == 0 {
            return Err(invalid());
        }
        Ok(Self {
            volume,
            file,
            length: meta.len(),
            modified: meta.modified()?,
        })
    }
}

#[cfg(windows)]
pub(crate) fn windows_file_id(file: &File) -> io::Result<(u64, u128)> {
    use std::{ffi::c_void, os::windows::io::AsRawHandle};
    // FILE_ID_INFO from winbase.h (the stable std MetadataExt still lacks the volume + file index). Unsupported filesystems retain their recovery data.
    #[repr(C)]
    struct FileIdInfo {
        volume: u64,
        id: [u8; 16],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut c_void,
            class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }
    let mut info = FileIdInfo {
        volume: 0,
        id: [0; 16],
    };
    // SAFETY: the live File owns this handle and the correctly sized FILE_ID_INFO is writable for the synchronous call.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            18,
            (&raw mut info).cast(),
            size_of::<FileIdInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((info.volume, u128::from_le_bytes(info.id)))
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    journal: Stamp,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "bounded_vec::<_, _, MAX_PLAN_PARTS>"
    )]
    parts: Vec<Stamp>,
    timing: Stamp,
    end: EndReceipt,
}

impl Sealed {
    fn check_part(&self, part: Option<u32>, path: &Path) -> io::Result<()> {
        let expected = match part {
            Some(n) => self.parts.get(n as usize).ok_or_else(invalid)?,
            None => &self.journal,
        };
        if Stamp::read(path)? != *expected {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u8,
    key: ReleaseKey,
    routes: Stamp,
    count: usize,
    archive_requested: bool,
    speakers_requested: bool,
    text_delivered: bool,
    speakers_done: bool,
    #[serde(deserialize_with = "bounded_vec::<_, _, MAX_ROUTES>")]
    archives: Vec<Option<Stamp>>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    descriptors: std::collections::BTreeMap<usize, Stamp>,
    // Explicit discard of one sealed route is not authority to discard its siblings.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "bounded_vec::<_, _, MAX_ROUTES>")]
    discarded: Vec<usize>,
    #[serde(default, deserialize_with = "sealed_routes")]
    sealed: Option<Vec<Sealed>>,
    /// next is the number of confirmed removals. Only an explicitly armed ordinal can be missing across a crash.
    next: usize,
    armed: bool,
    purging: bool,
    detached: bool,
}

fn sealed_routes<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<Sealed>>, D::Error> {
    #[derive(Deserialize)]
    struct Routes(#[serde(deserialize_with = "bounded_vec::<_, _, MAX_ROUTES>")] Vec<Sealed>);
    Ok(Option::<Routes>::deserialize(deserializer)?.map(|routes| routes.0))
}

impl Plan {
    fn ready(&self) -> bool {
        self.sealed.is_some()
            && self.text_delivered
            && (!self.speakers_requested || self.speakers_done)
            && (!self.archive_requested
                || self.archives.iter().enumerate().all(|(i, stamp)| {
                    stamp.is_some() || self.discarded.contains(&i)
                }))
    }

    fn manually_discarded(&self) -> bool {
        self.purging && self.next == self.count && !self.armed
            && (0..self.count).all(|ordinal| self.discarded.contains(&ordinal))
    }

    fn validate(&self, key: &ReleaseKey) -> io::Result<()> {
        if self.version != 1
            || &self.key != key
            || !(1..=MAX_ROUTES).contains(&self.count)
            || self.archives.len() != self.count
            || self.discarded.iter().any(|&i| i >= self.count)
            || self.descriptors.keys().any(|&i| i >= self.count || self.archives[i].is_none())
            || self.sealed.as_ref().is_some_and(|s| {
                s.len() != self.count
                    || s.iter().map(|track| track.parts.len()).sum::<usize>() > MAX_PLAN_PARTS
            })
            || self.next > self.count
            || (self.armed && self.next == self.count)
            || (self.purging && self.next != self.count)
            || (self.detached && !self.purging)
            || ((self.armed || self.next > 0 || self.purging) && !self.ready() && !self.manually_discarded())
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn group(&self, root: &Path, dir: &Path) -> io::Result<super::TrackReceipt> {
        if !present(dir, true)? || self.routes != Stamp::read(&dir.join("routes.json"))? {
            return Err(invalid());
        }
        let group = load_receipt(root, self.key.take_id())?;
        if group.tracks.len() != self.count {
            return Err(invalid());
        }
        Ok(group)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    plan: T,
    checksum: u32,
}

// Adler-32 over this version's canonical struct encoding detects accidental damage which still parses as valid JSON. This is not authentication against writers outside the private-workspace contract.
fn checksum(plan: &Plan) -> io::Result<u32> {
    struct Adler32 {
        a: u32,
        b: u32,
    }
    impl Write for Adler32 {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            for &byte in bytes {
                self.a = (self.a + u32::from(byte)) % 65521;
                self.b = (self.b + self.a) % 65521;
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut sum = Adler32 { a: 1, b: 0 };
    serde_json::to_writer(&mut sum, plan)?;
    Ok((sum.b << 16) | sum.a)
}

fn envelope(plan: &Plan) -> io::Result<Envelope<&Plan>> {
    Ok(Envelope {
        plan,
        checksum: checksum(plan)?,
    })
}

fn verified_plan(path: &Path) -> io::Result<Plan> {
    if !present(path, false)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_PLAN_BYTES {
        return Err(invalid());
    }
    let mut input = BufReader::new(file).take(MAX_PLAN_BYTES + 1);
    let record: Envelope<Plan> = serde_json::from_reader(&mut input)?;
    if input.limit() == 0 {
        return Err(invalid());
    }
    record.plan.validate(&record.plan.key)?;
    if checksum(&record.plan)? != record.checksum {
        return Err(invalid());
    }
    Ok(record.plan)
}

fn save(path: &Path, plan: &Plan) -> io::Result<()> {
    plan.validate(&plan.key)?;
    let root = path.parent().ok_or_else(invalid)?;
    let tmp = tempfile::NamedTempFile::new_in(root)?;
    let mut out = BufWriter::new(tmp.as_file());
    serde_json::to_writer(&mut out, &envelope(plan)?)?;
    out.flush()?;
    drop(out);
    if tmp.as_file().metadata()?.len() > MAX_PLAN_BYTES {
        return Err(invalid());
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    sync_dir(root)
}

fn sync_dir(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}

fn read_plan(path: &Path, key: &ReleaseKey) -> io::Result<Plan> {
    let plan = verified_plan(path)?;
    plan.validate(key)?;
    Ok(plan)
}

/// Register during the capture that owns this exact route receipt. Release must never be retrofitted to an existing or recovered take. Repeating registration with different consent is an error.
pub fn register(
    root: &Path,
    take: &MultiTrackTake,
    archive_requested: bool,
    speakers_requested: bool,
) -> io::Result<ReleaseKey> {
    enroll(root, &take.group, archive_requested, speakers_requested)
}

fn enroll(
    root: &Path,
    group: &Prepared,
    archive_requested: bool,
    speakers_requested: bool,
) -> io::Result<ReleaseKey> {
    let _namespace = namespace_lock(root)?;
    let id = &group.receipt.take_id;
    let dir = group_dir(root, id)?;
    if dir.canonicalize()? != group.dir.canonicalize()? || load_receipt(root, id)? != group.receipt
    {
        return Err(invalid());
    }
    let routes = Stamp::read(&dir.join("routes.json"))?;
    let path = root.join(format!("{PREFIX}{id}.json"));
    if present(&path, false)? {
        let plan = verified_plan(&path)?;
        if plan.key.id != *id
            || plan.routes != routes
            || plan.archive_requested != archive_requested
            || plan.speakers_requested != speakers_requested
        {
            return Err(invalid());
        }
        return Ok(plan.key);
    }
    if present(
        &root.join("transcription-jobs").join(format!("take-{id}")),
        true,
    )? {
        return Err(invalid());
    }
    let nonce = tempfile::Builder::new()
        .prefix("")
        .rand_bytes(24)
        .tempfile_in(root)?;
    let generation = nonce
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(invalid)?
        .to_string();
    let key = ReleaseKey {
        id: id.clone(),
        generation,
    };
    key.paths(root)?;
    let count = group.receipt.tracks.len();
    let plan = Plan {
        version: 1,
        key: key.clone(),
        routes,
        count,
        archive_requested,
        speakers_requested,
        text_delivered: false,
        speakers_done: false,
        archives: vec![None; count],
        descriptors: Default::default(),
        discarded: Vec::new(),
        sealed: None,
        next: 0,
        armed: false,
        purging: false,
        detached: false,
    };
    publish(&path, &envelope(&plan)?)?;
    Ok(key)
}

pub(crate) fn journal_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("capture-{id}.ulc"))
}

fn export_marker(root: &Path, journal: &str) -> PathBuf {
    root.join(format!("recovery-export-{journal}.json"))
}

fn has_export_marker(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The marker is a veto only. It stores the source name, never a destination, an audio copy, or evidence of delivery. Keep it outside the group: a standalone journal can resemble an auxiliary route without belonging to that group.
pub fn set_export_hold(root: &Path, group: &str, journal: &str, held: bool) -> io::Result<bool> {
    if group_dir(root, group).is_err()
        || !(0..super::MAX_ROUTES).any(|i| super::journal_id(group, i) == journal)
    {
        return Ok(false);
    }
    let marker = export_marker(root, journal);
    // A legacy source needs no writable release state. Clearing must still work if a similarly named but unrelated enrollment has already been removed.
    let required = if held {
        root.join(format!("{PREFIX}{group}.json"))
    } else {
        marker.clone()
    };
    if fs::symlink_metadata(required).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Ok(false);
    }
    let _namespace = namespace_lock(root)?;
    if held && !present(&journal_path(root, journal), false)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    if has_export_marker(&marker)? {
        // Presence already prevents deletion. A damaged marker must not prevent saving the audio, but only our own record may be removed.
        if !held {
            if !present(&marker, false)? || read_json::<String>(&marker)? != journal {
                return Err(invalid());
            }
            fs::remove_file(marker)?;
            sync_dir(root)?;
        }
        return Ok(true);
    }
    if held {
        publish(&marker, &journal)?;
    }
    Ok(held)
}

fn export_held(root: &Path, group: &str, count: usize) -> io::Result<bool> {
    for i in 0..count {
        if has_export_marker(&export_marker(root, &super::journal_id(group, i)))? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn part_stamps(root: &Path, id: &str) -> io::Result<Vec<Stamp>> {
    part_stamps_bounded(root, id, usize::MAX)
}

fn part_stamps_bounded(root: &Path, id: &str, limit: usize) -> io::Result<Vec<Stamp>> {
    capture_store::part_files_bounded(root, id, limit)?
        .iter()
        .map(|path| Stamp::read(path))
        .collect()
}

fn evidence(
    root: &Path,
    group: &super::TrackReceipt,
    i: usize,
    part_limit: usize,
) -> io::Result<(Sealed, capture_store::Recovered)> {
    let id = &group.tracks[i].journal_id;
    let capture = Store::open(root)?.recover(id)?;
    let summary = capture.summary();
    let end = read_end(root, &group.take_id, i)?.ok_or_else(invalid)?;
    if summary.state != State::Completed
        || summary.tail != Tail::Clean
        || summary.frames == 0
        || end.cause != TrackEnd::Drained
        || end.accepted_frames != summary.frames
    {
        return Err(invalid());
    }
    let timing_path = group_dir(root, &group.take_id)?.join(format!("timing-{i}.jsonl"));
    let timing = Stamp::read(&timing_path)?;
    Ok((
        Sealed {
            journal: Stamp::read(&journal_path(root, id))?,
            parts: part_stamps_bounded(root, id, part_limit)?,
            timing,
            end,
        },
        capture,
    ))
}

fn owner(dir: &Path) -> io::Result<File> {
    if !present(dir, true)? {
        return Err(invalid());
    }
    let path = dir.join("owner.lock");
    if !present(&path, false)? {
        return Err(invalid());
    }
    let f = File::open(path)?;
    f.try_lock()?;
    Ok(f)
}

/// Only positive Stop results (including the exact ordinal, journal ID, format, frame count, and clean explicit stop marker) may bind a generation to its immutable source files.
pub fn seal(root: &Path, key: &ReleaseKey, outcomes: &[TrackOutcome]) -> io::Result<()> {
    let (path, dir, _) = key.paths(root)?;
    let _namespace = namespace_lock(root)?;
    let _owner = owner(&dir)?;
    drop(_namespace);
    let mut plan = read_plan(&path, key)?;
    let group = plan.group(root, &dir)?;
    if outcomes.len() != plan.count || plan.armed || plan.next != 0 {
        return Err(invalid());
    }
    let mut stamps = Vec::new();
    let mut remaining_parts = MAX_PLAN_PARTS;
    for (i, outcome) in outcomes.iter().enumerate() {
        let take = outcome.result.as_ref().map_err(|_| invalid())?;
        let (stamp, source) = evidence(root, &group, i, remaining_parts)?;
        remaining_parts -= stamp.parts.len();
        let summary = source.summary();
        let mut first = None;
        let mut last = None;
        let mut previous_frame = 0;
        let mut previous_time = 0;
        let complete = super::visit_timing(root, key.take_id(), i, |event| {
            use super::TimingEvent::*;
            match event {
                FirstBlock {
                    callback_us,
                    frames,
                    sample_rate,
                    channels,
                    ..
                } if first.is_none()
                    && frames > 0
                    && frames <= summary.frames
                    && sample_rate == summary.format.sample_rate
                    && channels == summary.format.channels =>
                {
                    first = Some(frames);
                    previous_time = callback_us;
                    previous_frame = frames;
                }
                DeliveryGap {
                    after_frames,
                    previous_callback_us,
                    callback_us,
                } if first.is_some()
                    && last.is_none()
                    && after_frames >= previous_frame
                    && after_frames < summary.frames
                    && previous_callback_us >= previous_time
                    && callback_us > previous_callback_us =>
                {
                    previous_frame = after_frames;
                    previous_time = callback_us;
                }
                LastBlock {
                    callback_us,
                    accepted_frames,
                } if first.is_some()
                    && last.is_none()
                    && callback_us >= previous_time
                    && callback_us <= stamp.end.observed_us
                    && accepted_frames == summary.frames =>
                {
                    last = Some(accepted_frames)
                }
                _ => return Err(invalid()),
            }
            Ok(())
        })?;
        if !complete || last.is_none() {
            return Err(invalid());
        }
        if take.id != group.tracks[i].journal_id
            || outcome.journal_id != take.id
            || outcome.metadata_error.is_some()
            || take.evidence != Evidence::Completed
            || take.summary != Some(source.summary())
        {
            return Err(invalid());
        }
        stamps.push(stamp);
    }
    if let Some(old) = &plan.sealed {
        return if *old == stamps {
            Ok(())
        } else {
            Err(invalid())
        };
    }
    plan.sealed = Some(stamps);
    save(&path, &plan)
}

/// Compare the actual managed archive, including WAV header and EOF, with the sealed journal. Existing files or a successful job status alone do not establish the identity of an audio output.
struct Compare(File);
impl Write for Compare {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut buf = [0; 8192];
        for chunk in bytes.chunks(buf.len()) {
            self.0.read_exact(&mut buf[..chunk.len()])?;
            if &buf[..chunk.len()] != chunk {
                return Err(invalid());
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn archive(root: &Path, key: &ReleaseKey, ordinal: usize) -> io::Result<(retention::AudioFormat,File)> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    retention::open_asset_candidate(root, &format!("take-{}", key.id), ordinal as u16, now)?
        .map(|(format, file, _)| (format, file))
        .ok_or_else(invalid)
}

/// Call only after the named final delivery or after all requested speaker consumers have finished and relinquished the source. Those two external facts are controller attestations; the helper independently verifies archived audio.
pub fn confirm(root: &Path, key: &ReleaseKey, event: Confirmation) -> io::Result<()> {
    let (path, dir, _) = key.paths(root)?;
    let _namespace = namespace_lock(root)?;
    if matches!(event, Confirmation::SpeakersDone) {
        let plan = read_plan(&path, key)?;
        // A purging plan can outlive its original directory. Acknowledge only a satisfied speaker stage; resume still validates the files before removing anything.
        if plan.purging && (!plan.speakers_requested || plan.speakers_done) {
            return Ok(());
        }
    }
    let _owner = owner(&dir)?;
    drop(_namespace);
    let mut plan = read_plan(&path, key)?;
    let group = plan.group(root, &dir)?;
    let sealed = plan.sealed.as_ref().ok_or_else(invalid)?;
    match event {
        Confirmation::TextDelivered => plan.text_delivered = true,
        Confirmation::SpeakersDone => {
            if !plan.speakers_requested {
                return Ok(());
            }
            plan.speakers_done = true;
        }
        Confirmation::ArchiveStored { ordinal }
            if plan.archive_requested && ordinal < plan.count =>
        {
            let (format, mut file) = archive(root, key, ordinal)?;
            let archive_stamp = Stamp::from_file(&file)?;
            if let Some(existing) = &plan.archives[ordinal] {
                return if *existing == archive_stamp {
                    Ok(())
                } else {
                    Err(invalid())
                };
            }
            let (stamp, mut source) = evidence(root, &group, ordinal, sealed[ordinal].parts.len())?;
            if stamp != sealed[ordinal] {
                return Err(invalid());
            }
            match format {
                retention::AudioFormat::Wav => {
                    let mut cmp = Compare(file);
                    source.write_wav(&mut cmp)?;
                    if cmp.0.read(&mut [0])? != 0 { return Err(invalid()); }
                    file = cmp.0;
                }
                retention::AudioFormat::M4aAacLc => {
                    let job = format!("take-{}",key.id);
                    let path = retention::compressed::descriptor_path(root,&job,ordinal as u16)?;
                    let before = Stamp::read(&path)?;
                    retention::compressed::verify(root,&job,ordinal as u16,&mut file,&mut source)?;
                    if Stamp::read(&path)? != before { return Err(invalid()); }
                    plan.descriptors.insert(ordinal,before);
                }
            }
            if Stamp::from_file(&file)? != archive_stamp {
                return Err(invalid());
            }
            plan.archives[ordinal] = Some(archive_stamp);
        }
        _ => return Err(invalid()),
    }
    save(&path, &plan)
}

/// Enumerate only verified enrollments. A bad plan never grants deletion authority or hides its neighbors.
pub fn pending(root: &Path) -> io::Result<Vec<ReleaseKey>> {
    Ok(scan_pending(root)?.keys)
}

pub struct PendingReleases {
    pub keys: Vec<ReleaseKey>,
    pub unavailable: usize,
}

/// Let startup report unreadable entries while resuming independently verified groups.
pub fn scan_pending(root: &Path) -> io::Result<PendingReleases> {
    let _namespace = namespace_lock(root)?;
    let mut keys = Vec::new();
    let mut unavailable = 0;
    for item in fs::read_dir(root)? {
        let Ok(entry) = item else {
            unavailable += 1;
            continue;
        };
        let name = entry.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix(PREFIX))
            .and_then(|s| s.strip_suffix(".json"))
        {
            let path = entry.path();
            match verified_plan(&path) {
                Ok(plan) if plan.key.id == id && plan.key.paths(root).is_ok_and(|p| p.0 == path) => {
                    keys.push(plan.key);
                }
                _ => unavailable += 1,
            }
        }
    }
    keys.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(PendingReleases { keys, unavailable })
}

fn metadata_names(count: usize) -> Vec<String> {
    let mut names = vec!["owner.lock".into()];
    for i in 0..count {
        names.extend([format!("end-{i}.json"), format!("timing-{i}.jsonl")]);
    }
    names.push("routes.json".into()); // Keep the group identity until the detached directory is otherwise empty.
    names
}

fn check_entries(dir: &Path, names: &[String]) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !names.iter().any(|s| entry.file_name() == s.as_str()) || !present(&entry.path(), false)?
        {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Explicitly discard one route, recording the veto before unlinking the journal. Unsealed or legacy journals have no automatic release to resume.
pub(in crate::recording) fn discard_member(root: &Path, id: &str) -> io::Result<()> {
    let group_id = id.strip_prefix("aux-")
        .and_then(|rest| rest.split_once('-'))
        .filter(|(ordinal, _)| ordinal.parse::<u16>().is_ok())
        .map_or(id, |(_, group)| group);
    let store = Store::open(root)?;
    // Validate names before constructing release paths.
    let Ok(dir) = super::group_dir(root, group_id) else { return store.discard(id) };
    let path = root.join(format!("{PREFIX}{group_id}.json"));
    let _namespace = namespace_lock(root)?;
    let Ok(mut plan) = verified_plan(&path) else { return store.discard(id) };
    if plan.key.take_id() != group_id {
        return store.discard(id);
    }
    let _owner = owner(&dir)?;
    let group = plan.group(root, &dir)?;
    let Some(ordinal) = group.tracks.iter().position(|route| route.journal_id == id) else {
        return store.discard(id);
    };
    let Some(expected) = plan.sealed.as_ref().map(|routes| routes[ordinal].clone()) else {
        return store.discard(id);
    };
    store.discard_checked_bounded(id, expected.parts.len(), |part, file| {
        expected.check_part(part, file)?;
        if part.is_none() && !plan.discarded.contains(&ordinal) {
            plan.discarded.push(ordinal);
            save(&path, &plan)?;
        }
        Ok(())
    })
}

/// An explicit whole-take discard can retire its metadata after every enrolled journal and rollover is absent.
pub fn retire_discarded(root: &Path, key: &ReleaseKey) -> io::Result<()> {
    let (path, dir, _) = key.paths(root)?;
    {
        let _namespace = namespace_lock(root)?;
        let mut plan = read_plan(&path, key)?;
        if !plan.purging {
            let _owner = owner(&dir)?;
            let group = plan.group(root, &dir)?;
            for route in &group.tracks {
                let journal = journal_path(root, &route.journal_id);
                if present(&journal, false)? || present(&journal.with_extension("parts"), true)? {
                    return Err(io::Error::other("A discarded route still has recoverable files"));
                }
            }
            check_entries(&dir, &metadata_names(plan.count))?;
            plan.discarded = (0..plan.count).collect();
            plan.next = plan.count;
            plan.armed = false;
            plan.purging = true;
            save(&path, &plan)?;
        }
    }
    resume(root, key).map(drop)
}

/// Crash replay: first preflight the whole group, then persist intent for one ordinal before calling the capture store's lock-aware explicit discard. Only that ordinal may be absent when replaying intent.
pub fn resume(root: &Path, key: &ReleaseKey) -> io::Result<Progress> {
    let (path, dir, tomb) = key.paths(root)?;
    // All desktop journal creators honor the track namespace or already own this exact group. Holding it across identity check and Store::discard prevents a same-name replacement in that interval.
    let mut namespace = Some(namespace_lock(root)?);
    if !present(&path, false)? {
        return Ok(Progress::Absent);
    }
    let mut plan = read_plan(&path, key)?;
    if !(plan.ready() || plan.manually_discarded())
        || (!plan.purging && export_held(root, key.take_id(), plan.count)?)
    {
        return Ok(Progress::Waiting);
    }
    let names = metadata_names(plan.count);
    if !plan.purging {
        if present(&tomb, true)? {
            return Err(invalid());
        }
        let _owner = owner(&dir)?;
        drop(namespace.take());
        plan = read_plan(&path, key)?;
        let group = plan.group(root, &dir)?;
        check_entries(&dir, &names)?;
        let sealed = plan.sealed.as_ref().ok_or_else(invalid)?;
        for (i, route) in group.tracks.iter().enumerate() {
            let discarded = plan.discarded.contains(&i);
            let exists = present(&journal_path(root, &route.journal_id), false)?;
            if !exists && (discarded || i < plan.next || (plan.armed && i == plan.next)) {
                continue;
            }
            if !exists
                || i < plan.next
                || evidence(root, &group, i, sealed[i].parts.len())?.0 != sealed[i]
            {
                return Err(invalid());
            }
        }
        // Serialize the final eligibility check and unlink with retention expiry. Do not acquire the global capture-start lock while waiting for an archive writer.
        let job = format!("take-{}", key.id);
        let _audio_guard = if plan.archives.iter().enumerate().any(|(i, stamp)| {
            stamp.is_some() && !plan.discarded.contains(&i)
        }) {
            Some(retention::lock_audio(root, &job)?)
        } else {
            None
        };
        for (i, stamp) in plan.archives.iter().enumerate() {
            let Some(expected) = stamp.as_ref().filter(|_| !plan.discarded.contains(&i)) else { continue };
            if Stamp::from_file(&archive(root, key, i)?.1)? != *expected {
                return Err(invalid());
            }
            if let Some(descriptor) = plan.descriptors.get(&i)
                && Stamp::read(&retention::compressed::descriptor_path(root, &job, i as u16)?)? != *descriptor
            {
                return Err(invalid());
            }
        }
        // Lengthy scans never hold the global capture-start lock.
        namespace = Some(namespace_lock(root)?);
        // A save may have been accepted during preflight. This check and journal removal share the lock used to publish the veto.
        if export_held(root, key.take_id(), plan.count)? {
            return Ok(Progress::Waiting);
        }
        let store = Store::open(root)?;
        while plan.next < plan.count {
            let id = &group.tracks[plan.next].journal_id;
            let journal = journal_path(root, id);
            let exists = present(&journal, false)?;
            if !exists && !plan.armed && !plan.discarded.contains(&plan.next) {
                return Err(invalid());
            }
            if !plan.armed {
                plan.armed = true;
                save(&path, &plan)?;
            }
            if exists || present(&journal.with_extension("parts"), true)? {
                let expected = &plan.sealed.as_ref().ok_or_else(invalid)?[plan.next];
                store.discard_checked_bounded(id, expected.parts.len(), |part, path| expected.check_part(part, path))?;
            }
            plan.next += 1;
            plan.armed = false;
            save(&path, &plan)?;
        }
        plan.purging = true;
        save(&path, &plan)?;
    }
    // Detach the entire metadata directory before removing any part. Restart never interprets a partially removed route receipt as a live group or acts on a reused name.
    if !plan.detached {
        if present(&tomb, true)? {
            // Crash after rename but before its acknowledgement. A same-name unrelated directory is never authority to remove its contents.
            if Stamp::read(&tomb.join("routes.json"))? != plan.routes
                || (present(&dir, true)? && plan.group(root, &dir).is_ok())
            {
                return Err(invalid());
            }
        } else {
            let group = plan.group(root, &dir)?;
            let lease = owner(&dir)?;
            for route in &group.tracks {
                let journal = journal_path(root, &route.journal_id);
                if present(&journal, false)? || present(&journal.with_extension("parts"), true)? {
                    return Err(invalid());
                }
            }
            check_entries(&dir, &names)?;
            drop(lease);
            fs::rename(&dir, &tomb)?;
            sync_dir(root)?;
        }
        plan.detached = true;
        save(&path, &plan)?;
    }
    if present(&tomb, true)? {
        check_entries(&tomb, &names)?;
        if fs::read_dir(&tomb)?.next().is_some()
            && Stamp::read(&tomb.join("routes.json"))? != plan.routes
        {
            return Err(invalid());
        }
        for name in names {
            let entry = tomb.join(name);
            if present(&entry, false)? {
                fs::remove_file(entry)?;
            }
        }
        fs::remove_dir(tomb)?;
        sync_dir(root)?;
    }
    fs::remove_file(path)?;
    sync_dir(root)?;
    drop(namespace);
    Ok(Progress::Released)
}

/// Produce a genuinely sealed, single-route capture without opening a device.
#[cfg(feature = "controller-test-fixtures")]
pub fn synthetic_stopped_take(root: &Path, id: &str, policy: retention::RetentionPolicy) {
    let _ = synthetic_stopped_pcm(root,id,policy,10,&[12,3,4]);
}

#[cfg(feature = "controller-test-fixtures")]
pub fn synthetic_stopped_pcm(root: &Path,id: &str,policy: retention::RetentionPolicy,rate:u32,pcm:&[i16]) -> Vec<retention::compressed::PendingTrack> {
    synthetic_capture(root, id, policy, rate, pcm, false)
}

#[cfg(feature = "controller-test-fixtures")]
pub fn synthetic_label_take(root: &Path, id: &str, policy: retention::RetentionPolicy) -> ReleaseKey {
    synthetic_capture(root, id, policy, 16_000, &[1, 2, 3], true);
    pending(root).unwrap().into_iter().find(|key| key.take_id() == id).unwrap()
}

#[cfg(feature = "controller-test-fixtures")]
pub fn synthetic_speaker_delivery_confirmed(root: &Path, key: &ReleaseKey) -> bool {
    let (path, _, _) = key.paths(root).unwrap();
    read_plan(&path, key).unwrap().speakers_done
}

#[cfg(feature = "controller-test-fixtures")]
fn synthetic_capture(root: &Path,id: &str,policy: retention::RetentionPolicy,rate:u32,pcm:&[i16],speakers: bool) -> Vec<retention::compressed::PendingTrack> {
    use crate::recording::{CaptureSource, InputFormat};
    if policy.audio_format == retention::AudioFormat::M4aAacLc {
        let _ = retention::compressed::qualify(root);
    }
    let mut group = Prepared::new_with_retention(root, id, &[CaptureSource::Input(None)], None, Some(policy)).unwrap();
    let key = enroll(root, &group, policy.audio.is_some(), speakers).unwrap();
    let outcomes = group.open(|i, _, mut timeline| {
        let mut sink = group.sink(root, i, None)?;
        let format = InputFormat { sample_rate: rate, channels: 1 };
        sink.accept(format, pcm)?;
        timeline.block(format, pcm.len() as u64, std::time::Instant::now(), None);
        group.end_observer(i)(pcm.len() as u64, TrackEnd::Drained);
        Ok(TrackOutcome { journal_id: id.to_owned(), result: Ok(sink.finish()?), metadata_error: None })
    });
    let archives = group.take_archives();
    drop(group);
    seal(root, &key, &outcomes.into_iter().map(Result::unwrap).collect::<Vec<_>>()).unwrap();
    archives
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::{
        self, CaptureSource, InputFormat,
        tracks::{Prepared, TrackOutcome},
    };

    fn fixture(root: &Path, audio: bool, speakers: bool) -> (ReleaseKey, Vec<TrackOutcome>) {
        fixture_blocks(root, audio, speakers, 1, 32, 16_000)
    }

    fn fixture_blocks(
        root: &Path,
        audio: bool,
        speakers: bool,
        blocks: u64,
        frames: usize,
        sample_rate: u32,
    ) -> (ReleaseKey, Vec<TrackOutcome>) {
        let group = Prepared::new(
            root,
            "meeting-101",
            &[CaptureSource::Input(None), CaptureSource::Playback(None)],
            None,
        )
        .unwrap();
        let key = enroll(root, &group, audio, speakers).unwrap();
        let results = group.open(|i, _, mut timeline| {
            let mut sink = group.sink(root, i, None).unwrap();
            let format = InputFormat {
                sample_rate,
                channels: 1,
            };
            let pcm = vec![i as i16 + 5; frames];
            for _ in 0..blocks {
                sink.accept(format, &pcm).unwrap();
                timeline.block(format, frames as u64, std::time::Instant::now(), None);
            }
            group.end_observer(i)(blocks * frames as u64, super::super::TrackEnd::Drained);
            let take = sink.finish().unwrap();
            Ok(TrackOutcome {
                journal_id: take.id.clone(),
                result: Ok(take),
                metadata_error: None,
            })
        });
        (key, results.into_iter().map(Result::unwrap).collect())
    }

    #[test]
    fn long_multitrack_seal_survives_reopen_and_requires_delivery() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        // One minute per tiny block rotates real WAV parts without writing hours of high-rate PCM.
        let (key, outcomes) = fixture_blocks(root, false, false, 1600, 60, 1);
        seal(root, &key, &outcomes).unwrap();
        let (path, _, _) = key.paths(root).unwrap();
        assert!(fs::metadata(&path).unwrap().len() > 256 * 1024);
        let reopened = pending(root).unwrap();
        assert_eq!(reopened, [key.clone()]);
        assert_eq!(resume(root, &reopened[0]).unwrap(), Progress::Waiting);
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        assert_eq!(resume(root, &key).unwrap(), Progress::Released);
        assert!(Store::open(root).unwrap().discover().unwrap().is_empty());
    }

    #[test]
    fn explicit_discard_does_not_strand_the_sibling_route_after_relaunch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        seal(root, &key, &outcomes).unwrap();
        let first = &outcomes[0].journal_id;
        let second = &outcomes[1].journal_id;

        recording::discard(root, first).unwrap();
        assert_eq!(Store::open(root).unwrap().discover().unwrap(), [second.clone()]);

        let reopened = pending(root).unwrap().remove(0);
        assert_eq!(resume(root, &reopened).unwrap(), Progress::Waiting);
        confirm(root, &reopened, Confirmation::TextDelivered).unwrap();
        assert_eq!(resume(root, &reopened).unwrap(), Progress::Released);
        assert!(Store::open(root).unwrap().discover().unwrap().is_empty());
    }

    #[test]
    fn whole_take_discard_retires_only_metadata_for_absent_routes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, tracks) = fixture(root, true, true);
        let (plan, routes, tomb) = key.paths(root).unwrap();
        let unrelated = root.join("unrelated.txt");
        fs::write(&unrelated, b"keep").unwrap();
        recording::discard(root, &tracks[0].journal_id).unwrap();
        assert!(retire_discarded(root, &key).is_err());
        assert!(plan.exists() && routes.exists() && !tomb.exists());
        assert_eq!(Store::open(root).unwrap().discover().unwrap(), [tracks[1].journal_id.clone()]);
        recording::discard(root, &tracks[1].journal_id).unwrap();
        retire_discarded(root, &key).unwrap();
        assert!(!plan.exists() && !routes.exists() && !tomb.exists());
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
    }

    #[test]
    fn oversized_seal_cannot_replace_the_last_readable_plan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        seal(root, &key, &outcomes).unwrap();
        let (path, _, _) = key.paths(root).unwrap();
        let original = fs::read(&path).unwrap();
        let mut plan = read_plan(&path, &key).unwrap();
        let routes = plan.sealed.as_mut().unwrap();
        for route in routes {
            route.parts.resize(32_769, route.parts[0].clone());
        }
        assert!(save(&path, &plan).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
    }

    #[test]
    fn invalid_neighbors_cannot_hide_or_authorize_other_releases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (healthy, outcomes) = fixture(root, false, false);
        seal(root, &healthy, &outcomes).unwrap();
        confirm(root, &healthy, Confirmation::TextDelivered).unwrap();

        let damaged = Prepared::new(root, "damaged", &[CaptureSource::Input(None)], None).unwrap();
        let key = enroll(root, &damaged, false, false).unwrap();
        let mut sink = damaged.sink(root, 0, None).unwrap();
        sink.accept(InputFormat { sample_rate: 10, channels: 1 }, &[42]).unwrap();
        sink.finish().unwrap();
        drop(damaged);
        let (bad_path, _, _) = key.paths(root).unwrap();
        fs::write(&bad_path, b"{").unwrap();
        let misnamed = root.join("capture-release-swapped.json");
        fs::copy(healthy.paths(root).unwrap().0, &misnamed).unwrap();
        let oversized = root.join("capture-release-oversized.json");
        File::create(&oversized).unwrap().set_len(64 << 20).unwrap();

        let listing = scan_pending(root).unwrap();
        assert_eq!(listing.unavailable, 3);
        assert_eq!(listing.keys, [healthy.clone()]);
        assert_eq!(pending(root).unwrap(), listing.keys);
        assert_eq!(resume(root, &healthy).unwrap(), Progress::Released);
        assert!(resume(root, &key).is_err());
        assert!(pending(root).unwrap().is_empty());
        assert_eq!(fs::read(bad_path).unwrap(), b"{");
        assert!(misnamed.is_file() && oversized.is_file());
        assert_eq!(Store::open(root).unwrap().recover("damaged").unwrap().summary().frames, 1);
    }

    #[test]
    #[ignore = "local Stop seal scaling measurement"]
    fn measure_two_route_seal() {
        for seconds in [1, 300] {
            let temp = tempfile::tempdir().unwrap();
            let (key, outcomes) = fixture_blocks(temp.path(), false, false, seconds, 16000, 16_000);
            let mut samples = [0; 3];
            for sample in &mut samples {
                let begin = std::time::Instant::now();
                seal(temp.path(), &key, &outcomes).unwrap();
                *sample = begin.elapsed().as_micros();
            }
            samples.sort();
            eprintln!(
                "{seconds}s per 16kHz mono route / 2 routes: median seal {} us",
                samples[1]
            );
        }
    }

    #[test]
    fn recovery_export_holds_are_independent_across_routes_and_do_not_confirm_delivery() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        seal(root, &key, &outcomes).unwrap();
        let primary = &outcomes[0].journal_id;
        let auxiliary = &outcomes[1].journal_id;
        assert!(set_export_hold(root, key.take_id(), primary, true).unwrap());
        assert!(set_export_hold(root, key.take_id(), primary, false).unwrap());
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);

        for id in [primary, auxiliary] {
            assert!(set_export_hold(root, key.take_id(), id, true).unwrap());
        }
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        assert!(set_export_hold(root, key.take_id(), primary, false).unwrap());
        let reopened = pending(root).unwrap().pop().unwrap();
        assert_eq!(resume(root, &reopened).unwrap(), Progress::Waiting);
        for id in [primary, auxiliary] {
            assert!(journal_path(root, id).is_file());
        }
        assert!(set_export_hold(root, reopened.take_id(), auxiliary, false).unwrap());
        assert_eq!(resume(root, &reopened).unwrap(), Progress::Released);
    }

    #[test]
    fn unreadable_hold_allows_saving_but_not_automatic_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        let id = key.take_id();
        seal(root, &key, &outcomes).unwrap();
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        fs::write(export_marker(root, id), b"incomplete").unwrap();
        assert!(set_export_hold(root, id, id, true).unwrap());
        recording::export_wav(root, id, &root.join("saved.wav")).unwrap();
        assert!(set_export_hold(root, id, id, false).is_err());
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
        assert!(journal_path(root, id).is_file());
    }

    #[test]
    fn non_file_export_hold_allows_saving_without_following_or_removing_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        let id = key.take_id();
        let marker = export_marker(root, id);
        seal(root, &key, &outcomes).unwrap();
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        fs::create_dir(&marker).unwrap();

        assert!(set_export_hold(root, id, id, true).unwrap());
        recording::export_wav(root, id, &root.join("saved.wav")).unwrap();
        assert!(set_export_hold(root, id, id, false).is_err());
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
        assert!(marker.is_dir());
        assert!(journal_path(root, id).is_file());
    }

    #[test]
    fn standalone_journal_sharing_a_group_suffix_does_not_veto_its_release() {
        use crate::recording::PcmSink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        seal(root, &key, &outcomes).unwrap();
        let standalone = "aux-2-meeting-101"; // Only routes 0 and 1 belong to the sealed take.
        let mut sink = PcmSink::new(root, standalone).unwrap();
        sink.accept(InputFormat { sample_rate: 10, channels: 1 }, &[42]).unwrap();
        sink.finish().unwrap();
        set_export_hold(root, key.take_id(), standalone, true).unwrap();
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        assert_eq!(resume(root, &key).unwrap(), Progress::Released);
        assert!(journal_path(root, standalone).is_file());
        assert!(set_export_hold(root, key.take_id(), standalone, false).unwrap());
    }

    #[test]
    fn held_read_lock_interrupts_cleanup_and_restart_releases_only_remaining_ordinal() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, true);
        seal(root, &key, &outcomes).unwrap();
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
        confirm(root, &key, Confirmation::SpeakersDone).unwrap();
        let reader = Store::open(root)
            .unwrap()
            .recover(&outcomes[1].journal_id)
            .unwrap();
        assert_eq!(
            resume(root, &key).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            Store::open(root).unwrap().discover().unwrap(),
            [outcomes[1].journal_id.clone()]
        );
        assert!(super::super::load_receipt(root, key.take_id()).is_ok());
        drop(reader);
        let reopened = pending(root).unwrap().pop().unwrap();
        assert_eq!(resume(root, &reopened).unwrap(), Progress::Released);
        assert_eq!(resume(root, &key).unwrap(), Progress::Absent);
        assert!(pending(root).unwrap().is_empty());
    }

    #[test]
    fn failed_or_damaged_sources_are_never_released_even_with_audio_off() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, mut outcomes) = fixture(root, false, false);
        outcomes[1].metadata_error = Some("missing timing".into());
        assert!(seal(root, &key, &outcomes).is_err());
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
        outcomes[1].metadata_error = None;
        seal(root, &key, &outcomes).unwrap();
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        let path = root.join(format!("capture-{}.ulc", outcomes[1].journal_id));
        File::options()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"damage")
            .unwrap();
        assert!(resume(root, &key).is_err());
        assert_eq!(recording::discover(root).unwrap().len(), 2);
    }

    enum ArchiveChange {
        None,
        Damage,
        Expiry,
    }

    fn verify_archives(change: ArchiveChange) {
        use crate::{settings::Settings, transcription::JobResult};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, true, false);
        seal(root, &key, &outcomes).unwrap();
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        assert!(confirm(root, &key, Confirmation::ArchiveStored { ordinal: 0 }).is_err());
        let id = format!("take-{}", key.take_id());
        fs::create_dir_all(root.join("transcription-jobs").join(&id)).unwrap();
        let policy = Settings {
            keep_audio: true,
            ..Settings::default()
        }
        .retention_policy();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        retention::publish_result(
            root,
            &id,
            policy,
            now,
            &JobResult {
                raw: "synthetic".into(),
                corrected: "synthetic".into(),
                recovery_warning: None,
            },
        )
        .unwrap();
        for i in 0..2 {
            retention::archive_live_track(root, &id, i as u16, now, |out| {
                recording::write_wav(root, &outcomes[0].journal_id, out)
            })
            .unwrap();
        }
        confirm(root, &key, Confirmation::ArchiveStored { ordinal: 0 }).unwrap();
        assert!(confirm(root, &key, Confirmation::ArchiveStored { ordinal: 1 }).is_err());
        assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
        let folder = root
            .join("transcription-jobs")
            .join(&id)
            .join("retention-v1");
        recording::write_wav(
            root,
            &outcomes[1].journal_id,
            &mut File::create(folder.join("track-1.wav")).unwrap(),
        )
        .unwrap();
        confirm(root, &key, Confirmation::ArchiveStored { ordinal: 1 }).unwrap();
        if matches!(change, ArchiveChange::Expiry) {
            let guard = retention::lock_audio(root, &id).unwrap();
            let (started, ready) = std::sync::mpsc::channel();
            let (complete, result) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    started.send(()).unwrap();
                    complete.send(resume(root, &key)).unwrap();
                });
                ready.recv().unwrap();
                let waited = result.recv_timeout(std::time::Duration::from_millis(250));
                // Publish the same sticky veto as expiry, under the real retention lock.
                let expired = File::create_new(folder.join("audio-expired"));
                drop(guard);
                expired.unwrap().sync_all().unwrap();
                assert!(matches!(waited, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
                assert!(result.recv().unwrap().is_err());
            });
            assert_eq!(recording::discover(root).unwrap().len(), 2);
        } else if matches!(change, ArchiveChange::Damage) {
            fs::write(folder.join("track-0.wav"), b"damaged").unwrap();
            assert!(resume(root, &key).is_err());
            assert_eq!(recording::discover(root).unwrap().len(), 2);
        } else {
            assert_eq!(resume(root, &key).unwrap(), Progress::Released);
            for i in 0..2 {
                assert_eq!(
                    &fs::read(folder.join(format!("track-{i}.wav"))).unwrap()[44..],
                    (5 + i as i16).to_le_bytes().repeat(32)
                );
            }
        }
    }

    #[test]
    fn archive_must_match_each_ordinal_and_remain_intact_until_release() {
        verify_archives(ArchiveChange::Damage);
        verify_archives(ArchiveChange::None);
    }

    #[test]
    fn expiry_during_release_preflight_preserves_the_pcm() {
        verify_archives(ArchiveChange::Expiry);
    }

    #[test]
    #[ignore = "requires the packaged audio codec and matching libraries"]
    fn only_intact_source_bound_aac_can_release_a_sealed_track() {
        for damage in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let id = "meeting-v2-211";
            assert!(retention::compressed::qualify(root));
            let policy = crate::settings::Settings { keep_audio: true, audio_format: retention::AudioFormat::M4aAacLc, ..Default::default() }.retention_policy();
            let mut group = Prepared::new_with_retention(root,id,&[CaptureSource::Input(None)],None,Some(policy)).unwrap();
            let key = enroll(root,&group,true,false).unwrap();
            let outcomes = group.open(|i, _, mut timeline| {
                let mut sink = group.sink(root,i,None)?;
                let format = InputFormat { sample_rate: 16000, channels: 1 };
                sink.accept(format, &[111;16384])?;
                timeline.block(format,16384,std::time::Instant::now(),None);
                let take = sink.finish()?;
                group.end_observer(i)(16384,super::super::TrackEnd::Drained);
                Ok(TrackOutcome { journal_id:id.into(), result:Ok(take),metadata_error:None })
            }).into_iter().collect::<io::Result<Vec<_>>>().unwrap();
            let jobs = group.take_archives();
            drop(group);
            seal(root,&key,&outcomes).unwrap();
            let job = format!("take-{id}");
            retention::begin_compressed_audio(root,id, SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()).unwrap();
            for (i, rx) in jobs {
                rx.recv().unwrap().unwrap().publish(root,&job,i).unwrap();
            }
            confirm(root,&key,Confirmation::ArchiveStored {ordinal:0}).unwrap();
            assert_eq!(resume(root,&key).unwrap(), Progress::Waiting);
            confirm(root,&key,Confirmation::TextDelivered).unwrap();
            if damage {
                fs::write(root.join("transcription-jobs").join(job).join("retention-v1/track-0.m4a"), b"wrong audio").unwrap();
                assert!(resume(root,&key).is_err());
                assert_eq!(Store::open(root).unwrap().recover(id).unwrap().summary().frames, 16384);
            } else {
                assert_eq!(resume(root,&key).unwrap(), Progress::Released);
            }
        }
    }

    #[test]
    fn replacing_a_sealed_wav_part_with_an_identical_copy_blocks_release() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        seal(root, &key, &outcomes).unwrap();
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        let part = root.join(format!("capture-{}.parts/part-0.wav", outcomes[1].journal_id));
        let copy = root.join("replacement.wav");
        fs::copy(&part, &copy).unwrap();
        fs::rename(copy, &part).unwrap();
        assert!(resume(root, &key).is_err(), "a different file must not inherit release permission");
        assert_eq!(Store::open(root).unwrap().discover().unwrap().len(), 2);
    }

    #[test]
    fn interrupted_part_cleanup_checks_each_surviving_file_before_retry() {
        for replace in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let (key, outcomes) = fixture(root, false, false);
            seal(root, &key, &outcomes).unwrap();
            confirm(root, &key, Confirmation::TextDelivered).unwrap();
            let (path, _, _) = key.paths(root).unwrap();
            let mut plan = read_plan(&path, &key).unwrap();
            plan.armed = true;
            save(&path, &plan).unwrap();
            let index = journal_path(root, &outcomes[0].journal_id);
            let dir = index.with_extension("parts");
            fs::rename(index, dir.join("discarded-index.ulc")).unwrap();
            let part = dir.join("part-0.wav");
            if replace {
                let copy = root.join("replacement.wav");
                fs::copy(&part, &copy).unwrap();
                fs::rename(copy, &part).unwrap();
                assert!(resume(root, &key).is_err());
                assert!(part.exists());
            } else {
                assert_eq!(resume(root, &key).unwrap(), Progress::Released);
                assert!(!dir.exists());
            }
        }
    }

    #[test]
    fn stale_keys_swapped_outcomes_and_same_size_replacement_preserve_journals() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, mut outcomes) = fixture(root, false, false);
        outcomes.swap(0, 1);
        assert!(seal(root, &key, &outcomes).is_err());
        outcomes.swap(0, 1);
        seal(root, &key, &outcomes).unwrap();
        let other = tempfile::tempdir().unwrap();
        let (foreign, _) = fixture(other.path(), false, false);
        assert!(confirm(root, &foreign, Confirmation::TextDelivered).is_err());
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        let journal = journal_path(root, &outcomes[1].journal_id);
        let replacement = root.join("replacement");
        fs::copy(&journal, &replacement).unwrap();
        fs::rename(replacement, journal).unwrap();
        assert!(resume(root, &key).is_err());
        assert_eq!(recording::discover(root).unwrap().len(), 2);
    }

    #[test]
    #[ignore = "abrupt process-exit fixture invoked by the restart test"]
    fn crash_after_unlink_fixture() {
        let root = PathBuf::from(std::env::var_os("UTTERLANE_RELEASE_TEST_ROOT").unwrap());
        let (key, outcomes) = fixture(&root, false, false);
        seal(&root, &key, &outcomes).unwrap();
        confirm(&root, &key, Confirmation::TextDelivered).unwrap();
        let (path, _, _) = key.paths(&root).unwrap();
        let mut plan = read_plan(&path, &key).unwrap();
        plan.armed = true;
        save(&path, &plan).unwrap();
        Store::open(&root)
            .unwrap()
            .discard(&outcomes[0].journal_id)
            .unwrap();
        std::process::exit(37); // exact post-unlink/pre-progress image; no graceful cleanup.
    }

    #[test]
    fn restart_finishes_armed_unlink_without_adopting_a_legacy_journal() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut legacy = recording::PcmSink::new(root, "legacy").unwrap();
        legacy
            .accept(
                InputFormat {
                    sample_rate: 8_000,
                    channels: 1,
                },
                &[55, 66],
            )
            .unwrap();
        legacy.finish().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "recording::tracks::release::tests::crash_after_unlink_fixture",
            ])
            .env("UTTERLANE_RELEASE_TEST_ROOT", root)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(37));
        let keys = pending(root).unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(
            Store::open(root).unwrap().discover().unwrap(),
            ["aux-1-meeting-101", "legacy"]
        );
        assert_eq!(resume(root, &keys[0]).unwrap(), Progress::Released);
        assert_eq!(Store::open(root).unwrap().discover().unwrap(), ["legacy"]);
    }

    #[test]
    fn damaged_permission_record_and_torn_timing_are_not_positive_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, false);
        let (path, dir, _) = key.paths(root).unwrap();
        let timing = dir.join("timing-1.jsonl");
        File::options()
            .append(true)
            .open(timing)
            .unwrap()
            .write_all(b"{")
            .unwrap();
        assert!(seal(root, &key, &outcomes).is_err());
        let encoded = fs::read_to_string(&path).unwrap();
        let damaged = encoded.replace("\"text_delivered\":false", "\"text_delivered\":true");
        assert_ne!(encoded, damaged);
        fs::write(&path, damaged).unwrap();
        assert!(resume(root, &key).is_err());
        assert_eq!(Store::open(root).unwrap().discover().unwrap().len(), 2);
    }

    #[test]
    fn an_interrupted_or_unaccounted_for_track_blocks_the_entire_group() {
        for missing in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let (key, outcomes) = fixture(root, false, false);
            let store = Store::open(root).unwrap();
            let id = &outcomes[1].journal_id;
            // Model a missing journal or a different, unsealed recording claiming the expected ID. Neither the old positive outcome nor a drained marker authorizes release.
            store.discard(id).unwrap();
            if !missing {
                let mut writer = store
                    .start(
                        id,
                        capture_store::PcmFormat {
                            sample_rate: 16000,
                            channels: 1,
                        },
                    )
                    .unwrap();
                writer.append_pcm(&[66; 32]).unwrap();
                drop(writer);
            }
            assert!(seal(root, &key, &outcomes).is_err());
            assert!(confirm(root, &key, Confirmation::TextDelivered).is_err());
            assert_eq!(resume(root, &key).unwrap(), Progress::Waiting);
            assert_eq!(store.recover(key.take_id()).unwrap().summary().frames, 32);
            if !missing {
                assert_eq!(
                    store.recover(id).unwrap().summary().state,
                    State::Interrupted
                );
            }
        }
    }

    #[test]
    fn restart_after_metadata_rename_preserves_a_new_group_at_the_old_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (key, outcomes) = fixture(root, false, true);
        seal(root, &key, &outcomes).unwrap();
        confirm(root, &key, Confirmation::TextDelivered).unwrap();
        confirm(root, &key, Confirmation::SpeakersDone).unwrap();
        let (path, dir, tomb) = key.paths(root).unwrap();
        let mut plan = read_plan(&path, &key).unwrap();
        let store = Store::open(root).unwrap();
        for outcome in &outcomes {
            store.discard(&outcome.journal_id).unwrap();
        }
        plan.next = plan.count;
        plan.purging = true;
        save(&path, &plan).unwrap();
        fs::rename(&dir, &tomb).unwrap();
        confirm(root, &key, Confirmation::SpeakersDone).expect("acknowledge the persisted speaker stage after the metadata rename");
        let new =
            Prepared::new(root, key.take_id(), &[CaptureSource::Playback(None)], None).unwrap();
        let mut sink = new.sink(root, 0, None).unwrap();
        sink.accept(
            InputFormat {
                sample_rate: 8000,
                channels: 1,
            },
            &[99; 11],
        )
        .unwrap();
        sink.finish().unwrap();
        confirm(root, &key, Confirmation::SpeakersDone).expect("acknowledge the old plan even after the name has been reused");
        assert_eq!(resume(root, &key).unwrap(), Progress::Released);
        assert_eq!(store.recover(key.take_id()).unwrap().summary().frames, 11);
        assert!(dir.join("routes.json").is_file());
    }
}
