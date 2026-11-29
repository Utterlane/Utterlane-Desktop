use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
struct Intent {
    destination: PathBuf,
    offset: u64,
    preceding: Vec<u8>,
    addition: String,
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
        .create(previous.is_none())
        .truncate(false)
        .open(destination)?;
    file.try_lock()?;
    let path = destination.canonicalize()?;
    let length = file.metadata()?.len();
    let intent = if let Some(saved) = previous {
        let expected_prefix = if saved.offset == 0 { "" } else { separator };
        if saved.destination != path
            || saved.addition.strip_prefix(expected_prefix) != Some(body)
            || length < saved.offset
        {
            return Err(conflict());
        }
        saved
    } else {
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
    Ok(())
}
