//! Explicit model acquisition. All operations except catalog display belong on the host's single transfer worker.

use crate::preferences::CatalogEntry;
use local_asr::{AsrError, MODEL_CATALOG, ModelArtifact, ModelKind};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::{Builder, NamedTempFile, TempPath};

const SPEAKER_SELECTION: &str = "selected-speaker";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Transferring { bytes: u64, total: u64 },
    Verifying,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Storage {
    Reference,
    Copy,
}

#[derive(Clone, Debug)]
pub(crate) enum LocalKind {
    CustomSpeech,
    Speaker,
}

#[derive(Clone, Debug)]
pub(crate) struct LocalModel {
    pub kind: LocalKind,
    pub path: PathBuf,
}

pub(crate) enum AcquiredModel {
    Speech(PathBuf),
    CopiedSpeech(TempPath, PathBuf),
    Speaker(PathBuf),
}

pub fn catalog() -> Vec<CatalogEntry> {
    MODEL_CATALOG
        .iter()
        .map(|entry| CatalogEntry {
            id: entry.id.into(),
            label: entry.name.into(),
            filename: entry.filename.into(),
            bytes: entry.bytes,
            source: entry.url.into(),
            speaker: entry.kind == ModelKind::Speaker,
        })
        .collect()
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// `root` is the opened AppData root. Neither the view nor a picked filename supplies the destination or download URL.
pub(crate) fn download_model(
    root: &Path,
    id: &str,
    progress: impl FnMut(Progress),
) -> io::Result<AcquiredModel> {
    let entry = MODEL_CATALOG
        .iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| invalid("This model is not in the pinned catalog."))?;
    if entry.url.is_empty() {
        return Err(invalid("This speaker model is local-only. Choose the local Q5_K file in Models."));
    }
    download_artifact(root, entry, progress, download)
}

pub(crate) fn activate_installed(
    root: &Path,
    id: &str,
    progress: impl FnMut(Progress),
) -> io::Result<Option<AcquiredModel>> {
    let entry = MODEL_CATALOG.iter().find(|entry| entry.id == id)
        .ok_or_else(|| invalid("This model is not in the pinned catalog."))?;
    activate_artifact(root, entry, progress)
}

fn activate_artifact(
    root: &Path,
    entry: &ModelArtifact,
    mut progress: impl FnMut(Progress),
) -> io::Result<Option<AcquiredModel>> {
    let directory = models_directory(root)?;
    match check_directory(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return if entry.url.is_empty() {
                Err(invalid("This speaker model is local-only. Choose the local Q5_K file in Models."))
            } else {
                Ok(None)
            }
        }
        Err(error) => return Err(error),
    }
    let path = directory.join(entry.filename);
    if !regular_file_exists(&path)? {
        return if entry.url.is_empty() {
            Err(invalid("This speaker model is local-only. Choose the local Q5_K file in Models."))
        } else {
            Ok(None)
        };
    }
    progress(Progress::Verifying);
    let path = match verify(entry, &path) {
        Ok(path) => path,
        Err(error) if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::NotFound) => {
            return if entry.url.is_empty() { Err(error) } else { Ok(None) };
        }
        Err(error) => return Err(error),
    };
    complete_catalog_selection(root, entry, path, Storage::Copy).map(Some)
}

fn download_artifact(
    root: &Path,
    entry: &ModelArtifact,
    progress: impl FnMut(Progress),
    fetch: impl FnOnce(&ModelArtifact, &mut File, &mut dyn FnMut(Progress)) -> io::Result<()>,
) -> io::Result<AcquiredModel> {
    let path = install_artifact(root, entry, None, progress, fetch)?;
    complete_catalog_selection(root, entry, path, Storage::Copy)
}

pub(crate) fn import_local(
    root: &Path,
    model: &LocalModel,
    storage: Storage,
    progress: impl FnMut(Progress),
) -> io::Result<AcquiredModel> {
    match &model.kind {
        LocalKind::CustomSpeech => import_speech(MODEL_CATALOG, root, &model.path, storage, progress),
        LocalKind::Speaker => select_speaker_with_storage(
            MODEL_CATALOG, root, &model.path, storage, progress,
        ).map(AcquiredModel::Speaker),
    }
}

