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
        "The notebook or delivery settings changed. The original take is still available; choose a new destination.",
    )
}

/// Deliver `body` exactly once to a selected Markdown destination. The private
/// receipt directory must survive the application and be unique to this take.
pub fn deliver(
    receipt_dir: &Path,
    destination: &Path,
    separator: &str,
    body: &str,
) -> io::Result<()> {
    append(receipt_dir, destination, separator, body, None).map(|_| ())
}

fn append(
    receipt_dir: &Path,
    destination: &Path,
    separator: &str,
    body: &str,
    allowed: Option<&[Stamp]>,
) -> io::Result<Stamp> {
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
    fs::create_dir_all(receipt_dir)?;
    let receipt = receipt_dir.join("markdown-delivery.json");
    let previous: Option<Intent> = match File::open(&receipt) {
        Ok(file) => Some(serde_json::from_reader(file)?),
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
        if let Some(original) = saved.original
            && stamp(&mut file, original.len)? != original
        {
            return Err(conflict());
        }
        saved
    } else {
        let original = stamp(&mut file, length)?;
        if let Some(allowed) = allowed
            && !allowed.contains(&original)
        {
            return Err(conflict());
        }
        let mut preceding = vec![0; length.min(4096) as usize];
        file.seek(SeekFrom::Start(length - preceding.len() as u64))?;
        file.read_exact(&mut preceding)?;
        let addition = if length == 0 {
            body.to_owned()
        } else {
            format!("{separator}{body}")
        };
        let intent = Intent {
            destination: path,
            offset: length,
            preceding,
            addition,
            original: Some(original),
        };
        let mut staged = tempfile::NamedTempFile::new_in(receipt_dir)?;
        serde_json::to_writer(staged.as_file_mut(), &intent)?;
        staged.as_file().sync_all()?;
        staged.persist_noclobber(&receipt)?;
        #[cfg(unix)]
        File::open(receipt_dir)?.sync_all()?;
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
    stamp(&mut file, intent.offset + expected.len() as u64)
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
        for &b in &buf[..n] {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
        }
        remaining -= n as u64;
    }
    Ok(Stamp { len, hash })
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
    Ok(root.join("notes").join(format!("note-{id}")))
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
}

/// Freeze the explicitly selected destination and render date/time against capture start, before recognition. Reopening an existing snapshot never changes it.
pub fn prepare(
    root: &Path,
    id: &str,
    started: SystemTime,
    prefs: &NotesPreferences,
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
    let (path, baseline) = match &prefs.destination {
        Destination::Notebook(path) => {
            let mut file = File::open(path)?;
            file.try_lock_shared()?;
            let len = file.metadata()?.len();
            (path.clone(), Some(stamp(&mut file, len)?))
        }
        Destination::Folder(folder) => {
            let mut path = folder.join(format!("{id}.md"));
            let mut suffix = 1u32;
            while path.try_exists()? {
                suffix += 1;
                path = folder.join(format!("{id}-{suffix}.md"));
            }
            (path, None)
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
        },
    )?;
    Ok(path)
}

/// Exact text staged for the destination, including rendered prefix; survives a conflict, restart, or changes to the recognition result.
pub fn text(root: &Path, id: &str) -> io::Result<String> {
    load(directory(root, id)?.join("body.json"))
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
    let dir = directory(root, id)?;
    let _lock = lock(root)?;
    let plan: Plan = load(dir.join("plan.json"))?;
    if plan.id != id {
        return Err(conflict());
    }
    let body: String = match text(root, id) {
        Ok(saved) => saved,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let source = transcript
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("No committed text to deliver"))?;
            let body = format!("{}{source}", plan.prefix);
            publish(&dir, "body.json", &body)?;
            body
        }
        Err(e) => return Err(e),
    };
    if dir.join("skipped.json").try_exists()? {
        return Err(invalid("Delivery was explicitly skipped; use notes text"));
    }
    if dir.join("done.json").try_exists()? {
        verify_prefix(&plan.path, load(dir.join("done.json"))?)?;
        return Ok(plan.path);
    }
    let completed = if let Some(baseline) = plan.baseline {
        let mut latest = None;
        for sibling in fs::read_dir(root.join("notes"))? {
            let path = sibling?.path();
            if path == dir
                || !path.join("plan.json").try_exists()?
                || path.join("skipped.json").try_exists()?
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
        append(&dir, &plan.path, &plan.separator, &body, Some(&allowed))?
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
        file.persist_noclobber(&plan.path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        completed
    };
    publish(&dir, "done.json", &completed)?;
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
