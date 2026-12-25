//! Independent live routes. Journals use the ordinary capture store and are recoverable even if the group metadata is lost. Only the first selected route feeds live recognition.

#[path = "tracks/release.rs"]
pub mod release;

use super::{
    CaptureArchive, CaptureSource, HourlyReminder, InputError, InputFormat, InputStatus, PcmSink,
    RecordingAwareness, RunningTake, Take, publish_new,
};
use crate::retention::RetentionPolicy;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FOLDER_PREFIX: &str = "trackset-";
pub const MAX_ROUTES: usize = 16;
pub const MAX_LABEL: usize = 1024;

#[derive(Serialize, Deserialize)]
#[serde(remote = "CaptureSource")]
enum SourceRecord {
    Input(Option<String>),
    Playback(Option<String>),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TrackRoute {
    pub journal_id: String,
    #[serde(with = "SourceRecord")]
    pub source: CaptureSource,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TrackReceipt {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub one_speaker: bool,
    /// True when this capture ran the live streaming transcription session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub streamed_live: bool,
    version: u8,
    pub take_id: String,
    pub started_unix_ms: u64,
    pub language: Option<String>,
    /// Order is the user's Start snapshot; ordinal zero is the sole recognition route.
    pub tracks: Vec<TrackRoute>,
}

fn invalid(detail: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, detail)
}

fn group_dir(root: &Path, id: &str) -> io::Result<PathBuf> {
    // Reserve room within the store's 100-byte limit for the generated auxiliary IDs. A group ID cannot impersonate another group's auxiliary journal.
    if id.is_empty()
        || id.len() > 90
        || id.starts_with("aux-")
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(invalid("invalid track group ID"));
    }
    Ok(root.join(format!("{FOLDER_PREFIX}{id}")))
}

fn journal_id(id: &str, index: usize) -> String {
    if index == 0 {
        id.to_owned()
    } else {
        format!("aux-{index}-{id}")
    }
}

fn validate(receipt: &TrackReceipt, id: &str) -> io::Result<()> {
    if !matches!(receipt.version, 1 | 2)
        || receipt.take_id != id
        || !(1..=MAX_ROUTES).contains(&receipt.tracks.len())
        || receipt
            .language
            .as_ref()
            .is_some_and(|s| s.len() > MAX_LABEL)
    {
        return Err(invalid("invalid track receipt header or route count"));
    }
    for (i, track) in receipt.tracks.iter().enumerate() {
        let name = match &track.source {
            CaptureSource::Input(n) | CaptureSource::Playback(n) => n,
        };
        if track.journal_id != journal_id(id, i)
            || name
                .as_ref()
                .is_some_and(|s| s.trim().is_empty() || s.len() > MAX_LABEL)
            || receipt.tracks[..i].iter().any(|t| t.source == track.source)
        {
            return Err(invalid("invalid or duplicate track route"));
        }
    }
    Ok(())
}

fn check_dir(dir: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(invalid("invalid track group directory"));
    }
    Ok(())
}

// The capture store separately protects create_new and append ownership. This lock closes the earlier gap between freezing route names and creating their journals on the first real blocks.
fn namespace_lock(root: &Path) -> io::Result<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".track-names.lock"))?;
    lock.lock()?;
    Ok(lock)
}

pub(super) fn guard_standalone(root: &Path, id: &str) -> io::Result<File> {
    let lock = namespace_lock(root)?;
    let group_id = id
        .strip_prefix("aux-")
        .and_then(|rest| rest.split_once('-'))
        .map_or(id, |(_, group)| group);
    if let Ok(dir) = group_dir(root, group_id)
        && dir.try_exists()?
    {
        let receipt = load_receipt(root, group_id)?;
        if receipt.tracks.iter().any(|t| t.journal_id == id) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "journal ID is reserved for an existing track group",
            ));
        }
    }
    Ok(lock)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_file() || info.len() > 256 * 1024 {
        return Err(invalid("invalid track receipt file"));
    }
    Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
}

fn publish(path: &Path, value: &impl Serialize) -> io::Result<()> {
    publish_new(path, |file| Ok(serde_json::to_writer(file, value)?))
}

pub fn load_receipt(root: &Path, id: &str) -> io::Result<TrackReceipt> {
    let dir = group_dir(root, id)?;
    check_dir(&dir)?;
    let receipt = read_json(&dir.join("routes.json"))?;
    validate(&receipt, id)?;
    Ok(receipt)
}

/// Return IDs independently of the readability of each group's metadata. `recording::discover` remains the independent source of verified journal evidence.
pub fn discover_receipts(root: &Path) -> io::Result<Vec<String>> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name.to_str().and_then(|s| s.strip_prefix(FOLDER_PREFIX))
            && group_dir(root, id).is_ok()
            && entry.file_type()?.is_dir()
        {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    Ok(ids)
}

fn micros(elapsed: Duration) -> u64 {
    elapsed.as_micros().try_into().unwrap_or(u64::MAX)
}

/// These are host delivery observations, never hardware alignment points or evidence of the duration of missing audio.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum TimingEvent {
    FirstBlock {
        callback_us: u64,
        frames: u64,
        sample_rate: u32,
        channels: u16,
        endpoint: Option<String>,
    },
    DeliveryGap {
        after_frames: u64,
        previous_callback_us: u64,
        callback_us: u64,
    },
    LastBlock {
        callback_us: u64,
        accepted_frames: u64,
    },
    Incomplete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum TrackEnd {
    Drained,
    OpenFailed,
    NoFrames,
    InputFailed,
    StorageFailed,
    Overrun,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EndReceipt {
    pub observed_us: u64,
    pub accepted_frames: u64,
    pub cause: TrackEnd,
}

fn checked_track_dir(root: &Path, id: &str, index: usize) -> io::Result<PathBuf> {
    if index >= load_receipt(root, id)?.tracks.len() {
        return Err(invalid("unknown track"));
    }
    group_dir(root, id)
}

/// Absence means no durable end observation (including a crash), not zero audio. `Drained` alone is not an explicit Stop journal marker.
pub fn read_end(root: &Path, id: &str, index: usize) -> io::Result<Option<EndReceipt>> {
    let path = checked_track_dir(root, id, index)?.join(format!("end-{index}.json"));
    match read_json(&path) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Read only the first timing observation; listing a completed take must not scan its recording or full timing log.
pub(crate) fn first_timing(root: &Path, id: &str, index: usize) -> io::Result<TimingEvent> {
    let path = checked_track_dir(root, id, index)?.join(format!("timing-{index}.jsonl"));
    if !fs::symlink_metadata(&path)?.is_file() {
        return Err(invalid("invalid timing file"));
    }
    let mut line = Vec::new();
    BufReader::new(File::open(path)?).take(16 * 1024).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(invalid("missing first timing entry"));
    }
    Ok(serde_json::from_slice(&line)?)
}

/// Replay the valid timing prefix in bounded memory. Returns false for a torn final entry. Missing timing does not invalidate a single audio frame.
pub fn visit_timing(
    root: &Path,
    id: &str,
    index: usize,
    mut visit: impl FnMut(TimingEvent) -> io::Result<()>,
) -> io::Result<bool> {
    let path = checked_track_dir(root, id, index)?.join(format!("timing-{index}.jsonl"));
    let info = match fs::symlink_metadata(&path) {
        Ok(info) => info,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e),
    };
    if !info.is_file() {
        return Err(invalid("invalid timing file"));
    }
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut reader).take(16 * 1024).read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(true);
        }
        if line.last() != Some(&b'\n') {
            if n == 16 * 1024 {
                return Err(invalid("oversized timing entry"));
            }
            return Ok(false);
        }
        visit(serde_json::from_slice(&line)?)?;
    }
}

