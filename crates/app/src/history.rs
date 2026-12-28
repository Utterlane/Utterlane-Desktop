//! Read-only views over immutable published results. Never rescan the job store here: its maintenance scan can remove a worker's abandoned audio export.
use crate::service::{Request, Row, Update};
use std::{
    collections::VecDeque,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use utterlane_desktop::{
    recording::{self, tracks},
    retention::{self, ArchiveOutcome},
    statistics::{Activity, Day, Kind, Period, local_start_day, today},
    transcription::{Job, JobResult, JobSource, JobStore},
};

#[derive(Default)]
pub(crate) struct ArchiveReport {
    /// Only an archive publisher returning Stored or AlreadyStored is positive evidence. A skipped export is not proof of an independent copy.
    pub stored: Vec<usize>,
    pub warnings: Vec<String>,
}

/// Publish every verified encoder result, then retain the original WAV for routes the codec could not archive.
pub(crate) fn archive_compressed(
    root: &Path,
    take: &str,
    tracks: Vec<retention::compressed::PendingTrack>,
    shutdown: &OnceLock<Instant>,
) -> ArchiveReport {
    let job = format!("take-{take}");
    let stopping = || shutdown.get().is_some_and(|deadline| Instant::now() >= *deadline);
    let mut report = ArchiveReport::default();
    let mut failed = Vec::new();
    for (ordinal, pending) in &tracks {
        let result = loop {
            if stopping() {
                for (_, pending) in &tracks {
                    pending.cancel();
                }
                // Each producer reaps its exact codec child before sending. Share one brief budget across all routes.
                let grace = Instant::now() + Duration::from_millis(500);
                for (_, pending) in &tracks {
                    let _ = pending.recv_timeout(grace.saturating_duration_since(Instant::now()));
                }
                return report;
            }
            match pending.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Disconnected) => break Err(io::Error::other("Encoder stopped.")),
                Err(RecvTimeoutError::Timeout) => (),
            }
        };
        match result.and_then(|mut encoded| encoded.publish(root, &job, *ordinal)) {
            Ok(ArchiveOutcome::Stored | ArchiveOutcome::AlreadyStored) => report.stored.push(usize::from(*ordinal)),
            Ok(_) => (),
            Err(error) => failed.push((*ordinal, error)),
        }
    }
    if stopping() {
        return report;
    }
    report = archive_audio(root, &job, take);
    for (ordinal, error) in failed {
        let available = if report.stored.contains(&usize::from(ordinal)) {
            "WAV retained in History."
        } else {
            "Source unchanged."
        };
        report.warnings.push(format!(
            "M4A unavailable for {take} track {}: {error}. {available}",
            ordinal + 1
        ));
    }
    if let Err(error) = retention::expire(root, &job, now()) {
        report.warnings.push(format!("Could not expire managed History assets for {job}: {error}"));
    }
    report
}