fn import_speech(
    catalog: &[ModelArtifact],
    root: &Path,
    source: &Path,
    storage: Storage,
    progress: impl FnMut(Progress),
) -> io::Result<AcquiredModel> {
    let file_name = source.file_name().and_then(|name| name.to_str());
    if let Some(entry) = catalog.iter().find(|entry| {
        entry.kind == ModelKind::Speech
            && file_name.is_some_and(|name| name.eq_ignore_ascii_case(entry.filename))
    }) {
        let path = import_artifact(root, entry, source, storage, progress)?;
        return Ok(AcquiredModel::Speech(path));
    }
    import_custom(root, source, storage, progress)
}

fn complete_catalog_selection(
    root: &Path,
    entry: &ModelArtifact,
    path: PathBuf,
    storage: Storage,
) -> io::Result<AcquiredModel> {
    match entry.kind {
        ModelKind::Speech => Ok(AcquiredModel::Speech(path)),
        ModelKind::Speaker => {
            save_speaker_selection(root, entry, &path, storage)?;
            Ok(AcquiredModel::Speaker(path))
        }
    }
}

fn import_artifact(
    root: &Path,
    entry: &ModelArtifact,
    source: &Path,
    storage: Storage,
    mut progress: impl FnMut(Progress),
) -> io::Result<PathBuf> {
    match storage {
        Storage::Reference => {
            progress(Progress::Verifying);
            verify(entry, &local_file(source)?)
        }
        Storage::Copy => install_artifact(root, entry, Some(source), progress, download),
    }
}

fn import_custom(
    root: &Path,
    source: &Path,
    storage: Storage,
    mut progress: impl FnMut(Progress),
) -> io::Result<AcquiredModel> {
    let source = local_file(source)?;
    if matches!(storage, Storage::Reference) {
        progress(Progress::Verifying);
        local_asr::validate_model_file(&source).map_err(io::Error::other)?;
        return Ok(AcquiredModel::Speech(source));
    }
    // A header check before copying can reject a bad source without transferring it. The verification stage belongs to the actual selected file.
    local_asr::validate_model_file(&source).map_err(io::Error::other)?;
    let dir = ensure_model_dir(root)?;
    if source.parent() == Some(dir.as_path()) {
        progress(Progress::Verifying);
        return Ok(AcquiredModel::Speech(source));
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // Keep the selected source stable while copying.
    }
    let file = options.open(&source)?;
    let metadata = file.metadata()?;
    let total = metadata.len();
    let mut staged = Builder::new().prefix(".custom-").suffix(".gguf").tempfile_in(&dir)
        .map_err(|error| io::Error::new(error.kind(), "Cannot create a private model file."))?;
    copy_bytes(&file, staged.as_file_mut(), total, &mut progress)?;
    let after = file.metadata()?;
    if after.len() != total || after.modified()? != metadata.modified()? {
        return Err(invalid("The selected model changed while copying it."));
    }
    staged.as_file().sync_all()?;
    let staged = staged.into_temp_path();
    progress(Progress::Verifying);
    local_asr::validate_model_file(&staged).map_err(io::Error::other)?;
    let name = staged.file_name().and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix('.')).expect("generated model filename");
    let destination = dir.join(name);
    // Keep ownership of this file until the controller validates it against the active engine.
    Ok(AcquiredModel::CopiedSpeech(staged, destination))
}

