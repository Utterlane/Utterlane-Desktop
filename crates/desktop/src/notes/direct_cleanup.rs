use super::*;

const PENDING: &str = "markdown-delivery.json";
const VERIFIED: &str = "markdown-verified.json";

// Immediately after append the caller verified the exact addition against the notebook, including older intents without a full baseline stamp.
pub(super) fn remove_just_verified(dir: &Path) -> io::Result<()> {
    ordinary_file(&dir.join(PENDING))?;
    remove_retry_file(dir, PENDING)
}

// A linked receipt or intent cannot establish ownership of a private retry file.
fn ordinary_file(path: &Path) -> io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) || !meta.is_file() {
        return Err(invalid("Unexpected direct-export record"));
    }
    let file = File::open(path)?;
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&file.metadata()?);
    #[cfg(windows)]
    let links = link_count(&file)?;
    if links != 1 {
        return Err(invalid("Linked direct-export record"));
    }
    Ok(file)
}

#[cfg(windows)]
fn link_count(file: &File) -> io::Result<u32> {
    use std::{ffi::c_void, os::windows::io::AsRawHandle};
    #[repr(C)]
    #[derive(Default)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            file: *mut c_void,
            class: i32,
            data: *mut c_void,
            size: u32,
        ) -> i32;
    }
    let mut info = FileStandardInfo::default();
    // SAFETY: FileStandardInfo (class 1) receives its correctly sized buffer through a live File handle.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            1,
            (&raw mut info).cast(),
            size_of::<FileStandardInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(info.number_of_links)
}

// Caller holds the same per-export lock used to publish the original receipt. Never resolve or open the recorded Markdown path.
pub(super) fn finish(dir: &Path, saved: &VerifiedAppend) -> io::Result<()> {
    let pending = match ordinary_file(&dir.join(PENDING)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    ordinary_file(&dir.join(VERIFIED))?;
    let intent: Intent = serde_json::from_reader(pending)?;
    validate_note(&intent.destination, &intent.addition)?;
    if !intent.destination.is_absolute()
        || saved.destination != intent.destination
        || saved.offset != intent.offset
        || saved.completed.len.checked_sub(saved.offset) != Some(intent.addition.len() as u64)
        || intent.preceding.len() as u64 > intent.offset
        || intent.preceding.len() > 4096
    {
        return Err(conflict());
    }
    let original_hash = match intent.original {
        Some(original) if original.len == intent.offset => original.hash,
        None if intent.preceding.len() as u64 == intent.offset => {
            extend_stamp(0xcbf29ce484222325, &intent.preceding)
        }
        None => {
            let prefix = saved.before_preceding.ok_or_else(conflict)?;
            if prefix.len != intent.offset - intent.preceding.len() as u64 {
                return Err(conflict());
            }
            extend_stamp(prefix.hash, &intent.preceding)
        }
        _ => return Err(conflict()),
    };
    if extend_stamp(original_hash, intent.addition.as_bytes()) != saved.completed.hash {
        return Err(conflict());
    }
    remove_retry_file(dir, PENDING)
}

fn resume_one(dir: &Path) -> io::Result<()> {
    check_directory(dir)?;
    let saved_path = dir.join(VERIFIED);
    // Probe before locking: an ordinary pending delivery has no receipt, and an already-clean delivery needs no work.
    for path in [saved_path.clone(), dir.join(PENDING)] {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => {
                result?;
            }
        }
    }
    let lock = ordinary_file(&dir.join("notes.lock"))?;
    lock.try_lock()?;
    let saved = serde_json::from_reader(ordinary_file(&saved_path)?)?;
    finish(dir, &saved)
}

pub(super) fn resume(root: &Path) -> io::Result<()> {
    let exports = root.join("note-delivery");
    match check_directory(&exports) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    }
    let mut first_error = None;
    for entry in fs::read_dir(exports)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(crate::transcription::valid_job_id)
            && let Err(e) = resume_one(&entry.path())
        {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)
}