/// Optional archival happens after the plain result. A failed auxiliary route cannot prevent archival of the remaining verified tracks or withhold the transcript.
pub(crate) fn archive_audio(root: &Path, job: &str, take: &str) -> ArchiveReport {
    let mut report = ArchiveReport::default();
    let journals = match tracks::load_receipt(root, take) {
        Ok(group) => group.tracks.into_iter().map(|t| t.journal_id).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![take.to_owned()],
        Err(e) => {
            report.warnings.push(format!(
                "Audio route receipt unavailable for {job}: {e}. Sources retained."
            ));
            return report;
        }
    };
    for (track, journal) in journals.into_iter().enumerate() {
        if let Ok(Some((retention::AudioFormat::M4aAacLc,_))) = retention::open_asset(root,job,track as u16,now()) {
            report.stored.push(track);
            continue;
        }
        match retention::archive_live_track(root, job, track as u16, now(), |out| {
            recording::write_wav(root, &journal, out)
        }) {
            Ok(ArchiveOutcome::Stored | ArchiveOutcome::AlreadyStored) => report.stored.push(track),
            Ok(_) => (),
            Err(e) => report.warnings.push(format!(
                "Audio archive unavailable for {job} track {}: {e}. Source unchanged.",
                track + 1
            )),
        }
    }
    report
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WritingStatistics {
    pub live_takes: usize,
    pub imports: usize,
    pub writing_takes: usize,
    pub writing_words: usize,
    pub timed_words: usize,
    pub recorded_seconds: f64,
    pub unavailable: usize,
    /// Disjoint data sources: a rebuildable History view and aggregate-only completions observed in this process.
    #[cfg(any(test, feature = "workspace-ui"))]
    pub retained: Arc<Activity>,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub session: Arc<Activity>,
}

pub(crate) struct Entry {
    pub id: String,
    pub title: String,
    pub source: Option<HistoryFilter>,
    pub imported: bool,
    pub personal: bool,
    pub seconds: Option<f64>,
    pub day: Option<Day>,
    pub has_audio: bool,
    /// Transcript job IDs for this recording, newest first. The first entry is the newest retained version; the root ID remains present even when only audio survives.
    pub transcripts: Vec<String>,
}

/// One selectable transcript version of a recording in the result detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptVersion {
    pub id: String,
    pub label: String,
    pub text_pinned: bool,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryFilter {
    #[default]
    All,
    Imports,
    Dictation,
    Notes,
    Meeting,
    Lecture,
    Agentic,
}

impl HistoryFilter {
    pub(crate) fn for_source(source: &JobSource) -> Option<Self> {
        match source {
            JobSource::File(_) | JobSource::RecoveredTake(_) => Some(Self::Imports),
            JobSource::Take(id) => Self::for_take(id),
        }
    }

    pub(crate) fn for_take(id: &str) -> Option<Self> {
        // Both generations encode the mode and a numeric start stamp. Arbitrary legacy IDs do not identify a mode.
        let (mode, stamp) = id.split_once('-')?;
        stamp.strip_prefix("v2-").unwrap_or(stamp).parse::<u128>().ok()?;
        match mode {
            "dictation" => Some(Self::Dictation),
            "notes" => Some(Self::Notes),
            "meeting" => Some(Self::Meeting),
            "lecture" => Some(Self::Lecture),
            "agentic" => Some(Self::Agentic),
            _ => None,
        }
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn submission_nanos(root: &Path, job: &Job) -> Option<u128> {
    if let JobSource::Take(id) = &job.source {
        let (_, stamp) = id.split_once('-')?;
        return stamp.strip_prefix("v2-").unwrap_or(stamp).parse().ok();
    }
    // Imported job IDs are random. Its own directory was created at submission; the manifest can be rewritten at completion and is never a start timestamp.
    let dir = root.join("transcription-jobs").join(&job.id);
    fs::symlink_metadata(&dir)
        .and_then(|m| m.created())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
}

pub(crate) fn measured_source(
    job: &Job,
    takes: &std::collections::BTreeMap<String, recording::Take>,
) -> (Kind, Option<f64>) {
    let JobSource::Take(id) = &job.source else {
        return (Kind::Import, None);
    };
    let kind = match id.split('-').next() {
        Some("dictation" | "notes" | "agentic") => Kind::Writing,
        _ => Kind::OtherLive,
    };
    let seconds = job
        .recorded_duration
        .filter(|d| !d.is_zero())
        .map(|d| d.as_secs_f64())
        .or_else(|| {
            let summary = takes.get(id)?.summary?;
            (summary.frames > 0 && summary.format.sample_rate > 0)
                .then(|| summary.frames as f64 / f64::from(summary.format.sample_rate))
        });
    (kind, seconds)
}

pub(crate) fn observe_completion(
    session: &mut Arc<Activity>,
    root: &Path,
    job: &Job,
    takes: &std::collections::BTreeMap<String, recording::Take>,
    text: &str,
) {
    let (kind, seconds) = measured_source(job, takes);
    let day = submission_nanos(root, job).and_then(local_start_day);
    record_result(Arc::make_mut(session), day, kind, seconds, text);
}

fn record_result(
    activity: &mut Activity,
    day: Option<Day>,
    kind: Kind,
    seconds: Option<f64>,
    text: &str,
) {
    let words = if kind == Kind::Writing {
        text.split_whitespace().count()
    } else {
        0
    };
    activity.record(day, kind, words, seconds);
}

fn retained_result(store: &JobStore, id: &str) -> io::Result<JobResult> {
    store
        .result(id)?
        .ok_or_else(|| io::Error::other("The transcript was not retained or has expired."))
}

#[cfg(test)]
mod statistics_tests;

fn preview(text: &str) -> String {
    let mut chars = single_line(text);
    let mut line: String = chars.by_ref().take(140).collect();
    if chars.next().is_some() {
        line.push('…');
    }
    line
}

fn single_line(text: &str) -> impl Iterator<Item = char> {
    text.split_whitespace()
        .enumerate()
        .flat_map(|(i, word)| (i != 0).then_some(' ').into_iter().chain(word.chars()))
}

fn search_key(text: &str) -> String {
    single_line(text).flat_map(char::to_lowercase).collect()
}

pub(crate) enum ReadRequest {
    Search {
        entries: Arc<[Entry]>,
        cancelled: Arc<AtomicBool>,
        request_id: u64,
        query: String,
        offset: usize,
        limit: usize,
        filter: HistoryFilter,
        include_audio: bool,
    },
    Statistics(Arc<[Entry]>, Arc<Activity>),
    Open {
        /// Selected transcript version whose text is displayed.
        id: String,
        /// Root recording job owning retained audio and the original import path.
        root_id: String,
        title: String,
        queued: bool,
        session_text: Option<String>,
        labels: Vec<(u64, u64, Option<u8>, String)>,
        request: Option<u64>,
        versions: Vec<TranscriptVersion>,
        original_model: String,
        current_model: Option<String>,
    },
    Copy(String),
    ExportTrack {
        id: String,
        track: u16,
        destination: PathBuf,
    },
    Pick {
        request_id: u64,
        id: String,
    },
}

struct Cursor {
    catalog: Weak<[Entry]>,
    query: String,
    filter: HistoryFilter,
    include_audio: bool,
    next_offset: usize,
    next_index: usize,
}

#[derive(Default)]
struct ReadCache {
    cursors: VecDeque<Cursor>,
    totals: Option<(Weak<[Entry]>, WritingStatistics)>,
}

impl ReadRequest {
    fn answer(
        self,
        root: &Path,
        store: &JobStore,
        stopped: &AtomicBool,
        copy: fn(&str) -> io::Result<()>,
        cache: &mut ReadCache,
    ) -> io::Result<Update> {
        match self {
            Self::Search {
                entries,
                cancelled,
                request_id,
                query,
                offset,
                limit,
                filter,
                include_audio,
            } => {
                let query = search_key(&query);
                let limit = limit.clamp(1, 100);
                let mut rows = Vec::<Row>::with_capacity(limit);
                let mut has_more = false;
                let mut unavailable = 0;
                let catalog = Arc::downgrade(&entries);
                // Resume at the first unread match if this surface is requesting an older page of the same catalog. A new query, jump, or completion safely falls back to the start.
                let cursor = cache.cursors.iter().rev().find(|c| {
                    c.catalog.ptr_eq(&catalog)
                        && c.query == query
                        && c.filter == filter
                        && c.include_audio == include_audio
                        && c.next_offset == offset
                });
                let (start, mut skip) = cursor.map_or((0, offset), |c| (c.next_index, 0));
                for (index, entry) in entries.iter().enumerate().skip(start) {
                    if stopped.load(Ordering::Relaxed) || cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    if filter != HistoryFilter::All && entry.source != Some(filter) {
                        continue;
                    }
                    let mut newest_id: Option<String> = None;
                    let mut newest_text: Option<String> = None;
                    let mut matched_id: Option<String> = None;
                    let mut matched_text: Option<String> = None;
                    let mut read_errors = 0usize;
                    for transcript in &entry.transcripts {
                        match store.result(transcript) {
                            Ok(Some(result)) if !result.corrected.trim().is_empty() => {
                                if newest_text.is_none() {
                                    newest_id = Some(transcript.clone());
                                    newest_text = Some(result.corrected.clone());
                                }
                                if !query.is_empty() && search_key(&result.corrected).contains(&query) {
                                    matched_id = Some(transcript.clone());
                                    matched_text = Some(result.corrected);
                                    break;
                                }
                            }
                            Ok(_) => {}
                            Err(_) => read_errors += 1,
                        }
                    }
                    let title_matches = query.is_empty() || search_key(&entry.title).contains(&query);
                    let text = if let Some(text) = matched_text {
                        text
                    } else if let Some(text) = newest_text {
                        if title_matches { text } else { continue; }
                    } else if read_errors > 0 {
                        unavailable += 1;
                        continue;
                    } else if include_audio && entry.has_audio {
                        match retention::status(root, &entry.id, now()) {
                            Ok(Some(status))
                                if !status.audio_tracks.is_empty()
                                    || status.audio_cleanup_pending =>
                            {
                                if title_matches { String::new() } else { continue; }
                            }
                            Ok(_) => continue,
                            Err(_) => {
                                unavailable += 1;
                                continue;
                            }
                        }
                    } else {
                        continue;
                    };
                    let mut pinned = false;
                    if include_audio {
                        pinned = retention::status(root, &entry.id, now())
                            .ok()
                            .flatten()
                            .is_some_and(|status| status.audio_pinned);
                        if !pinned {
                            for transcript in &entry.transcripts {
                                if retention::status(root, transcript, now())
                                    .ok()
                                    .flatten()
                                    .is_some_and(|status| status.text_pinned)
                                {
                                    pinned = true;
                                    break;
                                }
                            }
                        }
                    }
                    if skip > 0 {
                        skip -= 1;
                    } else if rows.len() == limit {
                        has_more = true;
                        // One position for History and one for Recents. No transcript or original file path is held in the cursor.
                        if cache.cursors.len() == 2 {
                            cache.cursors.pop_front();
                        }
                        cache.cursors.push_back(Cursor {
                            catalog,
                            query,
                            filter,
                            include_audio,
                            next_offset: offset + rows.len(),
                            next_index: index,
                        });
                        break;
                    } else {
                        let preview = if text.is_empty() {
                            "Audio only \u{2014} no retained text".into()
                        } else {
                            preview(&text)
                        };
                        let row_id = if include_audio {
                            entry.id.clone()
                        } else {
                            matched_id
                                .or(newest_id)
                                .unwrap_or_else(|| entry.id.clone())
                        };
                        rows.push((
                            row_id,
                            entry.title.clone(),
                            if pinned {
                                format!("Pinned \u{00b7} {preview}")
                            } else {
                                preview
                            },
                        ));
                    }
                }
                Ok(Update::HistoryPage {
                    request_id,
                    rows,
                    has_more,
                    unavailable,
                })
            }
            Self::Statistics(entries, session) => {
                let catalog = Arc::downgrade(&entries);
                if let Some((saved, totals)) = &cache.totals
                    && saved.ptr_eq(&catalog)
                {
                    return Ok(Update::Statistics(WritingStatistics {
                        #[cfg(any(test, feature = "workspace-ui"))]
                        session,
                        ..totals.clone()
                    }));
                }
                let mut totals = WritingStatistics::default();
                let mut retained = Activity::default();
                for entry in entries.iter() {
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = {
                        let mut found = None;
                        let mut failed = None;
                        for transcript in &entry.transcripts {
                            match store.result(transcript) {
                                Ok(Some(result)) => {
                                    found = Some(result);
                                    break;
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    failed = Some(error);
                                    break;
                                }
                            }
                        }
                        match (found, failed) {
                            (Some(result), _) => result,
                            (None, None) => continue,
                            (None, Some(_)) => {
                                totals.unavailable += 1;
                                continue;
                            }
                        }
                    };
                    let kind = if entry.imported {
                        Kind::Import
                    } else if entry.personal {
                        Kind::Writing
                    } else {
                        Kind::OtherLive
                    };
                    record_result(
                        &mut retained,
                        entry.day,
                        kind,
                        entry.seconds,
                        &result.corrected,
                    );
                }
                let counts = retained.report(Period::All, today()).total;
                totals.live_takes = counts.live_takes;
                totals.imports = counts.imports;
                totals.writing_takes = counts.writing_takes;
                totals.writing_words = counts.writing_words;
                totals.timed_words = counts.timed_words;
                totals.recorded_seconds = counts.recorded_seconds;
                #[cfg(any(test, feature = "workspace-ui"))]
                { totals.retained = Arc::new(retained); }
                if totals.unavailable == 0 {
                    cache.totals = Some((catalog, totals.clone()));
                }
                #[cfg(any(test, feature = "workspace-ui"))]
                { totals.session = session; }
                #[cfg(not(any(test, feature = "workspace-ui")))]
                let _ = session;
                Ok(Update::Statistics(totals))
            }
            Self::Open {
                id,
                root_id,
                title,
                queued,
                session_text,
                labels,
                request,
                versions: _,
                original_model: _,
                current_model: _,
            } => {
                #[cfg(not(any(test, feature = "workspace-ui")))]
                let _ = (request, labels);
                #[cfg(any(test, feature = "workspace-ui"))]
                let session_only = session_text.is_some();
                let (info, text) = if let Some(text) = session_text {
                    ("Immediate transcript · available only in this session".into(), text)
                } else {
                    match store.result(&id)? {
                        Some(result) => (
                            result.recovery_warning.unwrap_or_else(|| "Completed local transcription".into()),
                            result.corrected,
                        ),
                        None => match retention::status(root, &root_id, now())? {
                            Some(status) if !status.audio_tracks.is_empty() => {
                                ("Audio only · no retained text".into(), String::new())
                            }
                            Some(status) if status.audio_cleanup_pending => {
                                ("Audio cleanup pending".into(), String::new())
                            }
                            _ => return Err(io::Error::other("The result was not retained or has expired.")),
                        },
                    }
                };
                #[cfg(any(test, feature = "workspace-ui"))]
                let original = if root_id.starts_with("file-") {
                    store.import_reference(&root_id).ok().flatten().map(|reference| {
                        let available = reference.open_verified().is_ok();
                        let display_path = reference.path().to_string_lossy().into_owned();
                        crate::service::OriginalFile { reference, display_path, available }
                    })
                } else { None };
                if queued {
                    Ok(Update::QueuedDetail {
                        #[cfg(any(test, feature = "workspace-ui"))]
                        request_id: request,
                        #[cfg(any(test, feature = "workspace-ui"))]
                        session_only,
                        #[cfg(any(test, feature = "workspace-ui"))]
                        labels,
                        #[cfg(any(test, feature = "workspace-ui"))]
                        original,
                        id: root_id,
                        title,
                        info,
                        text,
                    })
                } else {
                    Ok(Update::Detail {
                        #[cfg(any(test, feature = "workspace-ui"))]
                        request_id: request,
                        #[cfg(any(test, feature = "workspace-ui"))]
                        original,
                        #[cfg(any(test, feature = "workspace-ui"))]
                        transcript_id: id.clone(),
                        id: root_id,
                        title,
                        info,
                        text,
                    })
                }
            }
            Self::ExportTrack {
                id,
                track,
                destination,
            } => Ok(match export_track(root, &id, track, &destination) {
                Ok(()) => Update::Notice("Retained audio exported.".into()),
                Err(e) => Update::track_export_error(format!(
                    "Could not export audio to {}: {e}", destination.display()
                )),
            }),
            Self::Copy(id) => {
                copy(&delivery_text(store, &id)?)?;
                Ok(Update::Notice("Transcript copied.".into()))
            }
            Self::Pick { request_id, id } => {
                let result = delivery_text(store, &id).map_err(|e| e.to_string());
                Ok(Update::PickedTranscript {
                    request_id,
                    id,
                    result,
                })
            }
        }
    }
}

#[cfg(any(test, feature = "workspace-ui"))]
pub(crate) fn playback_files(
    root: &Path, store: &JobStore, id: &str, track: Option<u16>, cancel: &local_asr::Cancellation,
) -> Result<Vec<crate::service::PlaybackFile>, crate::service::PlaybackLoadError> {
    use crate::service::{PlaybackFile, PlaybackLoadError};
    cancel.check()?;
    if track.is_none() && let Some(reference) = store.import_reference(id)? {
        return Ok(vec![PlaybackFile {
            track: None,
            format: retention::AudioFormat::Wav, // Imports always use the general media decoder.
            file: reference.open_verified().map_err(|error| PlaybackLoadError::OriginalUnavailable(error.to_string()))?,
            duration: None,
        }]);
    }
    let at = now();
    let mut files = Vec::new();
    let mut first_error = None;
    let tracks = match track {
        Some(track) => vec![track],
        None => retention::status(root, id, at)?.unwrap_or_default().audio_tracks,
    };
    for track in tracks {
        cancel.check()?;
        match retention::open_playback_asset(root, id, track, at, cancel) {
            Ok(Some((format, file, duration))) => files.push(PlaybackFile { track: Some(track), format, file, duration }),
            Ok(None) => (),
            Err(error) => { first_error.get_or_insert(error); }
        }
    }
    if files.is_empty() {
        return Err(first_error.unwrap_or_else(|| io::Error::other("Audio was not retained or has expired.")).into());
    }
    Ok(files)
}

fn delivery_text(store: &JobStore, id: &str) -> io::Result<String> {
    let text = retained_result(store, id)?.corrected;
    if text.trim().is_empty() {
        return Err(io::Error::other("No completed text to deliver."));
    }
    Ok(text)
}

fn export_track(root: &Path, id: &str, track: u16, destination: &Path) -> io::Result<()> {
    let (format, mut source) = retention::open_asset(root, id, track, now())?
        .ok_or_else(|| io::Error::other("Audio was not retained or has expired."))?;
    if !destination.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(format.extension())) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("Save this retained track with a .{} extension.",format.extension())));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Select a local destination."))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    io::copy(&mut source, staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(destination)?;
    Ok(())
}