fn install_artifact(
    root: &Path,
    entry: &ModelArtifact,
    source: Option<&Path>,
    mut progress: impl FnMut(Progress),
    fetch: impl FnOnce(&ModelArtifact, &mut File, &mut dyn FnMut(Progress)) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let dir = ensure_model_dir(root)?;
    let destination = dir.join(entry.filename);
    let source = source.map(local_file).transpose()?;
    if regular_file_exists(&destination)? {
        let installed = destination.canonicalize()?;
        if source.as_ref() == Some(&installed) {
            progress(Progress::Verifying);
            return verify(entry, &installed);
        }
        // A retry needs no network when the installed bytes still match. An explicit import always validates the actual file the user picked.
        if source.is_none() {
            progress(Progress::Verifying);
            match verify(entry, &installed) {
                Ok(path) => return Ok(path),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {}
                Err(e) => return Err(e),
            }
        }
    }
    let mut staged = temporary_file(&dir)?;
    match source {
        Some(source) => {
            let file = File::open(source)?;
            if file.metadata()?.len() != entry.bytes {
                return Err(invalid(
                    "File size does not match the selected catalog model.",
                ));
            }
            copy_bytes(file, staged.as_file_mut(), entry.bytes, &mut progress)?;
        }
        None => fetch(entry, staged.as_file_mut(), &mut progress)?,
    }
    staged.as_file().sync_all()?;
    // Close the writer before verify_local reopens with read-only sharing on Windows. TempPath still owns cleanup on every error path.
    let staged = staged.into_temp_path();
    progress(Progress::Verifying);
    verify(entry, &staged)?;
    staged.persist(&destination).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(&dir)?.sync_all()?;
    destination.canonicalize()
}

fn verify(entry: &ModelArtifact, path: &Path) -> io::Result<PathBuf> {
    entry.verify_local(path).map_err(|e| {
        let kind = match &e {
            AsrError::Io(_, cause) if cause.kind() != io::ErrorKind::UnexpectedEof => cause.kind(),
            _ => io::ErrorKind::InvalidData,
        };
        io::Error::new(kind, e)
    })
}

fn temporary_file(dir: &Path) -> io::Result<NamedTempFile> {
    // tempfile adds the user's private directory to its error chain. Surface the cause category, without exporting that path to diagnostics.
    NamedTempFile::new_in(dir).map_err(|error| {
        let kind = error.kind();
        io::Error::new(kind, format!("Cannot create a private model file: {kind}."))
    })
}

fn check_directory(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(invalid("Expected a private local models directory."));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(invalid(
                "The models directory must be private to your account.",
            ));
        }
    }
    Ok(())
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true; // Includes directory junctions.
        }
    }
    meta.file_type().is_symlink()
}

fn regular_file_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => Ok(true),
        Ok(_) => Err(invalid(
            "Expected a regular file in the private model store.",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn check_local_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.to_string_lossy().chars().any(char::is_control) {
        return Err(invalid("Choose a local absolute path."));
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        {
            return Err(invalid("Network and device paths are not supported."));
        }
    }
    Ok(())
}

pub(crate) fn models_directory(root: &Path) -> io::Result<PathBuf> {
    // --data-dir also accepts relative roots. Reject remote/device prefixes before resolving them or accessing their contents.
    let root = std::path::absolute(root)?;
    check_local_path(&root)?;
    let root = root.canonicalize()?;
    check_local_path(&root)?;
    Ok(root.join("models"))
}

fn ensure_model_dir(root: &Path) -> io::Result<PathBuf> {
    let dir = models_directory(root)?;
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = fs::DirBuilder::new();
    match builder.create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    check_directory(&dir)?;
    Ok(dir)
}

fn local_file(path: &Path) -> io::Result<PathBuf> {
    check_local_path(path)?;
    let path = path.canonicalize()?;
    check_local_path(&path)?;
    if !path.metadata()?.is_file() {
        return Err(invalid("Choose a regular local GGUF file."));
    }
    Ok(path)
}

fn copy_bytes(
    mut input: impl Read,
    output: &mut File,
    total: u64,
    progress: &mut dyn FnMut(Progress),
) -> io::Result<()> {
    let mut buffer = [0u8; 64 * 1024];
    let mut bytes = 0;
    let mut last_update = Instant::now();
    progress(Progress::Transferring { bytes, total });
    loop {
        let count = match input.read(&mut buffer) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            break;
        }
        if count as u64 > total - bytes {
            return Err(invalid("Transfer exceeds the catalog size."));
        }
        output.write_all(&buffer[..count])?;
        bytes += count as u64;
        if bytes == total || last_update.elapsed() >= Duration::from_millis(125) {
            progress(Progress::Transferring { bytes, total });
            last_update = Instant::now();
        }
    }
    if bytes != total {
        return Err(invalid(
            "Transfer ended before the catalog size was reached.",
        ));
    }
    Ok(())
}