/// Metadata for a single verified recovery journal, never inferred from its name or another route's clock.
#[cfg(feature = "workspace-ui")]
pub fn recovery_description(root: &Path, group: &str, take: &Take) -> Option<String> {
    let receipt = load_receipt(root, group).ok()?;
    let ordinal = receipt.tracks.iter().position(|track| track.journal_id == take.id)?;
    let (kind, selected) = match &receipt.tracks[ordinal].source {
        CaptureSource::Input(label) => ("Microphone", label),
        CaptureSource::Playback(label) => ("Computer playback", label),
    };
    let mut endpoint = None;
    let mut previous = None;
    let mut last_block = false;
    let mut last_gap = None;
    let mut gap_count = 0_u64;
    let timing = take.summary.filter(|summary| summary.frames > 0).is_some_and(|summary| {
        visit_timing(root, group, ordinal, |event| {
            match event {
                TimingEvent::FirstBlock { callback_us, frames, sample_rate, channels, endpoint: label }
                    if previous.is_none() && frames > 0 && frames <= summary.frames
                        && sample_rate == summary.format.sample_rate && channels == summary.format.channels =>
                {
                    previous = Some((frames, callback_us));
                    endpoint = label.filter(|label| !label.trim().is_empty() && label.len() <= MAX_LABEL);
                }
                TimingEvent::DeliveryGap { after_frames, previous_callback_us, callback_us }
                    if !last_block && previous.is_some_and(|(frames, at)| frames <= after_frames && at <= previous_callback_us)
                        && previous_callback_us < callback_us && after_frames < summary.frames =>
                {
                    previous = Some((after_frames, callback_us));
                    last_gap = Some(after_frames);
                    gap_count += 1;
                }
                TimingEvent::LastBlock { callback_us, accepted_frames }
                    if !last_block && accepted_frames == summary.frames
                        && previous.is_some_and(|(_, at)| at <= callback_us) =>
                {
                    last_block = true;
                }
                _ => return Err(invalid("incomplete or inconsistent recovery timing")),
            }
            Ok(())
        }).unwrap_or(false)
    });

    let source = if let Some(label) = endpoint {
        format!("{kind} — {label}")
    } else if let Some(label) = selected {
        format!("{kind} — {label} (selected)")
    } else {
        format!("{kind} (default route; device unknown)")
    };
    let started = i64::try_from(receipt.started_unix_ms).ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .filter(|_| receipt.started_unix_ms != 0)
        .map_or_else(|| "unknown".to_owned(), |instant| instant.format("%Y-%m-%d %H:%M:%S UTC").to_string());
    let complete_timing = timing && last_block && take.evidence == super::Evidence::Completed;
    let gaps = if let Some(frames) = last_gap {
        let rate = u128::from(take.summary?.format.sample_rate);
        let millis = u128::from(frames) * 1000 / rate;
        format!(
            "{gap_count} observed delivery gap{} · last after {}:{:02}.{:03} of confirmed audio · missing time unknown{}",
            if gap_count == 1 { "" } else { "s" }, millis / 60_000, millis / 1_000 % 60, millis % 1_000,
            if complete_timing { "" } else { " · timing incomplete" },
        )
    } else if !complete_timing {
        "Gaps unknown".to_owned()
    } else {
        "No delivery gaps recorded".to_owned()
    };
    Some(format!("Source: {source} · Started: {started} · {gaps}"))
}

type TimedObservation = (usize, TimingEvent);

struct Timeline {
    epoch: Instant,
    index: usize,
    sender: SyncSender<TimedObservation>,
    issue: Arc<OnceLock<String>>,
    last: Option<Instant>,
    frames: u64,
}

impl Timeline {
    fn send(&self, event: TimingEvent) {
        if self.sender.try_send((self.index, event)).is_err() {
            let _ = self
                .issue
                .set("Timing observations incomplete; audio capture continued.".into());
        }
    }

    fn block(&mut self, format: InputFormat, frames: u64, at: Instant, endpoint: Option<&str>) {
        if self.issue.get().is_some() {
            return;
        }
        let offset = |at: Instant| micros(at.saturating_duration_since(self.epoch));
        let event = match self.last {
            None => Some(TimingEvent::FirstBlock {
                callback_us: offset(at),
                frames,
                sample_rate: format.sample_rate,
                channels: format.channels,
                endpoint: endpoint.filter(|s| s.len() <= MAX_LABEL).map(str::to_owned),
            }),
            // Do not report normal packet duration or small scheduling jitter as a discontinuity. A delivery hiatus can include buffering; never synthesize silence for it.
            Some(last)
                if at.saturating_duration_since(last)
                    > Duration::from_millis(250)
                        + Duration::from_secs_f64(
                            frames as f64 / f64::from(format.sample_rate),
                        ) =>
            {
                Some(TimingEvent::DeliveryGap {
                    after_frames: self.frames,
                    previous_callback_us: offset(last),
                    callback_us: offset(at),
                })
            }
            Some(_) => None,
        };
        if let Some(event) = event {
            self.send(event);
        }
        self.last = Some(at);
        self.frames += frames;
    }
}