/// One reader bounds concurrent parsing to one transcript and leaves the capture controller free to accept Stop while a large library is searched.
pub(crate) fn run_reader(
    root: &Path,
    inbox: Receiver<(JobStore, ReadRequest)>,
    ui: Sender<Update>,
    tx: Sender<Request>,
    stopped: &AtomicBool,
    copy: fn(&str) -> io::Result<()>,
) {
    let mut cache = ReadCache::default();
    for (store, request) in inbox {
        // An accepted export owns one write attempt. Drain those in FIFO order even after Quit; do not replay a clipboard action or start more UI work.
        let export = matches!(request, ReadRequest::ExportTrack { .. });
        if !export && stopped.load(Ordering::Relaxed) {
            continue;
        }
        let cancelled = match &request {
            ReadRequest::Search { cancelled, .. } if cancelled.load(Ordering::Relaxed) => continue,
            ReadRequest::Search { cancelled, .. } => Some(cancelled.clone()),
            _ => None,
        };
        let detail = match &request {
            ReadRequest::Open { id, root_id, versions, original_model, current_model, .. } => Some((
                root_id.clone(), id.clone(), versions.clone(),
                original_model.clone(), current_model.clone(),
            )),
            _ => None,
        };
        let selected = match &request {
            ReadRequest::Open { id, .. } | ReadRequest::Pick { id, .. } | ReadRequest::Copy(id) => {
                Some(id.clone())
            }
            _ => None,
        };
        let answer = request.answer(root, &store, stopped, copy, &mut cache);
        if (answer.is_err()
            || matches!(&answer, Ok(Update::PickedTranscript { result: Err(_), .. })))
            && let Some(id) = selected
        {
            let _ = tx.send(Request::RecheckJob(id));
        }
        let update = answer.unwrap_or_else(|e| Update::Notice(e.to_string()));
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            continue;
        }
        if (export || !stopped.load(Ordering::Relaxed)) && ui.send(update).is_err() {
            stopped.store(true, Ordering::Relaxed);
            continue;
        }
        if let Some((id, transcript_id, versions, original_model, current_model)) = detail
            && !stopped.load(Ordering::Relaxed)
        {
            #[cfg(any(test, feature = "workspace-ui"))]
            let mut versions = versions;
            #[cfg(any(test, feature = "workspace-ui"))]
            let (tracks, compressed_tracks, session_retry, audio_pinned, audio_cleanup_pending, root_completed) = {
                let status = retention::recovery_status(root, &id, now()).ok().flatten().unwrap_or_default();
                let mut tracks = Vec::new();
                let mut compressed_tracks = Vec::new();
                for &track in &status.audio_tracks {
                    if let Ok(Some(format)) = retention::asset_format(root, &id, track, now()) {
                        tracks.push(track);
                        if format == retention::AudioFormat::M4aAacLc {
                            compressed_tracks.push(track);
                        }
                    }
                }
                let eligible = id.starts_with("take-") && tracks.contains(&0) && status.can_retry_archived_take();
                (
                    tracks,
                    compressed_tracks,
                    eligible,
                    status.audio_pinned,
                    status.assets.audio_cleanup_pending,
                    status.assets.completed,
                )
            };
            #[cfg(not(any(test, feature = "workspace-ui")))]
            let (tracks, audio_pinned) = {
                let status = retention::status(root, &id, now()).ok().flatten().unwrap_or_default();
                (status.audio_tracks, status.audio_pinned)
            };
            #[cfg(not(any(test, feature = "workspace-ui")))]
            let _ = (versions, audio_pinned, &original_model, &current_model);
            #[cfg(any(test, feature = "workspace-ui"))]
            let transcript_status = retention::status(root, &transcript_id, now()).ok().flatten();
            #[cfg(any(test, feature = "workspace-ui"))]
            let text_pinned = transcript_status.as_ref().is_some_and(|status| status.text_pinned);
            #[cfg(any(test, feature = "workspace-ui"))]
            let can_pin_transcript = transcript_status
                .as_ref()
                .is_some_and(|status| status.completed && status.has_text);
            #[cfg(any(test, feature = "workspace-ui"))]
            let can_retranscribe = root_completed
                && store.get(&id).is_ok_and(|job| job.audio_parent.is_none());
            #[cfg(any(test, feature = "workspace-ui"))]
            for version in &mut versions {
                version.selected = version.id == transcript_id;
                version.text_pinned = retention::status(root, &version.id, now())
                    .ok()
                    .flatten()
                    .is_some_and(|status| status.text_pinned);
            }
            let _ = ui.send(Update::HistoryAudio {
                id: id.clone(),
                #[cfg(any(test, feature = "workspace-ui"))]
                transcript_id: transcript_id.clone(),
                #[cfg(any(test, feature = "workspace-ui"))]
                versions,
                #[cfg(any(test, feature = "workspace-ui"))]
                text_pinned,
                #[cfg(any(test, feature = "workspace-ui"))]
                audio_pinned,
                #[cfg(any(test, feature = "workspace-ui"))]
                audio_cleanup_pending,
                #[cfg(any(test, feature = "workspace-ui"))]
                can_pin_transcript,
                #[cfg(any(test, feature = "workspace-ui"))]
                can_retranscribe,
                #[cfg(any(test, feature = "workspace-ui"))]
                original_model,
                #[cfg(any(test, feature = "workspace-ui"))]
                current_model,
                #[cfg(any(test, feature = "workspace-ui"))]
                compressed_tracks,
                #[cfg(any(test, feature = "workspace-ui"))]
                session_retry,
                #[cfg(any(test, feature = "workspace-ui"))]
                playback_tracks: store.playback_tracks(&id).unwrap_or_default(),
                tracks,
            });
            // Existing annotations are optional and are never a reason to withhold the already-delivered plain detail.
            if let Ok(Some(plain)) = store.result(&transcript_id)
                && let Ok(Some(labels)) = store.speaker_labels(&transcript_id, &plain)
            {
                let segments = labels
                    .into_iter()
                    .map(|s| (s.start_ms, s.end_ms, s.speaker, s.text))
                    .collect();
                let _ = ui.send(Update::SpeakerLabels { id: transcript_id, segments });
            }
        }
    }
}
