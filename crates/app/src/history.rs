//! Read-only views over immutable published results. Never rescan the job store here: its maintenance scan can remove a worker's abandoned audio export.
use crate::service::{Row, Update};
use std::{
    collections::VecDeque,
    fs, io,
    path::Path,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
    },
    time::UNIX_EPOCH,
};
use utterlane_desktop::transcription::{Job, JobResult, JobSource};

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
}

pub(crate) fn submission_nanos(root: &Path, job: &Job) -> u128 {
    if let JobSource::Take(id) = &job.source
        && let Some((_, start)) = id.split_once('-')
        && let Ok(nanos) = start.parse::<u128>()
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

fn metadata(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other("Linked History entries are unavailable."));
        }
    }
    if meta.is_symlink() {
        return Err(io::Error::other("Linked History entries are unavailable."));
    }
    Ok(meta)
}

/// Read only the known regular result file in a private job directory. Do not open a filename supplied by the transcript, original source audio, or a linked entry.
pub(crate) fn retained_result(root: &Path, id: &str) -> io::Result<JobResult> {
    if !(6..=105).contains(&id.len())
        || !(id.starts_with("take-") || id.starts_with("file-"))
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::Error::other("Invalid History selection."));
    }
    let jobs = root.join("transcription-jobs");
    let dir = jobs.join(id);
    let path = dir.join("result.json");
    if !metadata(&jobs)?.is_dir() || !metadata(&dir)?.is_dir() || !metadata(&path)?.is_file() {
        return Err(io::Error::other(
            "No regular retained transcript is available.",
        ));
    }
    Ok(serde_json::from_reader(io::BufReader::new(
        fs::File::open(path)?,
    ))?)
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
    },
    Statistics(Arc<[Entry]>),
    Open {
        id: String,
        title: String,
    },
    Copy(String),
    Pick {
        request_id: u64,
        id: String,
    },
}

struct Cursor {
    catalog: Weak<[Entry]>,
    query: String,
    imports_only: bool,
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
                    let Ok(result) = retained_result(root, &entry.id) else {
                        unavailable += 1;
                        continue;
                    };
                    let text = result.corrected;
                    if text.trim().is_empty()
                        || (!query.is_empty()
                            && !search_key(&text).contains(&query)
                            && !search_key(&entry.title).contains(&query))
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
                            next_offset: offset + rows.len(),
                            next_index: index,
                        });
                        break;
                    } else {
                        rows.push((entry.id.clone(), entry.title.clone(), preview(&text)));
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
                    let Ok(result) = retained_result(root, &entry.id) else {
                        totals.unavailable += 1;
                        continue;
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
            Self::Open { id, title } => {
                let result = retained_result(root, &id)?;
                Ok(Update::Detail {
                    id,
                    title,
                    info: result
                        .recovery_warning
                        .unwrap_or_else(|| "Completed local transcription".into()),
                    text: result.corrected,
                })
            }
            Self::Copy(id) => {
                copy(&delivery_text(root, &id)?)?;
                Ok(Update::Notice("Transcript copied.".into()))
            }
            Self::Pick { request_id, id } => {
                let result = delivery_text(root, &id).map_err(|e| e.to_string());
                Ok(Update::PickedTranscript {
                    request_id,
                    id,
                    result,
                })
            }
        }
    }
}

fn delivery_text(root: &Path, id: &str) -> io::Result<String> {
    let text = retained_result(root, id)?.corrected;
    if text.trim().is_empty() {
        return Err(io::Error::other("No completed text to deliver."));
    }
    Ok(text)
}

/// One reader bounds concurrent parsing to one transcript and leaves the capture controller free to accept Stop while a large library is searched.
pub(crate) fn run_reader(
    root: &Path,
    inbox: Receiver<ReadRequest>,
    ui: Sender<Update>,
    stopped: &AtomicBool,
    copy: fn(&str) -> io::Result<()>,
) {
    let mut cache = ReadCache::default();
    for request in inbox {
        if stopped.load(Ordering::Relaxed) {
            break;
        }
        let cancelled = match &request {
            ReadRequest::Search { cancelled, .. } if cancelled.load(Ordering::Relaxed) => continue,
            ReadRequest::Search { cancelled, .. } => Some(cancelled.clone()),
            _ => None,
        };
        let update = request
            .answer(root, stopped, copy, &mut cache)
            .unwrap_or_else(|e| Update::Notice(e.to_string()));
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            continue;
        }
        if !stopped.load(Ordering::Relaxed) && ui.send(update).is_err() {
            break;
        }
    }
}