fn download(
    entry: &ModelArtifact,
    output: &mut File,
    progress: &mut dyn FnMut(Progress),
) -> io::Result<()> {
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let windows = std::env::var_os("SystemRoot")
            .ok_or_else(|| io::Error::other("Windows system directory unavailable."))?;
        let mut command = Command::new(PathBuf::from(windows).join("System32/curl.exe"));
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
    };
    #[cfg(not(windows))]
    let mut command = Command::new("curl");

    // Disable user curl configuration before every other option. Only the pinned public URL is passed to curl; model paths stay in the parent.
    let mut child = command
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--globoff",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "8",
            "--connect-timeout",
            "30",
            "--speed-limit",
            "1",
            "--speed-time",
            "60",
            "--",
        ])
        .arg(entry.url)
        .env_remove("SSLKEYLOGFILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| {
            io::Error::other("Cannot start system curl. Import the local catalog file instead.")
        })?;
    let stdout = child.stdout.take().expect("curl stdout was piped");
    let result = copy_bytes(stdout, output, entry.bytes, progress);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(io::Error::other(
            "Model download failed. Retry or import the local catalog file.",
        ));
    }
    Ok(())
}

fn select_speaker_with_storage(
    entries: &[ModelArtifact],
    root: &Path,
    source: &Path,
    storage: Storage,
    mut progress: impl FnMut(Progress),
) -> io::Result<PathBuf> {
    let source = local_file(source)?;
    let size = source.metadata()?.len();
    let mut candidates = entries
        .iter()
        .filter(|e| e.kind == ModelKind::Speaker && e.bytes == size);
    let mut entry = candidates
        .next()
        .ok_or_else(|| invalid("Choose the speaker GGUF listed in the model catalog."))?;
    if let Some(second) = candidates.next() {
        progress(Progress::Verifying);
        entry = [entry, second]
            .into_iter()
            .chain(candidates)
            .find(|e| verify(e, &source).is_ok())
            .ok_or_else(|| invalid("File does not match a catalog speaker model."))?;
    }
    let selected = import_artifact(root, entry, &source, storage, progress)?;
    save_speaker_selection(root, entry, &selected, storage)?;
    Ok(selected)
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct SpeakerReference {
    id: String,
    path: PathBuf,
}

fn save_speaker_selection(
    root: &Path,
    entry: &ModelArtifact,
    path: &Path,
    storage: Storage,
) -> io::Result<()> {
    let dir = ensure_model_dir(root)?;
    let mut reference = temporary_file(&dir)?;
    match storage {
        Storage::Copy => reference.as_file_mut().write_all(entry.id.as_bytes())?,
        Storage::Reference => serde_json::to_writer(reference.as_file_mut(), &SpeakerReference {
            id: entry.id.into(),
            path: path.to_owned(),
        })?,
    }
    reference.as_file().sync_all()?;
    reference
        .persist(dir.join(SPEAKER_SELECTION))
        .map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(&dir)?.sync_all()?;
    Ok(())
}

/// Worker-only restore: a saved path is only a reference, never evidence that its bytes still match.
pub fn selected_speaker(root: &Path) -> io::Result<Option<PathBuf>> {
    restore_speaker_from(MODEL_CATALOG, root)
}

fn restore_speaker_from(entries: &[ModelArtifact], root: &Path) -> io::Result<Option<PathBuf>> {
    let dir = models_directory(root)?;
    if let Err(e) = check_directory(&dir) {
        return if e.kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(e)
        };
    }
    let marker = dir.join(SPEAKER_SELECTION);
    if !regular_file_exists(&marker)? {
        return Ok(None);
    }
    const MAX_SELECTION_BYTES: u64 = 256 * 1024;
    let mut record = String::new();
    File::open(marker)?.take(MAX_SELECTION_BYTES + 1).read_to_string(&mut record)?;
    if record.len() as u64 > MAX_SELECTION_BYTES {
        return Err(invalid("The saved speaker selection is too large."));
    }
    let reference = if record.starts_with('{') {
        Some(serde_json::from_str::<SpeakerReference>(&record)?)
    } else {
        None
    };
    let id = reference.as_ref().map_or(record.as_str(), |value| value.id.as_str());
    let entry = entries
        .iter()
        .find(|e| e.kind == ModelKind::Speaker && e.id == id)
        .ok_or_else(|| invalid("Saved speaker selection is not in the pinned catalog."))?;
    if let Some(reference) = reference {
        return verify(entry, &reference.path).map(Some);
    }
    let file = dir.join(entry.filename);
    if !regular_file_exists(&file)? {
        return Err(invalid(
            "Selected speaker model is missing. Choose it again.",
        ));
    }
    verify(entry, &file).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: ModelArtifact = ModelArtifact {
        id: "fixture-speaker",
        name: "Fixture",
        kind: ModelKind::Speaker,
        filename: "catalog.gguf",
        url: "https://model.invalid/pinned/catalog.gguf",
        bytes: 130004,
        sha256: "e68ad29d28d4403db22913f19409be91d5adec2d13943cd892be5f05cbf093c5",
    };

    fn fixture() -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.resize(130004, b'a');
        bytes
    }

    fn no_download(_: &ModelArtifact, _: &mut File, _: &mut dyn FnMut(Progress)) -> io::Result<()> {
        panic!("Import or verified cache hit attempted a download")
    }

    #[test]
    fn downloaded_speaker_model_is_selected_and_restored_without_another_download() {
        let root = tempfile::tempdir().unwrap();
        let downloaded = download_artifact(root.path(), &FIXTURE, |_| {}, |_, file, _| {
            file.write_all(&fixture())
        })
        .unwrap();
        let installed = root.path().join("models/catalog.gguf").canonicalize().unwrap();
        assert!(matches!(downloaded, AcquiredModel::Speaker(path) if path == installed));
        assert_eq!(restore_speaker_from(&[FIXTURE], root.path()).unwrap(), Some(installed));

        let legacy = tempfile::tempdir().unwrap();
        let cached = install_artifact(legacy.path(), &FIXTURE, None, |_| {}, |_, file, _| {
            file.write_all(&fixture())
        })
        .unwrap();
        assert_eq!(restore_speaker_from(&[FIXTURE], legacy.path()).unwrap(), None);
        download_artifact(legacy.path(), &FIXTURE, |_| {}, no_download).unwrap();
        assert_eq!(restore_speaker_from(&[FIXTURE], legacy.path()).unwrap(), Some(cached));
    }

    #[test]
    fn corrupt_speaker_download_preserves_the_previous_selection() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let source = outside.path().join("speaker.gguf");
        fs::write(&source, fixture()).unwrap();
        let selected = select_speaker_with_storage(&[FIXTURE], root.path(), &source, Storage::Reference, |_| {})
            .unwrap();

        let result = download_artifact(root.path(), &FIXTURE, |_| {}, |_, file, _| {
            let mut bytes = fixture();
            *bytes.last_mut().unwrap() ^= 1;
            file.write_all(&bytes)
        });
        assert!(result.is_err());
        assert_eq!(restore_speaker_from(&[FIXTURE], root.path()).unwrap(), Some(selected));
        assert!(!root.path().join("models/catalog.gguf").exists());
    }

    #[test]
    fn shared_picker_does_not_treat_a_corrupt_catalog_filename_as_custom() {
        let app = tempfile::tempdir().unwrap();
        let entry = MODEL_CATALOG.iter().find(|entry| entry.kind == ModelKind::Speech).unwrap();
        let source = app.path().join(entry.filename);
        let bytes = [b"GGUF".as_slice(), &3u32.to_le_bytes(), &1u64.to_le_bytes(), &1u64.to_le_bytes(), b"fixture"].concat();
        fs::write(&source, &bytes).unwrap();
        let model = LocalModel { kind: LocalKind::CustomSpeech, path: source };

        assert!(import_local(app.path(), &model, Storage::Reference, |_| {}).is_err());
        assert!(!app.path().join("models").exists());
        assert!(import_local(app.path(), &model, Storage::Copy, |_| {}).is_err());
        assert!(!app.path().join("models").join(entry.filename).exists());
        assert_eq!(fs::read(&model.path).unwrap(), bytes);
    }

    #[test]
    fn shared_picker_verifies_catalog_reference_and_copies_to_the_managed_name() {
        let app = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let entry = ModelArtifact { kind: ModelKind::Speech, ..FIXTURE };
        let source = outside.path().join(entry.filename);
        fs::write(&source, fixture()).unwrap();

        assert!(matches!(import_speech(&[entry], app.path(), &source, Storage::Reference, |_| {}).unwrap(),
            AcquiredModel::Speech(path) if path == source.canonicalize().unwrap()));
        assert!(!app.path().join("models").exists());
        assert!(matches!(import_speech(&[entry], app.path(), &source, Storage::Copy, |_| {}).unwrap(),
            AcquiredModel::Speech(path) if path == app.path().join("models/catalog.gguf").canonicalize().unwrap()));
        assert_eq!(fs::read(source).unwrap(), fixture());
    }

    #[test]
    fn catalog_activation_reuses_only_verified_installed_bytes() {
        let app = tempfile::tempdir().unwrap();
        let entry = ModelArtifact { kind: ModelKind::Speech, ..FIXTURE };
        assert!(activate_artifact(app.path(), &entry, |_| panic!("no file to verify")).unwrap().is_none());
        assert!(!app.path().join("models").exists());
        let installed = download_artifact(app.path(), &entry, |_| {}, |_, file, _| file.write_all(&fixture())).unwrap();
        let AcquiredModel::Speech(path) = installed else { panic!("expected installed speech") };
        let mut events = Vec::new();
        assert!(matches!(activate_artifact(app.path(), &entry, |event| events.push(event)).unwrap(),
            Some(AcquiredModel::Speech(selected)) if selected == path));
        assert_eq!(events, vec![Progress::Verifying]);

        let mut bytes = fixture();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, &bytes).unwrap();
        assert!(activate_artifact(app.path(), &entry, |_| {}).unwrap().is_none());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn imports_verified_bytes_under_the_catalog_filename_and_reports_progress() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("renamed file.gguf");
        fs::write(&source, fixture()).unwrap();
        let mut events = Vec::new();
        let installed = install_artifact(
            root.path(),
            &FIXTURE,
            Some(&source),
            |p| events.push(p),
            no_download,
        )
        .unwrap();
        assert_eq!(
            installed,
            root.path()
                .join("models/catalog.gguf")
                .canonicalize()
                .unwrap()
        );
        assert_eq!(fs::read(installed).unwrap(), fs::read(source).unwrap());
        assert!(events.contains(&Progress::Transferring {
            bytes: 130004,
            total: 130004
        }));
        assert_eq!(events.last(), Some(&Progress::Verifying));
        assert_eq!(fs::read_dir(root.path().join("models")).unwrap().count(), 1);
    }

    #[test]
    fn a_referenced_catalog_model_is_verified_without_creating_a_model_store() {
        let app = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let source = outside.path().join("catalog.gguf");
        let mut bytes = fixture();
        fs::write(&source, &bytes).unwrap();
        let path = import_artifact(app.path(), &FIXTURE, &source, Storage::Reference, |_| {})
            .unwrap();
        assert_eq!(path, source.canonicalize().unwrap());
        assert!(!app.path().join("models").exists());
        assert_eq!(fs::read(&source).unwrap(), bytes);
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&source, &bytes).unwrap();
        assert!(import_artifact(app.path(), &FIXTURE, &source, Storage::Reference, |_| {}).is_err());
        assert!(!app.path().join("models").exists());
    }

    #[test]
    fn referenced_speaker_is_restored_without_a_copy() {
        let app = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let source = outside.path().join("speaker.gguf");
        fs::write(&source, fixture()).unwrap();
        let path = select_speaker_with_storage(&[FIXTURE], app.path(), &source, Storage::Reference, |_| {})
            .unwrap();
        assert_eq!(path, source.canonicalize().unwrap());
        assert_eq!(fs::read_dir(app.path().join("models")).unwrap().count(), 1);
        assert_eq!(restore_speaker_from(&[FIXTURE], app.path()).unwrap(), Some(path));
        fs::rename(&source, outside.path().join("moved.gguf")).unwrap();
        assert!(restore_speaker_from(&[FIXTURE], app.path()).is_err());
    }

    #[test]
    fn custom_copy_is_distinct_and_reference_never_copies() {
        let app = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let source = outside.path().join("custom.gguf");
        let bytes = [b"GGUF".as_slice(), &3u32.to_le_bytes(), &1u64.to_le_bytes(), &1u64.to_le_bytes(), b"fixture"].concat();
        fs::write(&source, &bytes).unwrap();
        let AcquiredModel::Speech(path) = import_custom(app.path(), &source, Storage::Reference, |_| {}).unwrap() else {
            panic!("expected a reference");
        };
        assert_eq!(path, source.canonicalize().unwrap());
        assert!(!app.path().join("models").exists());
        let AcquiredModel::CopiedSpeech(staged, copy) = import_custom(app.path(), &source, Storage::Copy, |_| {}).unwrap() else {
            panic!("expected a staged model");
        };
        assert!(!copy.exists());
        staged.persist_noclobber(&copy).unwrap();
        assert_ne!(path, copy);
        assert_eq!(fs::read(&source).unwrap(), bytes);
        fs::rename(&source, outside.path().join("moved.gguf")).unwrap();
        assert_eq!(fs::read(copy).unwrap(), bytes);
        assert!(!path.exists());
    }

    #[test]
    fn bad_digest_short_or_long_import_preserves_previous_install() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("user.gguf");
        let original = fixture();
        fs::write(&source, &original).unwrap();
        let installed =
            install_artifact(root.path(), &FIXTURE, Some(&source), |_| {}, no_download).unwrap();
        let mut bad_digest = original.clone();
        *bad_digest.last_mut().unwrap() = b'b';
        for input in [
            bad_digest,
            b"GGUF".to_vec(),
            [original.as_slice(), b"!"].concat(),
        ] {
            fs::write(&source, &input).unwrap();
            assert!(
                install_artifact(root.path(), &FIXTURE, Some(&source), |_| {}, no_download)
                    .is_err()
            );
            assert_eq!(fs::read(&installed).unwrap(), original);
            assert_eq!(fs::read(&source).unwrap(), input);
            assert_eq!(fs::read_dir(root.path().join("models")).unwrap().count(), 1);
        }
    }

    #[test]
    fn verified_download_can_be_reused_offline_without_selecting_it() {
        let root = tempfile::tempdir().unwrap();
        let fetch = |entry: &ModelArtifact, out: &mut File, report: &mut dyn FnMut(Progress)| {
            copy_bytes(fixture().as_slice(), out, entry.bytes, report)
        };
        let path = install_artifact(root.path(), &FIXTURE, None, |_| {}, fetch).unwrap();
        let reused = install_artifact(root.path(), &FIXTURE, None, |_| {}, no_download).unwrap();
        assert_eq!(path, reused);
        assert_eq!(fs::read(path).unwrap(), fixture());
        assert_eq!(selected_speaker(root.path()).unwrap(), None);
    }

    #[test]
    fn failed_transfer_never_publishes_even_if_the_bytes_match() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.gguf");
        fs::write(&source, fixture()).unwrap();
        let path =
            install_artifact(root.path(), &FIXTURE, Some(&source), |_| {}, no_download).unwrap();
        fs::write(&path, b"previous install").unwrap();
        let transfer = |entry: &ModelArtifact, out: &mut File, report: &mut dyn FnMut(Progress)| {
            copy_bytes(fixture().as_slice(), out, entry.bytes, report)?;
            Err(io::Error::other("transport failed"))
        };
        assert!(install_artifact(root.path(), &FIXTURE, None, |_| {}, transfer).is_err());
        assert_eq!(fs::read(path).unwrap(), b"previous install");
        assert_eq!(fs::read_dir(root.path().join("models")).unwrap().count(), 1);
    }

    #[test]
    fn restore_requires_explicit_choice_and_still_matching_speaker_bytes() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("renamed.gguf");
        fs::write(&source, fixture()).unwrap();
        let entries = [
            ModelArtifact {
                kind: ModelKind::Speech,
                id: "speech",
                ..FIXTURE
            },
            FIXTURE,
        ];
        assert!(select_speaker_with_storage(&entries[..1], root.path(), &source, Storage::Copy, |_| {}).is_err());
        let installed = select_speaker_with_storage(&entries, root.path(), &source, Storage::Copy, |_| {}).unwrap();
        assert_eq!(
            restore_speaker_from(&entries, root.path()).unwrap(),
            Some(installed.clone())
        );
        let mut wrong = fixture();
        *wrong.last_mut().unwrap() = 0;
        fs::write(&source, &wrong).unwrap();
        assert!(select_speaker_with_storage(&entries, root.path(), &source, Storage::Copy, |_| {}).is_err());
        assert_eq!(
            restore_speaker_from(&entries, root.path()).unwrap(),
            Some(installed.clone())
        );
        fs::write(&installed, wrong).unwrap();
        assert!(restore_speaker_from(&entries, root.path()).is_err());
        fs::write(&installed, fixture()).unwrap();
        fs::write(root.path().join("models").join(SPEAKER_SELECTION), "speech").unwrap();
        assert!(restore_speaker_from(&entries, root.path()).is_err());
    }

    #[test]
    fn unknown_id_is_rejected_before_any_transfer_or_directory_creation() {
        let root = tempfile::tempdir().unwrap();
        assert!(download_model(root.path(), "../unlisted.gguf", |_| {}).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn downloaded_stream_cannot_publish_wrong_digest_or_exceed_disk_budget() {
        let root = tempfile::tempdir().unwrap();
        let full = fixture();
        let mut corrupt = full.clone();
        corrupt[64 * 1024] ^= 1;
        for payload in [
            corrupt,
            b"GGUF".to_vec(),
            [full.as_slice(), &[0; 10]].concat(),
        ] {
            let fetch =
                |entry: &ModelArtifact, out: &mut File, report: &mut dyn FnMut(Progress)| {
                    let result = copy_bytes(payload.as_slice(), out, entry.bytes, report);
                    assert!(out.metadata()?.len() <= entry.bytes);
                    result
                };
            assert!(install_artifact(root.path(), &FIXTURE, None, |_| {}, fetch).is_err());
            assert_eq!(fs::read_dir(root.path().join("models")).unwrap().count(), 0);
        }
    }

    #[test]
    fn local_only_speaker_entry_cannot_start_a_network_download() {
        let root = tempfile::tempdir().unwrap();
        let result = download_model(root.path(), "nemotron-3-diarization-q5_k", |_| {});
        match result {
            Err(error) => assert!(error.to_string().contains("local-only"), "{error}"),
            Ok(_) => panic!("a local-only speaker model started a download"),
        }
        fs::create_dir_all(root.path().join("models")).unwrap();
        assert!(activate_installed(root.path(), "nemotron-3-diarization-q5_k", |_| {}).is_err());
    }

    #[test]
    fn catalog_distinguishes_speech_and_speaker_and_discloses_the_pinned_source() {
        let rows = catalog();
        assert_eq!(rows.len(), MODEL_CATALOG.len());
        for entry in MODEL_CATALOG {
            let row = rows.iter().find(|row| row.id == entry.id).unwrap();
            assert_eq!(row.speaker, entry.kind == ModelKind::Speaker);
            assert_eq!(row.source, entry.url);
            assert_eq!(row.filename, entry.filename);
            assert_eq!(row.bytes, entry.bytes);
        }
        assert_eq!(
            rows.iter().find(|row| row.speaker).unwrap().id,
            "nemotron-3-diarization-q8_0"
        );
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("unknown.gguf");
        fs::write(&source, fixture()).unwrap();
        assert!(select_speaker_with_storage(MODEL_CATALOG, root.path(), &source, Storage::Copy, |_| {}).is_err());
        assert_eq!(selected_speaker(root.path()).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn linked_store_cannot_escape_the_private_root() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join("models")).unwrap();
        let source = root.path().join("local.gguf");
        fs::write(&source, fixture()).unwrap();
        assert!(
            install_artifact(root.path(), &FIXTURE, Some(&source), |_| {}, no_download).is_err()
        );
        assert!(selected_speaker(root.path()).is_err());
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }
}