impl Drop for Timeline {
    fn drop(&mut self) {
        if self.issue.get().is_none()
            && let Some(last) = self.last
        {
            self.send(TimingEvent::LastBlock {
                callback_us: micros(last.saturating_duration_since(self.epoch)),
                accepted_frames: self.frames,
            });
        }
    }
}

fn write_observation(dir: &Path, index: usize, event: &TimingEvent) -> io::Result<()> {
    let path = dir.join(format!("timing-{index}.jsonl"));
    let first = matches!(event, TimingEvent::FirstBlock { .. });
    let mut options = File::options();
    options.append(true).create_new(first);
    if matches!(event, TimingEvent::Incomplete) {
        options.create(true);
    }
    let mut file = options.open(path)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    file.write_all(&line)?;
    file.sync_data()?;
    #[cfg(unix)]
    if first {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

struct Prepared {
    compress: bool,
    archives: std::sync::Mutex<Vec<crate::retention::compressed::PendingTrack>>,
    dir: PathBuf,
    _owner: File,
    epoch: Instant,
    wall: SystemTime,
    receipt: TrackReceipt,
    issues: Vec<Arc<OnceLock<String>>>,
    observations: Option<SyncSender<TimedObservation>>,
    timing_worker: Option<thread::JoinHandle<()>>,
}

impl Prepared {
    fn new(
        root: &Path,
        id: &str,
        sources: &[CaptureSource],
        language: Option<&str>,
    ) -> io::Result<Self> {
        Self::new_with_retention(root, id, sources, language, None)
    }

    fn new_with_retention(
        root: &Path,
        id: &str,
        sources: &[CaptureSource],
        language: Option<&str>,
        retention: Option<RetentionPolicy>,
    ) -> io::Result<Self> {
        Self::new_with_capture_choices(root, id, sources, language, retention, false, false)
    }

    fn new_with_capture_choices(
        root: &Path,
        id: &str,
        sources: &[CaptureSource],
        language: Option<&str>,
        retention: Option<RetentionPolicy>,
        one_speaker: bool,
        streamed_live: bool,
    ) -> io::Result<Self> {
        let dir = group_dir(root, id)?;
        if !(1..=MAX_ROUTES).contains(&sources.len()) {
            return Err(invalid("a group requires 1–16 distinct routes"));
        }
        let wall = SystemTime::now();
        let epoch = Instant::now();
        let receipt = TrackReceipt {
            one_speaker,
            streamed_live,
            version: if retention.is_some() { 2 } else { 1 },
            take_id: id.to_owned(),
            started_unix_ms: wall
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_millis()
                .try_into()
                .map_err(io::Error::other)?,
            language: language.map(str::to_owned),
            tracks: sources
                .iter()
                .enumerate()
                .map(|(i, s)| TrackRoute {
                    journal_id: journal_id(id, i),
                    source: s.clone(),
                })
                .collect(),
        };
        validate(&receipt, id)?;
        let document = match retention {
            Some(policy) => super::capture_consent::route_document(&receipt, policy)?,
            None => serde_json::to_value(&receipt)?,
        };
        let _namespace = namespace_lock(root)?;
        for track in &receipt.tracks {
            match fs::symlink_metadata(root.join(format!("capture-{}.ulc", track.journal_id))) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "track journal already exists",
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        fs::create_dir(&dir)?;
        #[cfg(unix)]
        File::open(root)?.sync_all()?;
        let owner = File::create_new(dir.join("owner.lock"))?;
        owner.try_lock()?;
        publish(&dir.join("routes.json"), &document)?;
        // One bounded metadata queue for the whole group. Even a stalled timing filesystem cannot block a device callback or a journal writer. Mapping is already durable before opening a device.
        let issues: Vec<_> = sources
            .iter()
            .map(|_| Arc::new(OnceLock::<String>::new()))
            .collect();
        let (sender, pending) = mpsc::sync_channel::<TimedObservation>(MAX_ROUTES * 4);
        let output = dir.clone();
        let problems = issues.clone();
        let timing_worker = thread::Builder::new()
            .name("track-timing".into())
            .spawn(move || {
                let mut damaged = vec![false; problems.len()];
                for (index, event) in pending {
                    if !damaged[index]
                        && let Err(e) = write_observation(&output, index, &event)
                    {
                        damaged[index] = true;
                        let _ = problems[index].set(e.to_string());
                    }
                }
                for (index, issue) in problems.iter().enumerate() {
                    if issue.get().is_some() && !damaged[index] {
                        let _ = write_observation(&output, index, &TimingEvent::Incomplete);
                    }
                }
            })
            .ok();
        Ok(Self {
            compress: retention.is_some_and(|p| p.audio.is_some() && p.audio_format == crate::retention::AudioFormat::M4aAacLc) && crate::retention::compressed::available(),
            archives: Default::default(),
            dir,
            _owner: owner,
            epoch,
            wall,
            receipt,
            issues,
            observations: Some(sender),
            timing_worker,
        })
    }

    fn finish_timing(&mut self) {
        drop(self.observations.take());
        if let Some(worker) = self.timing_worker.take()
            && worker.join().is_err()
        {
            for issue in &self.issues {
                let _ = issue.set("Timing writer stopped unexpectedly.".into());
            }
        }
    }

    fn sink(
        &self,
        root: &Path,
        index: usize,
        selection: Option<crate::transcription::EngineSelection>,
    ) -> io::Result<PcmSink> {
        let mut sink = PcmSink::with_selection(
            root,
            &self.receipt.tracks[index].journal_id,
            selection,
        )?;
        sink.standalone_root = None;
        if self.compress {
            let (result, cancel, pending) = crate::retention::compressed::pending_archive();
            let ordinal = index as u16;
            sink.archive = Some(CaptureArchive {
                root: root.to_owned(),
                job: format!("take-{}", self.receipt.take_id),
                ordinal,
                result,
                cancel,
            });
            self.archives.lock().unwrap().push((ordinal, pending));
        }
        Ok(sink)
    }

    fn take_archives(&mut self) -> Vec<crate::retention::compressed::PendingTrack> {
        std::mem::take(self.archives.get_mut().unwrap())
    }

    fn end_observer(&self, index: usize) -> impl FnOnce(u64, TrackEnd) + Send + 'static {
        let path = self.dir.join(format!("end-{index}.json"));
        let issue = self.issues[index].clone();
        let epoch = self.epoch;
        move |accepted_frames, cause| {
            let end = EndReceipt {
                observed_us: micros(epoch.elapsed()),
                accepted_frames,
                cause,
            };
            if let Err(e) = publish(&path, &end)
                && e.kind() != io::ErrorKind::AlreadyExists
            {
                let _ = issue.set(e.to_string());
            }
        }
    }

    /// Open devices concurrently, retaining the requested ordinal even if another opener finishes first or fails.
    fn open<H: Send>(
        &self,
        open: impl Fn(usize, &TrackRoute, Timeline) -> io::Result<H> + Sync,
    ) -> Vec<io::Result<H>> {
        thread::scope(|scope| {
            let workers: Vec<_> = self
                .receipt
                .tracks
                .iter()
                .enumerate()
                .map(|(index, route)| {
                    let timeline = Timeline {
                        epoch: self.epoch,
                        index,
                        sender: self.observations.as_ref().unwrap().clone(),
                        issue: self.issues[index].clone(),
                        last: None,
                        frames: 0,
                    };
                    let open = &open;
                    thread::Builder::new()
                        .name(format!("track-open-{index}"))
                        .spawn_scoped(scope, move || open(index, route, timeline))
                })
                .collect();
            workers
                .into_iter()
                .enumerate()
                .map(|(index, worker)| {
                    let result = worker.and_then(|w| {
                        w.join()
                            .map_err(|_| io::Error::other("track opener panicked"))?
                    });
                    if result.is_err() {
                        self.end_observer(index)(0, TrackEnd::OpenFailed);
                    }
                    result
                })
                .collect()
        })
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        self.finish_timing();
    }
}

pub struct TrackStatus {
    pub journal_id: String,
    pub source: CaptureSource,
    pub status: InputStatus,
    pub accepted_frames: u64,
    pub metadata_error: Option<String>,
}

pub struct TrackOutcome {
    pub journal_id: String,
    pub result: io::Result<Take>,
    pub metadata_error: Option<String>,
}

#[must_use = "dropping the group ends all capture; call stop to seal and inspect each track"]
pub struct MultiTrackTake {
    handles: Vec<io::Result<RunningTake>>,
    group: Prepared,
    reminder: HourlyReminder,
}

#[derive(Clone, Copy, Default)]
pub struct CaptureBehavior {
    pub one_speaker: bool,
    pub live_join_mode: crate::settings::LiveJoinMode,
}

impl MultiTrackTake {
    /// Call off the GUI thread. Startup joins device setup, not first samples. A valid group returns all per-route results, even when no requested device could open.
    pub fn start(
        root: &Path,
        id: &str,
        sources: Vec<CaptureSource>,
    ) -> io::Result<Self> {
        let group = Prepared::new(
            root,
            id,
            &sources,
            None,
        )?;
        Self::open_group(
            root,
            group,
            None,
            None,
            None,
            crate::settings::LiveJoinMode::default(),
        )
    }

    /// Publish retention and the ordered routes in the same create-only operation, before any device can deliver a frame. The language is frozen even when no model is ready.
    pub fn start_with_retention(
        root: &Path,
        id: &str,
        sources: Vec<CaptureSource>,
        selection: Option<crate::transcription::EngineSelection>,
        language: Option<&str>,
        retention: RetentionPolicy,
    ) -> io::Result<Self> {
        Self::start_with_retention_and_live_text(root, id, sources, selection, language, retention, None)
    }

    /// An optional Home preview receives committed primary segments in order, without polling or reopening the audio journal.
    pub fn start_with_retention_and_live_text(
        root: &Path,
        id: &str,
        sources: Vec<CaptureSource>,
        selection: Option<crate::transcription::EngineSelection>,
        language: Option<&str>,
        retention: RetentionPolicy,
        live_text: Option<std::sync::mpsc::Sender<String>>,
    ) -> io::Result<Self> {
        Self::start_with_live_recognition(root, id, sources, selection, language, retention, live_text, None)
    }

    pub fn start_with_live_recognition(
        root: &Path,
        id: &str,
        sources: Vec<CaptureSource>,
        selection: Option<crate::transcription::EngineSelection>,
        language: Option<&str>,
        retention: RetentionPolicy,
        live_text: Option<std::sync::mpsc::Sender<String>>,
        speakers: Option<crate::live_speakers::CaptureSpeakers>,
    ) -> io::Result<Self> {
        Self::start_with_speaker_behavior(root, id, sources, selection, language, retention, live_text, speakers, false)
    }

    /// Freeze the declared speaker choice with the route and retention receipt before opening input.
    pub fn start_with_speaker_behavior(
        root: &Path,
        id: &str,
        sources: Vec<CaptureSource>,
        selection: Option<crate::transcription::EngineSelection>,
        language: Option<&str>,
        retention: RetentionPolicy,
        live_text: Option<std::sync::mpsc::Sender<String>>,
        speakers: Option<crate::live_speakers::CaptureSpeakers>,
        one_speaker: bool,
    ) -> io::Result<Self> {
        let behavior = CaptureBehavior { one_speaker, ..CaptureBehavior::default() };
        Self::start_with_behavior(root, id, sources, selection, language, retention, live_text, speakers, behavior)
    }

    pub fn start_with_behavior(
        root: &Path,
        id: &str,
        sources: Vec<CaptureSource>,
        selection: Option<crate::transcription::EngineSelection>,
        language: Option<&str>,
        retention: RetentionPolicy,
        live_text: Option<std::sync::mpsc::Sender<String>>,
        speakers: Option<crate::live_speakers::CaptureSpeakers>,
        behavior: CaptureBehavior,
    ) -> io::Result<Self> {
        let group = Prepared::new_with_capture_choices(
            root,
            id,
            &sources,
            language,
            Some(retention),
            behavior.one_speaker,
            selection.is_some(),
        )?;
        let speakers = if behavior.one_speaker { None } else { speakers };
        Self::open_group(
            root,
            group,
            selection,
            live_text,
            speakers,
            behavior.live_join_mode,
        )
    }

    fn open_group(
        root: &Path,
        group: Prepared,
        selection: Option<crate::transcription::EngineSelection>,
        live_text: Option<std::sync::mpsc::Sender<String>>,
        speakers: Option<crate::live_speakers::CaptureSpeakers>,
        live_join_mode: crate::settings::LiveJoinMode,
    ) -> io::Result<Self> {
        let speakers = std::sync::Mutex::new(speakers);
        let handles = group.open(|index, route, mut timeline| {
            let ended = group.end_observer(index);
            let selection = if index == 0 { selection.clone() } else { None };
            let mut sink = group.sink(root, index, selection)?;
            if index == 0 {
                sink = sink.with_live_join_mode(live_join_mode);
                sink.live_text = live_text.clone();
                if let Some(speakers) = speakers.lock().unwrap().take() {
                    sink.attach_live_speakers(speakers);
                }
            }
            RunningTake::start_observed(
                sink,
                route.source.clone(),
                move |format, frames, at, endpoint| timeline.block(format, frames, at, endpoint),
                move |frames, error| {
                    ended(
                        frames,
                        match error {
                            None => TrackEnd::Drained,
                            Some(InputError::Overrun) => TrackEnd::Overrun,
                            Some(InputError::Consumer(_)) => TrackEnd::StorageFailed,
                            Some(InputError::NoFrames) => TrackEnd::NoFrames,
                            Some(InputError::Input(_)) => TrackEnd::InputFailed,
                        },
                    )
                },
            )
        });
        Ok(Self {
            group,
            handles,
            reminder: HourlyReminder::default(),
        })
    }

    pub fn receipt(&self) -> &TrackReceipt {
        &self.group.receipt
    }

    pub fn take_archives(&mut self) -> Vec<crate::retention::compressed::PendingTrack> {
        self.group.take_archives()
    }

    /// Attach an optional live speaker session to the primary recognition route
    /// at the exact current committed audio boundary.
    pub fn attach_live_speakers_at_current(
        &mut self,
        speakers: crate::live_speakers::CaptureSpeakers,
        result: &mut crate::live_speakers::LiveSpeakerResult,
    ) -> io::Result<u64> {
        let primary = self
            .handles
            .first_mut()
            .and_then(|handle| handle.as_mut().ok())
            .ok_or_else(|| io::Error::other("The primary capture route is unavailable."))?;
        primary.attach_live_speakers_at_current(speakers, result)
    }

    /// Stop feeding speaker audio at the current switch boundary and return the
    /// exact take-clock cutoff used for both audio and words.
    pub fn end_live_speakers_at_current(&mut self) -> io::Result<u64> {
        let primary = self
            .handles
            .first_mut()
            .and_then(|handle| handle.as_mut().ok())
            .ok_or_else(|| io::Error::other("The primary capture route is unavailable."))?;
        primary.end_live_speakers_at_current()
    }

    /// Share the primary take's committed live word clock with a live speaker
    /// result so segmented finalization can align labels to verified positions.
    pub fn bind_live_speaker_transcript(
        &mut self,
        result: &mut crate::live_speakers::LiveSpeakerResult,
    ) {
        if let Some(primary) = self.primary() {
            primary.bind_live_speaker_transcript(result);
        }
    }

    pub fn live_position_ms(&self) -> Option<u64> {
        self.primary()
            .and_then(|primary| primary.live_position_ms().ok())
    }

    pub fn primary(&self) -> Option<&RunningTake> {
        self.handles.first()?.as_ref().ok()
    }

    pub fn statuses(&self) -> Vec<TrackStatus> {
        self.handles
            .iter()
            .enumerate()
            .map(|(index, handle)| {
                let route = &self.group.receipt.tracks[index];
                let (status, accepted_frames) = match handle {
                    Ok(h) => (h.status(), h.accepted_frames()),
                    Err(e) => (InputStatus::Failed(InputError::Input(e.to_string())), 0),
                };
                TrackStatus {
                    journal_id: route.journal_id.clone(),
                    source: route.source.clone(),
                    status,
                    accepted_frames,
                    metadata_error: self.group.issues[index].get().cloned(),
                }
            })
            .collect()
    }

    pub fn status(&self) -> InputStatus {
        // A live route failing is more relevant than another route that never opened.
        let opened = self.handles.iter().flatten().map(RunningTake::status_and_failure_time);
        let unopened = self.handles.iter().filter_map(|track| track.as_ref().err()).map(|error| {
            (InputStatus::Failed(error.get_ref().and_then(|cause| cause.downcast_ref::<InputError>())
                .cloned().unwrap_or_else(|| InputError::Input(error.to_string()))), None)
        });
        utterlane_audio_input::group_status(opened.chain(unopened))
    }

    pub fn has_failed_route(&self) -> bool {
        self.handles.iter().any(|route| route.as_ref().map_or(true, |take| matches!(take.status(), InputStatus::Failed(_))))
    }

    pub fn has_accepted_audio(&self) -> bool {
        self.handles.iter().flatten().any(|take| take.accepted_frames() > 0)
    }

    /// Meter and word warnings always describe the recognition route, never samples from a substitute source.
    pub fn awareness(&self) -> RecordingAwareness {
        self.primary()
            .map(RunningTake::awareness)
            .unwrap_or_default()
    }

    pub fn take_hourly_reminder(&mut self, enabled: bool) -> Option<u64> {
        if self.status() != InputStatus::Ready {
            return None;
        }
        self.reminder.poll(
            self.group
                .epoch
                .elapsed()
                .max(self.group.wall.elapsed().unwrap_or_default()),
            enabled,
        )
    }

    fn signal_stop(&self) {
        for handle in self.handles.iter().filter_map(|h| h.as_ref().ok()) {
            handle.input.request_stop();
        }
    }

    /// Close every native route before awaiting any one of them. Ownership of the stopped group's writers stays with this handle until `stop` drains and finalizes it on a worker.
    pub fn release_devices(&self) -> io::Result<()> {
        self.signal_stop();
        for handle in self.handles.iter().filter_map(|h| h.as_ref().ok()) {
            handle
                .input
                .wait_for_device_release()
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    /// Stop all devices before joining any slow storage drain. Failed rows retain their journal prefix; inspect that exact journal ID. No route substitutes for the primary recognition input.
    pub fn stop(mut self) -> Vec<TrackOutcome> {
        self.signal_stop();
        // Every route reaches its own PCM EOF before the primary waits on a recognition backlog.
        let sinks: Vec<_> = std::mem::take(&mut self.handles)
            .into_iter()
            .map(|handle| handle.and_then(RunningTake::stop_sink))
            .collect();
        let results: Vec<_> = sinks.into_iter().map(|sink| sink.and_then(PcmSink::finish)).collect();
        self.group.finish_timing();
        results
            .into_iter()
            .enumerate()
            .map(|(index, result)| TrackOutcome {
                journal_id: self.group.receipt.tracks[index].journal_id.clone(),
                result,
                metadata_error: self.group.issues[index].get().cloned(),
            })
            .collect()
    }
}

impl Drop for MultiTrackTake {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

/// Delete only private route/timing metadata after every associated journal has independently expired or been explicitly discarded. This never deletes audio and cannot run while a group owns the receipt.
pub fn discard_receipt(root: &Path, id: &str) -> io::Result<()> {
    let _namespace = namespace_lock(root)?;
    let dir = group_dir(root, id)?;
    check_dir(&dir)?;
    let owner = File::open(dir.join("owner.lock"))?;
    owner.try_lock()?;
    let receipt = load_receipt(root, id)?;
    for track in &receipt.tracks {
        if root
            .join(format!("capture-{}.ulc", track.journal_id))
            .try_exists()?
        {
            return Err(io::Error::other(
                "retain the route receipt while track journals remain",
            ));
        }
    }
    for index in 0..receipt.tracks.len() {
        for name in [format!("end-{index}.json"), format!("timing-{index}.jsonl")] {
            match fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                result => result?,
            }
        }
    }
    fs::remove_file(dir.join("routes.json"))?;
    fs::remove_file(dir.join("owner.lock"))?;
    drop(owner);
    fs::remove_dir(dir)?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::{self, InputFormat, PcmSink};
    use std::sync::Barrier;

    #[test]
    #[ignore = "run beside the qualified packaged codec and libraries"]
    fn live_aac_tracks_require_their_own_pcm_and_unexpired_consent() {
        use crate::{retention, settings::Settings, transcription::JobResult};
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let id = "meeting-v2-777";
        assert!(retention::compressed::qualify(root));
        let policy = Settings {
            keep_audio: true,
            audio_retention: retention::RetentionWindow::OneHour,
            audio_format: retention::AudioFormat::M4aAacLc,
            ..Default::default()
        }.retention_policy();
        let mut group = Prepared::new_with_retention(root, id, &[
            CaptureSource::Input(None), CaptureSource::Input(Some("second".into())), CaptureSource::Input(Some("third".into())),
        ], None, Some(policy)).unwrap();
        let mut sinks: Vec<_> = (0..3).map(|i| group.sink(root, i, None).unwrap()).collect();
        let frames = 123_457usize;
        for (i, sink) in sinks.iter_mut().enumerate() {
            let samples: Vec<_> = (0..frames).map(|n| (12000. * ((n as f64) * (0.11 + (i / 2) as f64)).sin()) as i16).collect();
            for block in samples.chunks(3200) {
                sink.accept(InputFormat { channels: 1, sample_rate: 16000 }, block).unwrap();
            }
        }
        let jobs = group.take_archives();
        assert_eq!(jobs.len(), 3, "each track has an independent encoder before Stop");
        // Track 2 remains live throughout publication and expiry of track 0. Track 1 is sealed, so it can reveal a wrong source digest rather than a busy-reader error.
        sinks.remove(0).finish().unwrap();
        sinks.remove(0).finish().unwrap();
        let job = format!("take-{id}");
        let folder = root.join("transcription-jobs").join(&job);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        retention::begin_compressed_audio(root, id, now).unwrap();
        let mut jobs = jobs.into_iter();
        let (ordinal, first) = jobs.next().unwrap();
        assert_eq!(ordinal, 0);
        let mut first = first.recv().unwrap().unwrap();
        assert_eq!(first.publish(root, &job, 1).unwrap_err().kind(), io::ErrorKind::InvalidData, "identical audio does not transfer ownership between tracks");
        assert!(retention::open_audio(root,&job,1,now).unwrap().is_none());
        assert_eq!(first.publish(root,&job,0).unwrap(), retention::ArchiveOutcome::Stored);
        let file = retention::open_audio(root,&job,0,now).unwrap().unwrap();
        let size = file.metadata().unwrap().len();
        drop(file);
        assert!(size < frames as u64 * 2);
        assert!(!retention::status(root,&job,now).unwrap().unwrap().completed, "audio publication is independent of transcription");
        assert!(!folder.join("job.json").exists());
        retention::publish_result(root, &job, policy, now+100, &JobResult { raw:"fixture".into(),corrected:"fixture".into(),recovery_warning:None }).unwrap();
        eprintln!("123457 frames · mono 16000 Hz · WAV {} bytes · M4A {} bytes", frames*2+44, size);
        retention::expire(root,&job,now+3600).unwrap();
        sinks.remove(0).finish().unwrap();
        for (i, pending) in jobs {
            assert_eq!(pending.recv().unwrap().unwrap().publish(root,&job,i).unwrap(), retention::ArchiveOutcome::NotRetained);
        }
        assert!(retention::open_audio(root,&job,0,now).unwrap().is_none());
        assert!(retention::read_text(root,&job,now+3600).unwrap().is_some(), "text has its own publication clock");
        for route in &group.receipt.tracks {
            assert_eq!(recording::inspect(root,&route.journal_id).unwrap().summary.unwrap().frames, frames as u64);
        }
    }

    #[test]
    #[ignore = "requires the packaged audio codec and matching libraries"]
    fn unsupported_aac_layout_preserves_every_lossless_frame() {
        use crate::{retention, settings::Settings};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(retention::compressed::qualify(root));
        let policy = Settings { keep_audio:true, audio_format:retention::AudioFormat::M4aAacLc,..Default::default() }.retention_policy();
        let id = "meeting-v2-888";
        let mut group = Prepared::new_with_retention(root,id,&[CaptureSource::Input(None)],None,Some(policy)).unwrap();
        let mut capture = group.sink(root,0,None).unwrap();
        let format = InputFormat { channels:9, sample_rate:48000 };
        for _ in 0..5 { capture.accept(format,&[234;900]).unwrap(); }
        capture.finish().unwrap();
        assert!(group.take_archives().remove(0).1.recv().unwrap().is_err());
        let mut wav = File::create(root.join("verified.wav")).unwrap();
        recording::write_wav(root,id,&mut wav).unwrap();
        assert_eq!(&fs::read(root.join("verified.wav")).unwrap()[44..], 234i16.to_le_bytes().repeat(4500));
    }

    #[test]
    #[ignore = "requires the packaged audio codec and matching libraries"]
    fn overlapping_live_encoders_cannot_republish_a_discarded_take() {
        use crate::{retention, settings::Settings};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(retention::compressed::qualify(root));
        let policy = Settings {
            audio_format: retention::AudioFormat::M4aAacLc,
            ..Default::default()
        }.retention_policy();
        let route = [CaptureSource::Input(None)];
        let mut early = Prepared::new_with_retention(root, "meeting-v2-610", &route, None, Some(policy)).unwrap();
        let mut late = Prepared::new_with_retention(root, "meeting-v2-611", &route, None, Some(policy)).unwrap();
        let mut first = early.sink(root, 0, None).unwrap();
        let mut second = late.sink(root, 0, None).unwrap();
        let format = InputFormat { channels: 1, sample_rate: 16000 };
        let feed = |sink: &mut PcmSink, frames: usize, frequency: f64| {
            let pcm: Vec<_> = (0..frames).map(|i| (9000. * (i as f64 * frequency).sin()) as i16).collect();
            sink.accept(format, &pcm).unwrap();
        };
        feed(&mut first, 56_981, 0.11);
        feed(&mut second, 48_011, 0.21);
        let (_, discard_pending) = early.take_archives().remove(0);
        let (_, keep_pending) = late.take_archives().remove(0);
        first.finish().unwrap();
        let mut discarded = discard_pending.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        retention::begin_compressed_audio(root, "meeting-v2-610", now).unwrap();
        recording::discard(root, "meeting-v2-610").unwrap();
        assert!(discarded.publish(root, "take-meeting-v2-610", 0).is_err());
        assert!(retention::open_asset(root, "take-meeting-v2-610", 0, now).unwrap().is_none());

        feed(&mut second, 32_003, 0.21);
        second.finish().unwrap();
        let mut kept = keep_pending.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        retention::begin_compressed_audio(root, "meeting-v2-611", now).unwrap();
        assert_eq!(kept.publish(root, "take-meeting-v2-611", 0).unwrap(), retention::ArchiveOutcome::Stored);
        let (format, file) = retention::open_asset(root, "take-meeting-v2-611", 0, now).unwrap().unwrap();
        assert_eq!(format, retention::AudioFormat::M4aAacLc);
        let frames = local_asr::media::decoded_frames_16k(file).unwrap();
        assert!((80_014..=81_039).contains(&frames), "decoded {frames} frames");

        let archive = root.join("transcription-jobs/take-meeting-v2-611/retention-v1/track-0.m4a");
        // A valid archive from a different take must not be exported or recognized under this receipt.
        let wrong = root.join("wrong.m4a");
        let mut wrong_file = File::create_new(&wrong).unwrap();
        local_asr::media::encode_m4a(&mut wrong_file, 16_000, 1, |input| {
            input.write_all(&[0; 65_536])
        }).unwrap();
        drop(wrong_file);
        fs::copy(wrong, archive).unwrap();
        assert!(retention::open_asset(root, "take-meeting-v2-611", 0, now).is_err());
    }

    #[test]
    fn versioned_registration_freezes_consent_before_the_first_frame() {
        let root = tempfile::tempdir().unwrap();
        let id = "meeting-v2-123";
        let policy = crate::settings::Settings {
            keep_history: false,
            keep_audio: true,
            ..Default::default()
        }
        .retention_policy();
        let group = Prepared::new_with_retention(
            root.path(),
            id,
            &[CaptureSource::Input(None)],
            Some("fr"),
            Some(policy),
        )
        .unwrap();
        assert_eq!(load_receipt(root.path(), id).unwrap(), group.receipt);
        assert_eq!(
            super::super::capture_consent::read(root.path(), id).unwrap(),
            Some(policy)
        );
        assert_eq!(group.receipt.language.as_deref(), Some("fr"));
        assert!(!root.path().join(format!("capture-{id}.ulc")).exists());
        let mut sink = group.sink(root.path(), 0, None).unwrap();
        sink.accept(
            InputFormat {
                channels: 1,
                sample_rate: 16000,
            },
            &[7; 320],
        )
        .unwrap();
        drop(sink);
        let take = MultiTrackTake {
            group,
            handles: vec![],
            reminder: HourlyReminder::default(),
        };
        let key = release::register(root.path(), &take, true, false).unwrap();
        assert_eq!(release::pending(root.path()).unwrap(), vec![key]);
        drop(take);
        assert!(recording::inspect(root.path(), id).unwrap().can_export());
        assert_eq!(
            super::super::capture_consent::read(root.path(), id).unwrap(),
            Some(policy)
        );
    }

    #[test]
    fn concurrent_sources_keep_independent_samples_formats_times_and_a_failed_route() {
        let root = tempfile::tempdir().unwrap();
        let sources = vec![
            CaptureSource::Input(Some("A".into())),
            CaptureSource::Playback(Some("B".into())),
            CaptureSource::Input(Some("C".into())),
        ];
        let group = Prepared::new(root.path(), "meeting-123", &sources, Some("fr")).unwrap();
        let epoch = group.epoch;
        let barrier = Barrier::new(3);
        let handles = group.open(|index, _track, mut timeline| {
            barrier.wait(); // Sequential opens cannot pass this point.
            if index == 2 {
                return Err(io::Error::other("unavailable"));
            }
            let rate = if index == 0 { 16_000 } else { 48_000 };
            let format = InputFormat {
                sample_rate: rate,
                channels: 1,
            };
            let mut sink = group.sink(root.path(), index, None)?;
            let sample = if index == 0 { 1234 } else { -300 };
            let start = epoch + Duration::from_millis(10 + 40 * index as u64);
            sink.accept(format, &[sample; 4])?;
            timeline.block(format, 4, start, Some(if index == 0 { "A" } else { "B" }));
            sink.accept(format, &[sample; 8])?;
            timeline.block(format, 8, start + Duration::from_secs(2), None);
            Ok(sink)
        });
        assert_eq!(handles.len(), 3);
        for (index, result) in handles.into_iter().enumerate() {
            if index == 0 {
                result.unwrap().finish().unwrap();
            } else if index == 2 {
                assert!(result.is_err());
            }
            // Drop secondary unsealed, as after interruption; it still has its own verified prefix.
        }
        drop(group);
        let receipt = load_receipt(root.path(), "meeting-123").unwrap();
        assert_eq!(receipt.language.as_deref(), Some("fr"));
        assert_eq!(receipt.tracks[0].journal_id, "meeting-123");
        assert_eq!(receipt.tracks[1].source, sources[1]);
        assert_eq!(discover_receipts(root.path()).unwrap(), ["meeting-123"]);
        assert_eq!(
            read_end(root.path(), "meeting-123", 2)
                .unwrap()
                .unwrap()
                .cause,
            TrackEnd::OpenFailed
        );
        assert!(discard_receipt(root.path(), "meeting-123").is_err());
        let recovered = recording::discover(root.path()).unwrap();
        assert_eq!(recovered.len(), 2);
        for (index, track) in receipt.tracks[..2].iter().enumerate() {
            let take = recording::inspect(root.path(), &track.journal_id).unwrap();
            assert_eq!(take.summary.unwrap().frames, 12);
            assert_eq!(
                take.evidence,
                if index == 0 {
                    recording::Evidence::Completed
                } else {
                    recording::Evidence::Interrupted
                }
            );
            let dest = root.path().join(format!("{index}.wav"));
            recording::export_wav(root.path(), &track.journal_id, &dest).unwrap();
            let sample: i16 = if index == 0 { 1234 } else { -300 };
            assert_eq!(
                &fs::read(dest).unwrap()[44..],
                sample.to_le_bytes().repeat(12)
            );
            let mut observed = Vec::new();
            visit_timing(root.path(), "meeting-123", index, |e| {
                observed.push(e);
                Ok(())
            })
            .unwrap();
            assert!(
                matches!(&observed[0], TimingEvent::FirstBlock { callback_us, .. } if *callback_us == 10_000 + 40_000 * index as u64)
            );
            assert!(matches!(
                &observed[1],
                TimingEvent::DeliveryGap {
                    after_frames: 4,
                    ..
                }
            ));
            assert!(matches!(
                observed[2],
                TimingEvent::LastBlock {
                    accepted_frames: 12,
                    ..
                }
            ));
        }
    }

    #[test]
    #[ignore = "subprocess fixture, invoked by abrupt_exit_leaves_every_confirmed_track_discoverable"]
    fn abrupt_group_fixture() {
        let root = PathBuf::from(std::env::var_os("UTTERLANE_TRACK_TEST_ROOT").unwrap());
        let group = Prepared::new(
            &root,
            "lecture-123",
            &[
                CaptureSource::Playback(None),
                CaptureSource::Input(Some("Synthetic mic".into())),
            ],
            None,
        )
        .unwrap();
        let handles = group.open(|index, _, mut timing| {
            let mut sink = group.sink(&root, index, None)?;
            let format = InputFormat {
                sample_rate: 16_000,
                channels: 1,
            };
            let pcm = [index as i16 + 7; 256];
            sink.accept(format, &pcm)?;
            timing.block(format, 256, Instant::now(), Some("Synthetic"));
            Ok((sink, timing))
        });
        assert!(handles.iter().all(Result::is_ok));
        std::process::exit(37); // No Drop, no group Stop, no final receipt and no waiting for timing I/O.
    }

    #[test]
    fn abrupt_exit_leaves_every_confirmed_track_discoverable() {
        let root = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "recording::tracks::tests::abrupt_group_fixture",
            ])
            .env("UTTERLANE_TRACK_TEST_ROOT", root.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(37));
        let receipt = load_receipt(root.path(), "lecture-123").unwrap();
        assert_eq!(receipt.tracks.len(), 2);
        for (index, track) in receipt.tracks.iter().enumerate() {
            let take = recording::inspect(root.path(), &track.journal_id).unwrap();
            assert_eq!(take.evidence, recording::Evidence::Interrupted);
            assert_eq!(take.summary.unwrap().frames, 256);
            let wav = root.path().join(format!("recovered-{index}.wav"));
            recording::export_wav(root.path(), &track.journal_id, &wav).unwrap();
            assert_eq!(
                &fs::read(wav).unwrap()[44..],
                (7 + index as i16).to_le_bytes().repeat(256)
            );
            assert_eq!(read_end(root.path(), "lecture-123", index).unwrap(), None);
        }
    }

    #[test]
    fn damaged_optional_timing_never_hides_the_journal_or_claims_a_complete_timeline() {
        let root = tempfile::tempdir().unwrap();
        let mut group =
            Prepared::new(root.path(), "torn", &[CaptureSource::Input(None)], None).unwrap();
        let handles = group.open(|index, _, mut timing| {
            let mut sink = group.sink(root.path(), index, None)?;
            let format = InputFormat {
                sample_rate: 48_000,
                channels: 1,
            };
            sink.accept(format, &[9; 24])?;
            timing.block(format, 24, Instant::now(), None);
            sink.finish()
        });
        assert_eq!(
            handles
                .into_iter()
                .next()
                .unwrap()
                .unwrap()
                .summary
                .unwrap()
                .frames,
            24
        );
        group.finish_timing();
        File::options()
            .append(true)
            .open(group.dir.join("timing-0.jsonl"))
            .unwrap()
            .write_all(b"{\"torn\"")
            .unwrap();
        let mut events = Vec::new();
        assert!(
            !visit_timing(root.path(), "torn", 0, |e| {
                events.push(e);
                Ok(())
            })
            .unwrap()
        );
        assert_eq!(events.len(), 2);
        fs::write(group.dir.join("routes.json"), b"{").unwrap();
        assert!(load_receipt(root.path(), "torn").is_err());
        assert_eq!(discover_receipts(root.path()).unwrap(), ["torn"]);
        assert_eq!(
            recording::discover(root.path()).unwrap()[0]
                .summary
                .unwrap()
                .frames,
            24
        );
    }

    #[test]
    fn routes_are_frozen_once_and_conflicts_do_not_start_devices_or_overwrite_audio() {
        let root = tempfile::tempdir().unwrap();
        let a = CaptureSource::Playback(None);
        assert!(Prepared::new(root.path(), "../escape", &[a.clone()], None).is_err());
        assert!(Prepared::new(root.path(), "bad", &[a.clone(), a.clone()], None).is_err());
        let mut earlier = PcmSink::new(root.path(), "old").unwrap();
        earlier
            .accept(
                InputFormat {
                    sample_rate: 16_000,
                    channels: 1,
                },
                &[42],
            )
            .unwrap();
        assert!(Prepared::new(root.path(), "old", &[a.clone()], None).is_err());
        let prepared = Prepared::new(root.path(), "new", &[a], None).unwrap();
        // A standalone writer constructed earlier or later must not claim a group member whose first block has not arrived yet.
        let mut intruder = PcmSink::new(root.path(), "new").unwrap();
        assert!(
            intruder
                .accept(
                    InputFormat {
                        sample_rate: 16_000,
                        channels: 1
                    },
                    &[999]
                )
                .is_err()
        );
        assert!(Prepared::new(root.path(), "new", &[CaptureSource::Input(None)], None).is_err());
        assert!(discard_receipt(root.path(), "new").is_err());
        drop(prepared);
        discard_receipt(root.path(), "new").unwrap();
        assert!(discover_receipts(root.path()).unwrap().is_empty());
    }
}
