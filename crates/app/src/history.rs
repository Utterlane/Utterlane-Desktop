//! Read-only views over immutable published results. Never rescan the job store here: its maintenance scan can remove a worker's abandoned audio export.
use crate::service::{Request, Row, Update};
use std::{
    collections::VecDeque,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use utterlane_desktop::{
    recording::{self, tracks},
    retention::{self, ArchiveOutcome},
    transcription::{Job, JobResult, JobSource, JobStore},
};

#[derive(Default)]
pub(crate) struct ArchiveReport {
    /// Only an archive publisher returning Stored or AlreadyStored is positive evidence. A skipped export is not proof of an independent copy.
    pub stored: Vec<usize>,
    pub warnings: Vec<String>,
}

/// Optional archival happens after the plain result. A failed auxiliary route cannot prevent archival of the remaining verified tracks or withhold the transcript.
pub(crate) fn archive_audio(root: &Path, store: &JobStore, job: &Job) -> ArchiveReport {
    let mut report = ArchiveReport::default();
    let mut observe = |track: usize, outcome: io::Result<ArchiveOutcome>| match outcome {
        Ok(ArchiveOutcome::Stored | ArchiveOutcome::AlreadyStored) => report.stored.push(track),
        Ok(ArchiveOutcome::NotRetained) => (),
        Ok(ArchiveOutcome::DurationLimit) => report
            .warnings
            .push("Imported audio exceeds its duration limit; the original is unchanged.".into()),
        Ok(ArchiveOutcome::SizeLimit) => report
            .warnings
            .push("Imported audio exceeds its size limit; the original is unchanged.".into()),
        Err(e) => report.warnings.push(format!(
            "Audio archive unavailable for {} track {}: {e}. Source unchanged.",
            job.id,
            track + 1
        )),
    };
    match &job.source {
        JobSource::File(_) => observe(0, store.archive_import_audio(&job.id, now())),
        JobSource::Take(id) => {
            let journals = match tracks::load_receipt(root, id) {
                Ok(group) => group.tracks.into_iter().map(|t| t.journal_id).collect(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => vec![id.clone()],
                Err(e) => {
                    report.warnings.push(format!(
                        "Audio route receipt unavailable for {}: {e}. Sources retained.",
                        job.id
                    ));
                    return report;
                }
            };
            for (track, journal) in journals.into_iter().enumerate() {
                observe(
                    track,
                    retention::archive_live_track(root, &job.id, track as u16, now(), |out| {
                        recording::write_wav(root, &journal, out)
                    }),
                );
            }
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
}

pub(crate) struct Entry {
    pub id: String,
    pub title: String,
    pub imported: bool,
    pub personal: bool,
    pub seconds: Option<f64>,
    pub has_audio: bool,
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn submission_nanos(root: &Path, job: &Job) -> u128 {
    if let JobSource::Take(id) = &job.source
        && let Some((_, start)) = id.split_once('-')
        && let Ok(nanos) = start.strip_prefix("v2-").unwrap_or(start).parse::<u128>()
    {
        return nanos;
    }
    // Imported job IDs are random. Directory birth time survives pending-job reselection and final publication. Older filesystems may only expose the manifest's timestamp.
    let dir = root.join("transcription-jobs").join(&job.id);
    fs::symlink_metadata(&dir)
        .and_then(|m| m.created())
        .or_else(|_| fs::symlink_metadata(dir.join("job.json"))?.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

fn retained_result(store: &JobStore, id: &str) -> io::Result<JobResult> {
    store
        .result(id)?
        .ok_or_else(|| io::Error::other("The transcript was not retained or has expired."))
}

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
        imports_only: bool,
        include_audio: bool,
    },
    Statistics(Arc<[Entry]>),
    Open {
        id: String,
        title: String,
        queued: bool,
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
    imports_only: bool,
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
                imports_only,
                include_audio,
            } => {
                let query = search_key(&query);
                let limit = limit.clamp(1, 100);
                let mut rows = Vec::<Row>::with_capacity(limit);
                let mut has_more = false;
                let mut unavailable = 0;
                let catalog = Arc::downgrade(&entries);
                // Resume at the first unread match if this surface is requesting an older page of the same catalog. A new query, jump, or completion safely falls back to the start.
                let cursor = cache.cursors.iter().find(|c| {
                    c.catalog.ptr_eq(&catalog)
                        && c.query == query
                        && c.imports_only == imports_only
                        && c.include_audio == include_audio
                        && c.next_offset == offset
                });
                let (start, mut skip) = cursor.map_or((0, offset), |c| (c.next_index, 0));
                for (index, entry) in entries.iter().enumerate().skip(start) {
                    if stopped.load(Ordering::Relaxed) || cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    if imports_only && !entry.imported {
                        continue;
                    }
                    let text = match store.result(&entry.id) {
                        Ok(Some(result)) if !result.corrected.trim().is_empty() => result.corrected,
                        Ok(_)
                            if include_audio
                                && entry.has_audio
                                && retention::status(root, &entry.id, now())?
                                    .is_some_and(|s| !s.audio_tracks.is_empty()) =>
                        {
                            String::new()
                        }
                        Ok(_) => continue,
                        Err(_) => {
                            unavailable += 1;
                            continue;
                        }
                    };
                    if !query.is_empty()
                        && !search_key(&text).contains(&query)
                        && !search_key(&entry.title).contains(&query)
                    {
                        continue;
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
                            imports_only,
                            include_audio,
                            next_offset: offset + rows.len(),
                            next_index: index,
                        });
                        break;
                    } else {
                        rows.push((
                            entry.id.clone(),
                            entry.title.clone(),
                            if text.is_empty() {
                                "Audio only · no retained text".into()
                            } else {
                                preview(&text)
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
            Self::Statistics(entries) => {
                let catalog = Arc::downgrade(&entries);
                if let Some((saved, totals)) = &cache.totals
                    && saved.ptr_eq(&catalog)
                {
                    return Ok(Update::Statistics(totals.clone()));
                }
                let mut totals = WritingStatistics::default();
                for entry in entries.iter() {
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = match store.result(&entry.id) {
                        Ok(Some(result)) => result,
                        Ok(None) => continue,
                        Err(_) => {
                            totals.unavailable += 1;
                            continue;
                        }
                    };
                    if entry.imported {
                        totals.imports += 1;
                    } else {
                        totals.live_takes += 1;
                    }
                    if entry.personal {
                        let words = result.corrected.split_whitespace().count();
                        if words > 0 {
                            totals.writing_takes += 1;
                            totals.writing_words += words;
                            if let Some(seconds) = entry.seconds {
                                totals.timed_words += words;
                                totals.recorded_seconds += seconds;
                            }
                        }
                    }
                }
                if totals.unavailable == 0 {
                    cache.totals = Some((catalog, totals.clone()));
                }
                Ok(Update::Statistics(totals))
            }
            Self::Open { id, title, queued } => {
                let result = store.result(&id)?;
                let (info, text) = match result {
                    Some(result) => (
                        result
                            .recovery_warning
                            .unwrap_or_else(|| "Completed local transcription".into()),
                        result.corrected,
                    ),
                    None if retention::status(root, &id, now())?
                        .is_some_and(|s| !s.audio_tracks.is_empty()) =>
                    {
                        ("Audio only · no retained text".into(), String::new())
                    }
                    None => {
                        return Err(io::Error::other(
                            "The result was not retained or has expired.",
                        ));
                    }
                };
                if queued {
                    Ok(Update::QueuedDetail {
                        id,
                        title,
                        info,
                        text,
                    })
                } else {
                    Ok(Update::Detail {
                        id,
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
            } => {
                let mut source = retention::open_audio(root, &id, track, now())?
                    .ok_or_else(|| io::Error::other("Audio was not retained or has expired."))?;
                let parent = destination
                    .parent()
                    .ok_or_else(|| io::Error::other("Select a local destination."))?;
                let mut staged = tempfile::NamedTempFile::new_in(parent)?;
                io::copy(&mut source, staged.as_file_mut())?;
                staged.as_file().sync_all()?;
                staged.persist_noclobber(destination)?;
                Ok(Update::Notice("Retained audio exported.".into()))
            }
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

fn delivery_text(store: &JobStore, id: &str) -> io::Result<String> {
    let text = retained_result(store, id)?.corrected;
    if text.trim().is_empty() {
        return Err(io::Error::other("No completed text to deliver."));
    }
    Ok(text)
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
        if stopped.load(Ordering::Relaxed) {
            break;
        }
        let cancelled = match &request {
            ReadRequest::Search { cancelled, .. } if cancelled.load(Ordering::Relaxed) => continue,
            ReadRequest::Search { cancelled, .. } => Some(cancelled.clone()),
            _ => None,
        };
        let detail = if let ReadRequest::Open { id, .. } = &request {
            Some(id.clone())
        } else {
            None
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
        if !stopped.load(Ordering::Relaxed) && ui.send(update).is_err() {
            break;
        }
        if let Some(id) = detail
            && !stopped.load(Ordering::Relaxed)
        {
            let tracks = retention::status(root, &id, now())
                .ok()
                .flatten()
                .map(|s| s.audio_tracks)
                .unwrap_or_default();
            let _ = ui.send(Update::HistoryAudio {
                id: id.clone(),
                tracks,
            });
            // Existing annotations are optional and are never a reason to withhold the already-delivered plain detail.
            if id.starts_with("take-meeting-")
                && let Ok(Some(plain)) = store.result(&id)
                && let Ok(Some(labels)) = store.speaker_labels(&id, &plain)
            {
                let segments = labels
                    .into_iter()
                    .map(|s| (s.start_ms, s.end_ms, s.speaker, s.text))
                    .collect();
                let _ = ui.send(Update::SpeakerLabels { id, segments });
            }
        }
    }
}
