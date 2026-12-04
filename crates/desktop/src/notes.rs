use crate::transcription::is_link;
mod direct_cleanup;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize)]
struct Intent {
    destination: PathBuf,
    offset: u64,
    preceding: Vec<u8>,
    addition: String,
    #[serde(default)]
    original: Option<Stamp>,
}

fn conflict() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "The notebook or delivery settings changed. No conflicting Markdown was overwritten.",
    )
}

#[derive(Serialize, Deserialize)]
struct VerifiedAppend {
    destination: PathBuf,
    offset: u64,
    completed: Stamp,
    // Old pending appends kept only the last bytes before the addition. Record the missing prefix stamp while the verified notebook is still locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before_preceding: Option<Stamp>,
}

/// Deliver `body` exactly once to a selected Markdown destination. The private
/// receipt directory must survive the application and be unique to this take.
pub fn deliver(
    receipt_dir: &Path,
    destination: &Path,
    separator: &str,
    body: &str,
) -> io::Result<()> {
    validate_note(destination, body)?;
    if let Some(parent) = receipt_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        match check_directory(parent) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    fs::create_dir_all(receipt_dir)?;
    check_directory(receipt_dir)?;
    let _lock = lock(receipt_dir)?;
    let receipt = receipt_dir.join("markdown-verified.json");
    match load::<VerifiedAppend>(receipt) {
        Ok(saved) => {
            direct_cleanup::finish(receipt_dir, &saved)?;
            if destination.canonicalize()? != saved.destination {
                return Err(conflict());
            }
            let mut file = File::open(destination)?;
            file.try_lock_shared()?;
            if stamp(&mut file, saved.completed.len)? != saved.completed {
                return Err(conflict());
            }
            let separator = if saved.offset == 0 { "" } else { separator };
            if saved.completed.len.checked_sub(saved.offset)
                != Some((separator.len() + body.len()) as u64)
            {
                return Err(conflict());
            }
            file.seek(SeekFrom::Start(saved.offset))?;
            let mut bytes = [0; 8192];
            for chunk in [separator, body]
                .iter()
                .flat_map(|s| s.as_bytes().chunks(8192))
            {
                file.read_exact(&mut bytes[..chunk.len()])?;
                if &bytes[..chunk.len()] != chunk {
                    return Err(conflict());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let saved = append(receipt_dir, destination, separator, body, None)?;
            #[cfg(unix)]
            File::open(saved.destination.parent().ok_or_else(conflict)?)?.sync_all()?;
            publish(receipt_dir, "markdown-verified.json", &saved)?;
            direct_cleanup::remove_just_verified(receipt_dir)?;
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

fn validate_note(destination: &Path, body: &str) -> io::Result<()> {
    if body.is_empty()
        || !destination
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("md"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Select a Markdown file and a nonempty note",
        ));
    }
    Ok(())
}

fn append(
    receipt_dir: &Path,
    destination: &Path,
    separator: &str,
    body: &str,
    allowed: Option<&[Stamp]>,
) -> io::Result<VerifiedAppend> {
    validate_note(destination, body)?;
    fs::create_dir_all(receipt_dir)?;
    let receipt = receipt_dir.join("markdown-delivery.json");
    let previous: Option<Intent> = match load(receipt.clone()) {
        Ok(intent) => Some(intent),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(previous.is_none() && allowed.is_none())
        .truncate(false)
        .open(destination)?;
    file.try_lock()?;
    let path = destination.canonicalize()?;
    if allowed.is_some() && path != destination {
        return Err(conflict());
    }
    let length = file.metadata()?.len();
    let intent = if let Some(saved) = previous {
        let expected_prefix = if saved.offset == 0 { "" } else { separator };
        if saved.destination != path
            || saved.addition.strip_prefix(expected_prefix) != Some(body)
            || length < saved.offset
        {
            return Err(conflict());
        }
        match (saved.original, allowed) {
            (Some(original), _) if stamp(&mut file, original.len)? != original => {
                return Err(conflict());
            }
            (None, Some(allowed)) if !allowed.contains(&stamp(&mut file, saved.offset)?) => {
                // A managed legacy intent omitted the prefix stamp. Its saved suffix alone cannot rule out edits earlier in the notebook.
                return Err(conflict());
            }
            _ => {}
        }
        saved
    } else {
        let original = stamp(&mut file, length)?;
        if let Some(allowed) = allowed
            && !allowed.contains(&original)
        {
            return Err(conflict());
        }
        let addition = if length == 0 {
            body.to_owned()
        } else {
            format!("{separator}{body}")
        };
        let intent = Intent {
            destination: path,
            offset: length,
            // The full original stamp covers this boundary; only legacy intents need their saved bytes.
            preceding: Vec::new(),
            addition,
            original: Some(original),
        };
        publish(receipt_dir, "markdown-delivery.json", &intent)?;
        intent
    };

    // A prior attempt may have written none, some, or all of the intended bytes.
    // Verify the boundary and refrain from overwriting edits made by another app.
    let boundary = intent
        .offset
        .checked_sub(intent.preceding.len() as u64)
        .ok_or_else(conflict)?;
    file.seek(SeekFrom::Start(boundary))?;
    let mut preceding = vec![0; intent.preceding.len()];
    file.read_exact(&mut preceding)?;
    if preceding != intent.preceding {
        return Err(conflict());
    }
    let expected = intent.addition.as_bytes();
    let present = (length - intent.offset).min(expected.len() as u64) as usize;
    let mut found = vec![0; present];
    file.read_exact(&mut found)?;
    if found != expected[..present] {
        return Err(conflict());
    }
    if present < expected.len() {
        file.write_all(&expected[present..])?;
    }
    file.sync_all()?;
    Ok(VerifiedAppend {
        destination: intent.destination,
        offset: intent.offset,
        completed: stamp(&mut file, intent.offset + expected.len() as u64)?,
        before_preceding: if intent.original.is_none() && boundary != 0 {
            Some(stamp(&mut file, boundary)?)
        } else {
            None
        },
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    len: u64,
    hash: u64,
}

// Detect ordinary external edits, including same-length edits outside the append boundary. Not intended as an adversarial authentication primitive.
fn stamp(file: &mut File, len: u64) -> io::Result<Stamp> {
    file.rewind()?;
    let mut remaining = len;
    let mut hash = 0xcbf29ce484222325u64;
    let mut buf = [0; 32 * 1024];
    while remaining > 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        hash = extend_stamp(hash, &buf[..n]);
        remaining -= n as u64;
    }
    Ok(Stamp { len, hash })
}

fn extend_stamp(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Destination {
    Notebook(PathBuf),
    Folder(PathBuf),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotesPreferences {
    pub destination: Destination,
    pub prefix: String,
    pub separator: String,
}

impl NotesPreferences {
    pub fn selected(
        destination: Destination,
        prefix: String,
        separator: String,
    ) -> io::Result<Self> {
        let destination = match destination {
            Destination::Notebook(path) => {
                let path = path.canonicalize()?;
                if !path.is_file()
                    || !path
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("md"))
                {
                    return Err(invalid("Select an existing .md notebook"));
                }
                Destination::Notebook(path)
            }
            Destination::Folder(path) => {
                let path = path.canonicalize()?;
                if !path.is_dir() {
                    return Err(invalid("Select an existing folder"));
                }
                Destination::Folder(path)
            }
        };
        Ok(Self {
            destination,
            prefix,
            separator,
        })
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}
fn directory(root: &Path, id: &str) -> io::Result<PathBuf> {
    if id.is_empty()
        || id.len() > 100
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(invalid("Invalid take ID"));
    }
    let notes = root.join("notes");
    let dir = notes.join(format!("note-{id}"));
    for path in [&notes, &dir] {
        match check_directory(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    Ok(dir)
}

fn check_directory(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(invalid("Expected an ordinary Notes directory"));
    }
    Ok(())
}

pub(crate) fn has_plan(root: &Path, id: &str) -> io::Result<bool> {
    match load::<Plan>(directory(root, id)?.join("plan.json")) {
        Ok(plan) if plan.id == id => Ok(true),
        Ok(_) => Err(conflict()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn remove_retry_file(dir: &Path, name: &str) -> io::Result<()> {
    let path = dir.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => fs::remove_file(path)?,
        Ok(_) => return Err(invalid("Unexpected entry in place of a Notes retry file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn clear_retry_files(dir: &Path) -> io::Result<()> {
    remove_retry_file(dir, "markdown-delivery.json")?;
    remove_retry_file(dir, "body.json")
}
fn lock(root: &Path) -> io::Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("notes.lock"))?;
    lock.try_lock()?;
    Ok(lock)
}
fn publish(dir: &Path, name: &str, value: &impl Serialize) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(tmp.as_file_mut(), value)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dir.join(name))?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}
fn load<T: serde::de::DeserializeOwned>(path: PathBuf) -> io::Result<T> {
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(invalid("Expected an ordinary private Notes record"));
    }
    Ok(serde_json::from_reader(File::open(path)?)?)
}

#[derive(Serialize, Deserialize)]
struct Plan {
    id: String,
    start_ns: u64,
    path: PathBuf,
    prefix: String,
    separator: String,
    baseline: Option<Stamp>,
    #[serde(default)]
    unverified_notebook: bool,
}

fn load_plan(dir: &Path, id: &str) -> io::Result<Plan> {
    let plan: Plan = load(dir.join("plan.json"))?;
    if plan.id != id {
        return Err(conflict());
    }
    Ok(plan)
}

enum Terminal {
    Delivered(Stamp),
    Discarded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    Pending,
    Confirmed,
    Uncertain,
}

pub struct DeliveryStatus {
    pub destination: PathBuf,
    pub state: DeliveryState,
    pub can_retry: bool,
    pub has_staged_entry: bool,
}

/// Project the last durable delivery state without opening the external destination.
pub fn delivery_state(root: &Path, id: &str) -> io::Result<DeliveryStatus> {
    let dir = directory(root, id)?;
    let plan = load_plan(&dir, id)?;
    let terminal = terminal(&dir)?;
    let has_staged_entry = terminal.is_none() && dir.join("body.json").try_exists()?;
    let can_retry = terminal.is_none() && !plan.unverified_notebook && !dir.join("skipped.json").try_exists()?;
    let state = match terminal {
        Some(Terminal::Delivered(_)) => DeliveryState::Confirmed,
        _ if has_staged_entry || !can_retry => DeliveryState::Uncertain,
        _ => DeliveryState::Pending,
    };
    Ok(DeliveryStatus { destination: plan.path, state, can_retry, has_staged_entry })
}

fn staged_entry(dir: &Path) -> io::Result<Option<String>> {
    if terminal(dir)?.is_some() {
        return Ok(None);
    }
    match load(dir.join("body.json")) {
        Ok(body) => Ok(Some(body)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Checkpoint a text-off result before its job completion becomes durable. The selected Notes plan is the authority for this separate private copy.
pub(crate) fn stage_for_delivery(root: &Path, id: &str, transcript: &str) -> io::Result<()> {
    let dir = directory(root, id)?;
    let plan = match load_plan(&dir, id) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        plan => plan?,
    };
    if plan.unverified_notebook || transcript.trim().is_empty() {
        return Ok(());
    }
    // This stage only touches the same take, so a notebook write for another take need not delay the checkpoint.
    let _take_lock = lock(&dir)?;
    if terminal(&dir)?.is_none() {
        let _ = stage_entry(&dir, &plan, || Ok(transcript))?;
    }
    Ok(())
}

fn stage_entry<S: AsRef<str>>(
    dir: &Path,
    plan: &Plan,
    transcript: impl FnOnce() -> io::Result<S>,
) -> io::Result<String> {
    if let Some(body) = staged_entry(dir)? {
        return Ok(body);
    }
    let source = transcript()?;
    let source = source.as_ref();
    if source.is_empty() {
        return Err(invalid("No committed text to deliver"));
    }
    let body = format!("{}{source}", plan.prefix);
    publish(dir, "body.json", &body)?;
    Ok(body)
}

/// Use the frozen entry, or format still-available text using the same capture-start plan. Never read the notebook to display an entry.
pub fn prepared_entry(
    root: &Path,
    id: &str,
    transcript: impl FnOnce() -> io::Result<String>,
) -> io::Result<String> {
    let dir = directory(root, id)?;
    let plan = load_plan(&dir, id)?;
    match staged_entry(&dir)? {
        Some(body) => Ok(body),
        None => Ok(format!("{}{}", plan.prefix, transcript()?)),
    }
}

/// Recover a session's transcript from the frozen delivery copy before a confirming retry removes it.
pub fn staged_transcript(root: &Path, id: &str) -> io::Result<Option<String>> {
    let dir = directory(root, id)?;
    let plan = load_plan(&dir, id)?;
    staged_entry(&dir)?.map(|body| {
        body.strip_prefix(&plan.prefix).map(str::to_owned).ok_or_else(conflict)
    }).transpose()
}

// Only a readable completion receipt or positive discard decision authorizes removing the two known retry files.
fn terminal(dir: &Path) -> io::Result<Option<Terminal>> {
    match load(dir.join("done.json")) {
        Ok(stamp) => return Ok(Some(Terminal::Delivered(stamp))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    match load(dir.join("discarded.json")) {
        Ok(true) => Ok(Some(Terminal::Discarded)),
        Ok(false) => Err(invalid("Invalid Notes discard receipt")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Freeze the explicitly selected destination and render date/time against capture start, before recognition. Reopening an existing snapshot never changes it.
pub fn prepare(
    root: &Path,
    id: &str,
    started: SystemTime,
    prefs: &NotesPreferences,
) -> io::Result<PathBuf> {
    prepare_plan(root, id, started, prefs, false)
}

/// Recording can still produce a prepared entry when the notebook is unavailable at Start.
pub fn prepare_for_capture(
    root: &Path,
    id: &str,
    started: SystemTime,
    prefs: &NotesPreferences,
) -> io::Result<PathBuf> {
    prepare_plan(root, id, started, prefs, true)
}

fn prepare_plan(
    root: &Path,
    id: &str,
    started: SystemTime,
    prefs: &NotesPreferences,
    keep_unverified: bool,
) -> io::Result<PathBuf> {
    let dir = directory(root, id)?;
    let _lock = lock(root)?;
    match load::<Plan>(dir.join("plan.json")) {
        Ok(plan) if plan.id == id => return Ok(plan.path),
        Ok(_) => return Err(conflict()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let start_ns = started
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_nanos()).ok())
        .ok_or_else(|| invalid("Invalid capture start"))?;
    let local: DateTime<Local> = started.into();
    let prefix = prefs
        .prefix
        .replace("{date}", &local.format("%Y-%m-%d").to_string())
        .replace("{time}", &local.format("%H:%M").to_string());
    let (path, baseline, unverified_notebook) = match &prefs.destination {
        Destination::Notebook(path) => {
            let baseline = (|| -> io::Result<Stamp> {
                let mut file = File::open(path)?;
                file.try_lock_shared()?;
                let len = file.metadata()?.len();
                stamp(&mut file, len)
            })();
            // Preserve the selected destination and format for explicit export. Without a starting boundary there is no safe notebook append to retry.
            match baseline {
                Ok(stamp) => (path.clone(), Some(stamp), false),
                Err(_) if keep_unverified => (path.clone(), None, true),
                Err(error) => return Err(error),
            }
        }
        Destination::Folder(folder) => {
            let mut path = folder.join(format!("{id}.md"));
            let mut suffix = 1u32;
            while path.try_exists()? {
                suffix += 1;
                path = folder.join(format!("{id}-{suffix}.md"));
            }
            (path, None, false)
        }
    };
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        File::open(root)?.sync_all()?;
        File::open(root.join("notes"))?.sync_all()?;
    }
    publish(
        &dir,
        "plan.json",
        &Plan {
            id: id.into(),
            start_ns,
            path: path.clone(),
            prefix,
            separator: prefs.separator.clone(),
            baseline,
            unverified_notebook,
        },
    )?;
    Ok(path)
}

/// Read the private retry copy, including its prefix, while delivery is unconfirmed. A confirmed note lives in the selected Markdown file.
pub fn text(root: &Path, id: &str) -> io::Result<String> {
    let dir = directory(root, id)?;
    let _lock = lock(root)?;
    load_plan(&dir, id)?;
    let _take_lock = lock(&dir)?;
    if let Some(state) = terminal(&dir)? {
        clear_retry_files(&dir)?;
        return Err(invalid(match state {
            Terminal::Delivered(_) => "Already delivered; read the selected Markdown file",
            Terminal::Discarded => "Private Notes retry copy discarded",
        }));
    }
    load(dir.join("body.json"))
}

fn verify_prefix(path: &Path, expected: Stamp) -> io::Result<()> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() < expected.len || stamp(&mut file, expected.len)? != expected {
        return Err(conflict());
    }
    Ok(())
}

/// Deliver the supplied committed text. A retry can pass `None`: the frozen text is authoritative. Failure never removes the source or appends to a different destination.
pub fn deliver_take(root: &Path, id: &str, transcript: Option<&str>) -> io::Result<PathBuf> {
    deliver_take_using(root, id, || {
        transcript.ok_or_else(|| invalid("No committed text to deliver"))
    })
}

/// Resolve a transcript only if neither a completion receipt nor a frozen retry copy exists.
pub fn deliver_take_using<S: AsRef<str>>(
    root: &Path,
    id: &str,
    transcript: impl FnOnce() -> io::Result<S>,
) -> io::Result<PathBuf> {
    let dir = directory(root, id)?;
    let _lock = lock(root)?;
    let plan = load_plan(&dir, id)?;
    let _take_lock = lock(&dir)?;
    if let Some(state) = terminal(&dir)? {
        clear_retry_files(&dir)?;
        let Terminal::Delivered(completed) = state else {
            return Err(invalid("Private Notes retry copy discarded"));
        };
        verify_prefix(&plan.path, completed).map_err(|e| {
            io::Error::new(e.kind(), format!("Already delivered, but the saved destination can no longer be verified: {e}. No new delivery attempted"))
        })?;
        return Ok(plan.path);
    }
    if plan.unverified_notebook {
        return Err(invalid("The selected notebook was unavailable when recording started. Save or copy the prepared entry."));
    }
    let body = stage_entry(&dir, &plan, transcript)?;
    if dir.join("skipped.json").try_exists()? {
        return Err(invalid("Delivery was explicitly skipped; use notes text"));
    }
    let completed = if let Some(baseline) = plan.baseline {
        let mut latest = None;
        for sibling in fs::read_dir(root.join("notes"))? {
            let path = sibling?.path();
            if path == dir
                || !path.join("plan.json").try_exists()?
                || path.join("skipped.json").try_exists()?
                || path.join("discarded.json").try_exists()?
            {
                continue;
            }
            let other: Plan = load(path.join("plan.json"))?;
            if other.baseline.is_none() || other.path != plan.path {
                continue;
            }
            let key = (other.start_ns, &other.id);
            let earlier = key < (plan.start_ns, &plan.id);
            if !path.join("done.json").try_exists()? {
                if earlier {
                    return Err(io::Error::other(format!(
                        "Deliver or explicitly skip earlier take {} first",
                        other.id
                    )));
                }
                continue;
            }
            if !earlier {
                return Err(io::Error::other(format!(
                    "Later take {} was already delivered; use notes text rather than appending out of order",
                    other.id
                )));
            }
            if latest.as_ref().is_none_or(|(ns, id, _)| key > (*ns, id)) {
                latest = Some((
                    other.start_ns,
                    other.id,
                    load::<Stamp>(path.join("done.json"))?,
                ));
            }
        }
        let mut allowed = vec![baseline];
        if let Some((_, _, previous)) = latest {
            verify_prefix(&plan.path, previous)?;
            allowed.push(previous);
        }
        append(&dir, &plan.path, &plan.separator, &body, Some(&allowed))?.completed
    } else {
        let parent = plan
            .path
            .parent()
            .ok_or_else(|| invalid("Missing notes folder"))?;
        if parent.canonicalize()? != parent {
            return Err(conflict());
        }
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(body.as_bytes())?;
        file.as_file().sync_all()?;
        let completed = stamp(file.as_file_mut(), body.len() as u64)?;
        file.persist_noclobber(&plan.path).map_err(|e| {
            if e.error.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(io::ErrorKind::AlreadyExists, "The note file exists without a completion receipt. Delivery is uncertain; inspect the file and staged text before discarding the retry")
            } else {
                e.error
            }
        })?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        completed
    };
    publish(&dir, "done.json", &completed)?;
    clear_retry_files(&dir)?;
    Ok(plan.path)
}

/// Relinquish this take's place in notebook order, without removing text or undoing any external write.
pub fn skip(root: &Path, id: &str) -> io::Result<()> {
    let _lock = lock(root)?;
    let dir = directory(root, id)?;
    let _: Plan = load(dir.join("plan.json"))?;
    if dir.join("done.json").try_exists()? {
        return Err(invalid("Take already delivered"));
    }
    if !dir.join("skipped.json").try_exists()? {
        publish(&dir, "skipped.json", &true)?;
    }
    Ok(())
}

/// Explicitly abandon a retry, including conflicted/partially written deliveries. Publish the terminal decision before unlinking either private copy; never modify the external notebook.
pub fn discard(root: &Path, id: &str) -> io::Result<()> {
    let dir = directory(root, id)?;
    let _lock = lock(root)?;
    load_plan(&dir, id)?;
    let _take_lock = lock(&dir)?;
    if terminal(&dir)?.is_none() {
        publish(&dir, "discarded.json", &true)?;
    }
    clear_retry_files(&dir)
}

/// Targeted maintenance for a known take, including legacy completions and interrupted cleanup. An unconfirmed retry is never implicitly discarded.
pub fn cleanup_confirmed(root: &Path, id: &str) -> io::Result<bool> {
    let dir = directory(root, id)?;
    let _lock = lock(root)?;
    load_plan(&dir, id)?;
    let _take_lock = lock(&dir)?;
    if terminal(&dir)?.is_none() {
        return Ok(false);
    }
    clear_retry_files(&dir)?;
    Ok(true)
}

/// Resume the gap between writing a terminal receipt and removing retry text, also present in workspaces created before those were separate steps. Do not open the external Markdown or change a pending delivery.
pub fn resume_retry_cleanup(root: &Path) -> io::Result<()> {
    let managed = resume_managed_cleanup(root);
    let direct = direct_cleanup::resume(root);
    managed.and(direct)
}

fn resume_managed_cleanup(root: &Path) -> io::Result<()> {
    let notes = root.join("notes");
    match check_directory(&notes) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    }
    let mut first_error = None;
    for entry in fs::read_dir(notes)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|name| name.strip_prefix("note-")) else {
            continue;
        };
        let result = (|| -> io::Result<()> {
            let dir = directory(root, id)?;
            if (dir.join("body.json").try_exists()?
                || dir.join("markdown-delivery.json").try_exists()?)
                && (dir.join("done.json").try_exists()?
                    || dir.join("discarded.json").try_exists()?)
            {
                // Recheck the plan identity and terminal evidence under the regular Notes lock immediately before unlinking.
                cleanup_confirmed(root, id)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}
