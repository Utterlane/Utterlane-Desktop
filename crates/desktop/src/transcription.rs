//! Explicit, local speech jobs. A durable manifest is pending until a separately published, immutable result exists. Listing jobs never starts recognition.

use crate::{settings::Settings, vocabulary::Vocabulary};
use capture_store::{State, Store, Tail};
use local_asr::CrispAsr;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineSelection {
    pub executable: PathBuf,
    pub model: PathBuf,
    pub language: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobSource {
    File(PathBuf),
    Take(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Pending,
    Completed,
    DamagedResult,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub source: JobSource,
    pub selection: EngineSelection,
    pub status: JobStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobResult {
    pub raw: String,
    pub corrected: String,
    pub recovery_warning: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    source: JobSource,
    selection: EngineSelection,
}

#[derive(Debug, Default)]
pub struct Discovery {
    pub files: Vec<PathBuf>,
    /// Each skipped item has its own reason; an unreadable subfolder does not discard its siblings.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Report damaged receipts independently so other pending inputs and results remain accessible.
#[derive(Default, Debug)]
pub struct JobListing {
    pub jobs: Vec<Job>,
    pub unavailable: Vec<(String, String)>,
}

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

fn is_link(meta: &fs::Metadata) -> bool {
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

/// Discover finalized, nonempty PCM or IEEE-float WAVs recursively without following filesystem links. Other file types and unsupported WAV encodings are reported.
pub fn discover(path: &Path) -> io::Result<Discovery> {
    let mut found = Discovery::default();
    let mut todo = vec![std::path::absolute(path)?];
    while let Some(path) = todo.pop() {
        let result = (|| -> io::Result<()> {
            let checked = checked_path(&path)?;
            if fs::symlink_metadata(&checked)?.is_dir() {
                for entry in fs::read_dir(checked)? {
                    match entry {
                        Ok(entry) => todo.push(entry.path()),
                        Err(e) => found.skipped.push((path.clone(), e.to_string())),
                    }
                }
            } else {
                check_wav(&checked)?;
                found.files.push(checked);
            }
            Ok(())
        })();
        if let Err(e) = result {
            found.skipped.push((path, e.to_string()));
        }
    }
    found.files.sort_unstable();
    found.skipped.sort_unstable();
    Ok(found)
}

fn check_wav(path: &Path) -> io::Result<()> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
        || !fs::symlink_metadata(path)?.is_file()
    {
        return Err(invalid("Only regular .wav files are supported."));
    }
    let mut file = File::open(path)?;
    let mut riff = [0; 12];
    file.read_exact(&mut riff)?;
    let end = u64::from(u32::from_le_bytes(riff[4..8].try_into().unwrap())) + 8;
    if &riff[..4] != b"RIFF" || &riff[8..] != b"WAVE" || end > file.metadata()?.len() {
        return Err(invalid("Expected a finalized RIFF/WAVE file."));
    }
    let mut pos = 12;
    let mut block = None;
    let mut data = None;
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
            b"fmt " if block.is_none() && size >= 16 => {
                let mut fmt = [0; 40];
                file.read_exact(&mut fmt[..size.min(40) as usize])?;
                let mut tag = u16::from_le_bytes([fmt[0], fmt[1]]);
                if tag == 0xfffe
                    && size >= 40
                    && fmt[26..40] == [0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
                {
                    tag = u16::from_le_bytes([fmt[24], fmt[25]]);
                }
                let channels = u16::from_le_bytes([fmt[2], fmt[3]]);
                let bits = u16::from_le_bytes([fmt[14], fmt[15]]);
                let align = u16::from_le_bytes([fmt[12], fmt[13]]);
                if !matches!((tag, bits), (1, 8 | 16 | 24 | 32) | (3, 32 | 64))
                    || channels == 0
                    || align == 0
                    || channels.checked_mul(bits / 8) != Some(align)
                    || fmt[4..8] == [0; 4]
                {
                    return Err(invalid(
                        "Unsupported WAV format; use uncompressed PCM or IEEE float.",
                    ));
                }
                block = Some(align);
            }
            b"data" if data.is_none() => data = Some(size),
            b"data" => return Err(invalid("Multiple WAV data chunks are not supported.")),
            _ => {}
        }
        pos += size % 2;
    }
    match (block, data) {
        (Some(block), Some(size)) if size > 0 && size.is_multiple_of(u64::from(block)) => Ok(()),
        _ => Err(invalid("Missing or incomplete WAV audio frames.")),
    }
}

#[derive(Clone, Debug)]
pub struct JobStore {
    root: PathBuf,
    jobs: PathBuf,
}

impl JobStore {
    /// `root` is the existing private capture-store root, normally protected by AppData's instance lock.
    pub fn open(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let jobs = root.join("transcription-jobs");
        let new_directory = !jobs.try_exists()?;
        private_directory(&jobs)?;
        if new_directory {
            sync_dir(&root)?;
        }
        Ok(Self { root, jobs })
    }

    pub fn enqueue_file(&self, path: &Path, selection: &EngineSelection) -> io::Result<Job> {
        let path = checked_path(path)?;
        check_wav(&path)?;
        validate_selection(selection)?;
        let tmp = tempfile::Builder::new()
            .prefix("file-")
            .tempdir_in(&self.jobs)?;
        publish(
            tmp.path(),
            "job.json",
            &Manifest {
                source: JobSource::File(path),
                selection: selection.clone(),
            },
            false,
        )?;
        let dir = tmp.keep();
        sync_dir(&self.jobs)?;
        self.get(dir.file_name().unwrap().to_str().unwrap())
    }

    /// Repeated recovery of one take always returns the original job, even if settings have since changed. Use `reselect` for an intentional pending-job retry with new settings.
    pub fn enqueue_take(&self, take_id: &str, selection: &EngineSelection) -> io::Result<Job> {
        if !(1..=100).contains(&take_id.len())
            || !take_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        {
            return Err(invalid("Invalid capture-store take ID."));
        }
        let id = format!("take-{take_id}");
        let dir = self.directory(&id)?;
        private_directory(&dir)?;
        match self.get(&id) {
            Ok(existing) => return Ok(existing),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        validate_selection(selection)?;
        let manifest = Manifest {
            source: JobSource::Take(take_id.to_owned()),
            selection: selection.clone(),
        };
        match publish(&dir, "job.json", &manifest, false) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            other => other?,
        }
        sync_dir(&self.jobs)?;
        self.get(&id)
    }

    pub fn list(&self) -> io::Result<Vec<Job>> {
        Ok(self.scan()?.jobs)
    }

    pub fn scan(&self) -> io::Result<JobListing> {
        let mut listing = JobListing::default();
        for entry in fs::read_dir(&self.jobs)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || is_link(&fs::symlink_metadata(entry.path())?) {
                continue;
            }
            let id = entry.file_name();
            let Some(id) = id.to_str().filter(|s| valid_job_id(s)) else {
                continue;
            };
            match self.get(id) {
                Ok(job) => {
                    if let Err(e) = self.clear_abandoned_export(id) {
                        listing
                            .unavailable
                            .push((id.to_owned(), format!("Temporary audio cleanup: {e}")));
                    }
                    listing.jobs.push(job);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {} // creation interrupted before publishing a job
                Err(e) => listing.unavailable.push((id.to_owned(), e.to_string())),
            }
        }
        listing.jobs.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        listing.unavailable.sort_unstable();
        Ok(listing)
    }

    pub fn get(&self, id: &str) -> io::Result<Job> {
        self.read_job(id).map(|(job, _)| job)
    }

    /// Inspect the manifest and current result together, without moving or repairing any files.
    pub fn read_job(&self, id: &str) -> io::Result<(Job, Option<JobResult>)> {
        let dir = self.directory(id)?;
        let manifest: Manifest = serde_json::from_reader(File::open(dir.join("job.json"))?)?;
        let (status, result) = match self.result(id) {
            Ok(Some(result)) => (JobStatus::Completed, Some(result)),
            Ok(None) => (JobStatus::Pending, None),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => (JobStatus::DamagedResult, None),
            Err(e) => return Err(e),
        };
        Ok((
            Job {
                id: id.to_owned(),
                source: manifest.source,
                selection: manifest.selection,
                status,
            },
            result,
        ))
    }

    pub fn result(&self, id: &str) -> io::Result<Option<JobResult>> {
        match File::open(self.directory(id)?.join("result.json")) {
            Ok(f) => {
                let result: JobResult = serde_json::from_reader(BufReader::new(f)).map_err(
                    |error: serde_json::Error| {
                        if error.is_io() {
                            io::Error::from(error)
                        } else {
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("Damaged transcription result: {error}"),
                            )
                        }
                    },
                )?;
                // Corrections may remove words; the engine never commits an empty raw transcript.
                if result.raw.trim().is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Damaged transcription result: empty raw text.",
                    ));
                }
                Ok(Some(result))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn reselect(&self, id: &str, selection: &EngineSelection) -> io::Result<Job> {
        validate_selection(selection)?;
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let job = self.get(id)?;
        if job.status == JobStatus::Completed {
            return Err(invalid("This job already has a committed result."));
        }
        publish(
            &dir,
            "job.json",
            &Manifest {
                source: job.source,
                selection: selection.clone(),
            },
            true,
        )?;
        self.get(id)
    }

    /// Blocking worker entry point. A duplicate concurrent run gets WouldBlock. A retry after publication simply reads the original result.
    pub fn run(&self, id: &str, vocabulary: &Vocabulary) -> io::Result<JobResult> {
        self.run_with(id, |job, dir| self.recognize(job, dir, vocabulary))
    }

    fn run_with(
        &self,
        id: &str,
        recognize: impl FnOnce(&Job, &Path) -> io::Result<JobResult>,
    ) -> io::Result<JobResult> {
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let (job, previous) = self.read_job(id)?;
        if let Some(result) = previous {
            return Ok(result);
        }
        let result = recognize(&job, &dir)?;
        // Inspection and failed retries leave the damaged file in place. Sync a uniquely named copy before atomically replacing it.
        let repair = job.status == JobStatus::DamagedResult;
        if repair {
            let mut original = File::open(dir.join("result.json"))?;
            let mut backup = tempfile::Builder::new()
                .prefix("result.damaged-")
                .suffix(".json")
                .tempfile_in(&dir)?;
            io::copy(&mut original, backup.as_file_mut())?;
            backup.as_file().sync_all()?;
            backup.keep()?;
            sync_dir(&dir)?;
        }
        publish(&dir, "result.json", &result, repair)?;
        Ok(result)
    }

    fn recognize(&self, job: &Job, dir: &Path, vocabulary: &Vocabulary) -> io::Result<JobResult> {
        let mut engine = CrispAsr::new(&job.selection.executable, &job.selection.model)
            .map_err(io::Error::other)?;
        if let Some(language) = &job.selection.language {
            engine = engine.with_language(language).map_err(io::Error::other)?;
        }
        let (raw, recovery_warning) = match &job.source {
            JobSource::File(path) => {
                let path = checked_path(path)?;
                check_wav(&path)?;
                (engine.transcribe_wav(path).map_err(io::Error::other)?, None)
            }
            JobSource::Take(take_id) => {
                let mut recovered = Store::open(&self.root)?.recover(take_id)?;
                let summary = recovered.summary();
                if summary.frames == 0
                    || summary.frames
                        > u64::from(u32::MAX - 36) / (2 * u64::from(summary.format.channels))
                {
                    return Err(invalid(
                        "Take has no PCM frames, or exceeds the engine's single RIFF/WAVE input limit.",
                    ));
                }
                let warning = match (summary.state, summary.tail) {
                    (_, Tail::Short(_) | Tail::Damaged(_)) => Some("Transcribed only the recoverable prefix; the original journal is unchanged.".into()),
                    (State::Interrupted, _) => Some("Transcribed an interrupted take up to its last saved frame.".into()),
                    _ => None,
                };
                // One deterministic disposable name per job. A hard exit can strand the export; discovery or the next attempt clears only that name while holding this job's OS lock.
                remove_export(dir)?;
                let mut wav = tempfile::Builder::new()
                    .prefix("working")
                    .suffix(".wav")
                    .rand_bytes(0)
                    .tempfile_in(dir)?;
                recovered.write_wav(wav.as_file_mut())?;
                drop(recovered);
                let raw = engine
                    .transcribe_wav(wav.path())
                    .map_err(io::Error::other)?;
                wav.close()?;
                (raw, warning)
            }
        };
        let corrected = vocabulary.apply(&raw);
        Ok(JobResult {
            raw,
            corrected,
            recovery_warning,
        })
    }

    /// Explicitly start a detached-from-capture worker. Retain the handle to receive its result or error; dropping a handle does not cancel a job.
    pub fn spawn(
        &self,
        id: &str,
        vocabulary: Vocabulary,
    ) -> io::Result<JoinHandle<io::Result<JobResult>>> {
        let store = self.clone();
        let id = id.to_owned();
        thread::Builder::new()
            .name("utterlane-transcription".into())
            .spawn(move || store.run(&id, &vocabulary))
    }

    fn directory(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_job_id(id) {
            return Err(invalid("Invalid transcription job ID."));
        }
        let dir = self.jobs.join(id);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if is_link(&meta) || !meta.is_dir() => {
                Err(invalid("Expected a regular private job directory."))
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(dir),
        }
    }

    fn clear_abandoned_export(&self, id: &str) -> io::Result<()> {
        let dir = self.directory(id)?;
        if !dir.join("working.wav").try_exists()? {
            return Ok(());
        }
        match lock_job(&dir) {
            Ok(_lock) => remove_export(&dir),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn valid_job_id(id: &str) -> bool {
    (id.starts_with("take-") || id.starts_with("file-"))
        && (6..=105).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn validate_selection(selection: &EngineSelection) -> io::Result<()> {
    if selection.executable.is_absolute() && selection.model.is_absolute() {
        Ok(())
    } else {
        Err(invalid(
            "Select the absolute local engine and GGUF model paths.",
        ))
    }
}

fn private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(invalid("Expected a private local job directory."));
    }
    Ok(())
}

fn lock_job(dir: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("worker.lock"))?;
    f.try_lock()?;
    Ok(f)
}

fn remove_export(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join("working.wav")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn sync_dir(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

fn publish(dir: &Path, name: &str, data: &impl Serialize, replace: bool) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file_mut(), data)?;
    tmp.as_file().sync_all()?;
    let path = dir.join(name);
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    sync_dir(dir)
}

pub fn run_command(
    root: &Path,
    settings: &Settings,
    command: &str,
    args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(command, "transcribe" | "import") {
        settings.require_history()?;
    }
    let jobs = JobStore::open(root)?;
    let selection = || -> io::Result<EngineSelection> {
        Ok(EngineSelection {
            executable: settings
                .engine
                .clone()
                .ok_or_else(|| invalid("Select a local CrispASR executable in settings."))?,
            model: settings
                .model
                .clone()
                .ok_or_else(|| invalid("Select a local GGUF model in settings."))?,
            language: None,
        })
    };
    let mut pending = Vec::new();
    let mut failed = false;
    match (command, args) {
        ("jobs", []) => {
            let listing = jobs.scan()?;
            for j in listing.jobs {
                println!("{}\t{:?}\t{:?}", j.id, j.status, j.source);
            }
            for (id, why) in listing.unavailable {
                eprintln!("Job {id}: {why}");
            }
            return Ok(());
        }
        ("result", [id]) => {
            let job = jobs.get(id)?;
            let result = jobs
                .result(&job.id)?
                .ok_or_else(|| invalid("Job is pending; there is no committed result yet."))?;
            if let Some(warning) = result.recovery_warning {
                eprintln!("{warning}");
            }
            println!("{}", result.corrected);
            return Ok(());
        }
        ("transcribe", [id]) => {
            // Resuming a previously enqueued take uses its durable selection, even when current settings are unavailable.
            match jobs.get(&format!("take-{id}")) {
                Ok(job) => pending.push(current_selection_for_retry(&jobs, job, settings)?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    pending.push(jobs.enqueue_take(id, &selection()?)?)
                }
                Err(e) => return Err(e.into()),
            }
        }
        ("import", [path]) => {
            let discovered = discover(Path::new(path))?;
            for (path, why) in discovered.skipped {
                eprintln!("Skipped {}: {why}", path.display());
            }
            if discovered.files.is_empty() {
                return Err(invalid("No supported WAV files found.").into());
            }
            // Re-importing an unfinished file retries its durable job; completed files can be deliberately transcribed again.
            let mut existing: std::collections::HashMap<_, _> = jobs
                .list()?
                .into_iter()
                .filter_map(|job| {
                    if job.status != JobStatus::Completed
                        && let JobSource::File(path) = &job.source
                    {
                        Some((path.clone(), job))
                    } else {
                        None
                    }
                })
                .collect();
            for file in discovered.files {
                let queued = match existing.remove(&file) {
                    Some(job) => current_selection_for_retry(&jobs, job, settings),
                    None => selection().and_then(|config| jobs.enqueue_file(&file, &config)),
                };
                match queued {
                    Ok(job) => pending.push(job),
                    Err(e) => {
                        failed = true;
                        eprintln!("Could not enqueue {}: {e}", file.display());
                    }
                }
            }
        }
        _ => {
            return Err(invalid(
                "Expected transcribe TAKE_ID, import PATH, jobs, or result JOB_ID.",
            )
            .into());
        }
    }
    let vocabulary = Vocabulary::new(&settings.vocabulary)?;
    // The explicit CLI command is itself the foreground worker. GUI callers use spawn or their own background queue.
    for job in pending {
        match jobs.run(&job.id, &vocabulary) {
            Ok(result) => {
                if let Some(warning) = result.recovery_warning {
                    eprintln!("{warning}");
                }
                println!("{}\t{}", job.id, result.corrected);
            }
            Err(e) => {
                failed = true;
                eprintln!("{} remains pending: {e}", job.id);
            }
        }
    }
    if failed {
        Err(io::Error::other("One or more speech jobs failed; their input was retained.").into())
    } else {
        Ok(())
    }
}

fn current_selection_for_retry(jobs: &JobStore, job: Job, settings: &Settings) -> io::Result<Job> {
    if job.status != JobStatus::Completed
        && let (Some(executable), Some(model)) = (&settings.engine, &settings.model)
        && (executable != &job.selection.executable || model != &job.selection.model)
    {
        return jobs.reselect(
            &job.id,
            &EngineSelection {
                executable: executable.clone(),
                model: model.clone(),
                language: job.selection.language.clone(),
            },
        );
    }
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successful_retry_preserves_each_damaged_copy_and_reuses_the_repaired_result() {
        let root = tempfile::tempdir().unwrap();
        let store = JobStore::open(root.path()).unwrap();
        let job = store
            .enqueue_take(
                "source",
                &EngineSelection {
                    executable: root.path().join("unused"),
                    model: root.path().join("unused.gguf"),
                    language: None,
                },
            )
            .unwrap();
        let dir = store.directory(&job.id).unwrap();
        let recovered = JobResult {
            raw: "synthetic words".into(),
            corrected: "Synthetic words".into(),
            recovery_warning: None,
        };
        for damage in [b"{first".as_slice(), b"{second"] {
            fs::write(dir.join("result.json"), damage).unwrap();
            assert_eq!(
                store
                    .run_with(&job.id, |_, _| Ok(recovered.clone()))
                    .unwrap(),
                recovered
            );
            assert_eq!(store.get(&job.id).unwrap().status, JobStatus::Completed);
            assert_eq!(
                store
                    .run_with(&job.id, |_, _| panic!("already repaired"))
                    .unwrap(),
                recovered
            );
        }
        let mut originals: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("result.damaged-")
            })
            .map(|entry| fs::read(entry.path()).unwrap())
            .collect();
        originals.sort();
        assert_eq!(originals, [b"{first".to_vec(), b"{second".to_vec()]);
    }
}
