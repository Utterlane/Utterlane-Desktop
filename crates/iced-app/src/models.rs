//! Explicit model acquisition and the offline model catalog. All operations except catalog display belong on the host's single transfer worker. Hugging Face access is confined to the [`Hub`] adapter.

mod hf;

use crate::preferences::CatalogEntry;
pub(crate) use hf::HfHub;
use local_asr::{
    AsrError, MODEL_CATALOG, ModelArtifact, ModelKind, custom, supported_architecture,
    verify_file_bytes,
};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tempfile::{Builder, NamedTempFile, TempPath};

const SPEAKER_SELECTION: &str = "selected-speaker";
pub(crate) const MAX_CUSTOM_FILES: usize = 32;
pub(crate) const MAX_CUSTOM_BYTES: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Transferring { bytes: u64, total: u64 },
    Verifying,
}

pub(crate) type ProgressSink = Arc<dyn Fn(Progress) + Send + Sync>;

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

#[derive(Debug)]
pub(crate) enum AcquiredModel {
    Speech(PathBuf),
    CopiedSpeech(TempPath, PathBuf),
    Speaker(PathBuf),
}

/// One resolved Hugging Face repository. No `hf-hub` type crosses this boundary.
#[derive(Clone, Debug)]
pub(crate) struct HubRepo {
    pub id: String,
    pub name: String,
    pub license: Option<String>,
    pub revision: String,
    pub files: Vec<HubFile>,
}

#[derive(Clone, Debug)]
pub(crate) struct HubFile {
    pub path: String,
    pub bytes: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct HubDownload {
    pub repo_id: String,
    pub revision: String,
    pub remote_name: String,
}

/// The only Hugging Face boundary. A test or alternate client can replace it without changing catalog, UI or persistence code.
pub(crate) trait Hub: Send + Sync {
    fn resolve(&self, repo_id: &str) -> Result<HubRepo, String>;
    fn download(
        &self,
        request: &HubDownload,
        staging: &Path,
        progress: ProgressSink,
    ) -> Result<PathBuf, String>;
}

/// A resolved repository preview. It is not persisted until the user confirms it.
#[derive(Clone, Debug)]
pub(crate) struct HfPreview {
    pub repo_id: String,
    pub name: String,
    pub license: Option<String>,
    pub revision: String,
    pub selected: String,
    pub variants: Vec<HfPreviewVariant>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct HfPreviewVariant {
    pub quant: String,
    pub remote_name: String,
    pub filename: String,
    pub url: String,
    pub bytes: Option<u64>,
    pub sha256: Option<String>,
}

impl HfPreview {
    pub fn variant(&self, quant: &str) -> Option<&HfPreviewVariant> {
        self.variants.iter().find(|variant| variant.quant == quant)
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn display_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{:.0} MB", bytes as f64 / 1_000_000.0)
    }
}

/// Read the complete offline catalog: pinned native quants first, then user-added repositories. No network access occurs here.
pub(crate) fn catalog(root: &Path) -> io::Result<Vec<CatalogEntry>> {
    let dir = models_directory(root)?;
    let mut entries: Vec<CatalogEntry> = MODEL_CATALOG
        .iter()
        .map(|entry| CatalogEntry {
            id: entry.id.into(),
            label: entry.name.into(),
            family: entry.family.into(),
            family_name: entry.family_name.into(),
            quant: entry.quant.into(),
            remote_name: entry.filename.into(),
            bytes: Some(entry.bytes),
            sha256: Some(entry.sha256.into()),
            source: entry.url.into(),
            license: Some(entry.license.into()),
            ram_mib: entry.ram_mib,
            ram_measured: entry.ram_measured,
            guidance: entry.guidance.map(str::to_owned),
            kind: Some(entry.kind),
            user_added: false,
            repo_id: Some(entry.repo_id.into()),
            revision: Some(entry.revision.into()),
            expected_path: dir.join(entry.filename),
            architecture: None,
            preferred: false,
        })
        .collect();
    if let Ok(custom) = custom_catalog_entries(root) {
        entries.extend(custom);
    }
    Ok(entries)
}

fn custom_catalog_entries(root: &Path) -> io::Result<Vec<CatalogEntry>> {
    let mut entries = Vec::new();
    for catalog in custom::load_all(root)? {
        for variant in &catalog.variants {
            let expected_path =
                custom::variant_path(root, &catalog, variant).map_err(io::Error::other)?;
            let ram_mib = custom::estimate_ram_mib(catalog.kind, variant.bytes.unwrap_or(0));
            entries.push(CatalogEntry {
                id: custom_variant_id(&catalog.repo_id, &variant.quant),
                label: format!("{} {}", catalog.name, variant.quant),
                family: custom_family_id(&catalog.repo_id),
                family_name: catalog.name.clone(),
                quant: variant.quant.clone(),
                remote_name: variant.remote_name.clone(),
                bytes: variant.bytes,
                sha256: variant.sha256.clone(),
                source: variant.url.clone(),
                license: catalog.license.clone(),
                ram_mib: if catalog.kind.is_some() {
                    ram_mib
                } else {
                    None
                },
                ram_measured: false,
                guidance: None,
                kind: catalog.kind,
                user_added: true,
                repo_id: Some(catalog.repo_id.clone()),
                revision: Some(catalog.revision.clone()),
                expected_path,
                architecture: catalog.architecture.clone(),
                preferred: catalog.selected.as_deref() == Some(variant.quant.as_str()),
            });
        }
    }
    Ok(entries)
}

pub(crate) fn custom_family_id(repo_id: &str) -> String {
    format!("custom:{repo_id}")
}

pub(crate) fn custom_variant_id(repo_id: &str, quant: &str) -> String {
    format!("custom:{repo_id}:{quant}")
}

/// Verify every installed catalog file in bounded memory. A present file is ready only when its complete bytes match its pinned size and SHA-256.
pub(crate) fn ready_ids(root: &Path) -> io::Result<Vec<String>> {
    let mut ready = Vec::new();
    for entry in catalog(root)? {
        if entry.bytes.is_some()
            && entry.sha256.is_some()
            && entry.installable()
            && regular_file_exists(&entry.expected_path)?
            && verify_entry_file(&entry, &entry.expected_path).is_ok()
        {
            ready.push(entry.id);
        }
    }
    Ok(ready)
}

fn verify_entry_file(entry: &CatalogEntry, path: &Path) -> io::Result<()> {
    let (Some(bytes), Some(sha256)) = (entry.bytes, entry.sha256.as_deref()) else {
        return Err(invalid("This model has no complete size and SHA-256 pin."));
    };
    verify_file_bytes(&open_read(path)?, bytes, sha256).map_err(|error| {
        let kind = match &error {
            AsrError::Io(_, cause) if cause.kind() != io::ErrorKind::UnexpectedEof => cause.kind(),
            _ => io::ErrorKind::InvalidData,
        };
        io::Error::new(kind, error)
    })
}

fn open_read(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    options.open(path)
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        builder
    };
    builder.create(path)?;
    let meta = fs::symlink_metadata(path)?;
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

fn architecture_for(
    root: &Path,
    entry: &CatalogEntry,
    path: &Path,
) -> io::Result<local_asr::ModelKind> {
    let architecture = local_asr::gguf_architecture(path).map_err(io::Error::other)?;
    let kind = match entry.kind {
        Some(kind) => {
            if !supported_architecture(kind, &architecture) {
                if entry.user_added
                    && let Some(repo_id) = entry.repo_id.as_deref()
                {
                    let _ = custom::set_architecture(root, repo_id, &architecture, None);
                }
                return Err(other(format!(
                    "This model's GGUF architecture ({architecture}) is not supported by Utterlane. It was not enabled."
                )));
            }
            kind
        }
        None => {
            let (_, kind) = custom::classify(path).map_err(io::Error::other)?;
            let Some(kind) = kind else {
                if let Some(repo_id) = entry.repo_id.as_deref() {
                    let _ = custom::set_architecture(root, repo_id, &architecture, None);
                }
                return Err(other(format!(
                    "This model's GGUF architecture ({architecture}) is not supported by Utterlane. The file was not enabled."
                )));
            };
            if let Some(repo_id) = entry.repo_id.as_deref() {
                custom::set_architecture(root, repo_id, &architecture, Some(kind))
                    .map_err(io::Error::other)?;
            }
            kind
        }
    };
    Ok(kind)
}

/// `root` is the opened AppData root. Neither the view nor a picked filename supplies the destination or download URL.
pub(crate) fn download_model(
    root: &Path,
    entry: &CatalogEntry,
    hub: &dyn Hub,
    progress: ProgressSink,
) -> io::Result<AcquiredModel> {
    let (Some(_bytes), Some(_sha256)) = (entry.bytes, entry.sha256.as_deref()) else {
        return Err(invalid("This model has no complete size and SHA-256 pin."));
    };
    let destination = &entry.expected_path;
    if regular_file_exists(destination)? {
        progress(Progress::Verifying);
        match verify_entry_file(entry, destination) {
            Ok(()) => {
                let kind = architecture_for(root, entry, destination)?;
                return complete_entry_selection(root, entry, destination.clone(), kind);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::NotFound
                ) => {}
            Err(error) => return Err(error),
        }
    }
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("The model destination has no parent directory."))?;
    ensure_directory(parent)?;
    let staging = Builder::new()
        .prefix(".staging-")
        .tempdir_in(parent)
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("Cannot create a private model staging directory: {error}"),
            )
        })?;
    let request = HubDownload {
        repo_id: entry
            .repo_id
            .clone()
            .ok_or_else(|| invalid("This model has no pinned Hugging Face repository."))?,
        revision: entry
            .revision
            .clone()
            .ok_or_else(|| invalid("This model has no pinned Hugging Face revision."))?,
        remote_name: entry.remote_name.clone(),
    };
    let staged = hub
        .download(&request, staging.path(), progress.clone())
        .map_err(other)?;
    let staged = ensure_staged_path(staging.path(), &staged)?;
    progress(Progress::Verifying);
    verify_entry_file(entry, &staged)?;
    let kind = architecture_for(root, entry, &staged)?;
    persist_staged(&staged, destination)?;
    let result = complete_entry_selection(root, entry, destination.clone(), kind)?;
    staging.close().ok();
    Ok(result)
}

fn complete_entry_selection(
    root: &Path,
    entry: &CatalogEntry,
    path: PathBuf,
    kind: ModelKind,
) -> io::Result<AcquiredModel> {
    match kind {
        ModelKind::Speaker => {
            save_speaker_selection(root, entry, &path, Storage::Copy)?;
            Ok(AcquiredModel::Speaker(path))
        }
        ModelKind::Speech => Ok(AcquiredModel::Speech(path)),
    }
}

fn ensure_staged_path(staging: &Path, staged: &Path) -> io::Result<PathBuf> {
    let staged = staged.canonicalize()?;
    let staging = staging.canonicalize()?;
    if !staged.starts_with(&staging) {
        return Err(invalid(
            "The downloaded model escaped its staging directory.",
        ));
    }
    if !staged.metadata()?.is_file() {
        return Err(invalid("The downloaded model is not a regular file."));
    }
    Ok(staged)
}

fn persist_staged(staged: &Path, destination: &Path) -> io::Result<()> {
    if regular_file_exists(destination)? {
        fs::remove_file(destination)?;
    }
    fs::rename(staged, destination)?;
    #[cfg(unix)]
    if let Some(parent) = destination.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

pub(crate) fn activate_installed(
    root: &Path,
    entry: &CatalogEntry,
    progress: ProgressSink,
) -> io::Result<Option<AcquiredModel>> {
    let path = &entry.expected_path;
    if !regular_file_exists(path)? {
        return Ok(None);
    }
    progress(Progress::Verifying);
    match verify_entry_file(entry, path) {
        Ok(()) => {
            let kind = architecture_for(root, entry, path)?;
            complete_entry_selection(root, entry, path.clone(), kind).map(Some)
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::NotFound
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn import_local(
    root: &Path,
    model: &LocalModel,
    storage: Storage,
    progress: impl FnMut(Progress),
) -> io::Result<AcquiredModel> {
    match &model.kind {
        LocalKind::CustomSpeech => {
            import_speech(MODEL_CATALOG, root, &model.path, storage, progress)
        }
        LocalKind::Speaker => {
            select_speaker_with_storage(MODEL_CATALOG, root, &model.path, storage, progress)
                .map(AcquiredModel::Speaker)
        }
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
        Storage::Copy => {
            install_artifact(root, entry, Some(source), progress, download_placeholder)
        }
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
        options.share_mode(1);
    }
    let file = options.open(&source)?;
    let metadata = file.metadata()?;
    let total = metadata.len();
    let mut staged = Builder::new()
        .prefix(".custom-")
        .suffix(".gguf")
        .tempfile_in(&dir)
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
    let name = staged
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix('.'))
        .expect("generated model filename");
    let destination = dir.join(name);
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
    let staged = staged.into_temp_path();
    progress(Progress::Verifying);
    verify(entry, &staged)?;
    staged.persist(&destination).map_err(|e| e.error)?;
    #[cfg(unix)]
    File::open(&dir)?.sync_all()?;
    destination.canonicalize()
}

fn download_placeholder(
    _: &ModelArtifact,
    _: &mut File,
    _: &mut dyn FnMut(Progress),
) -> io::Result<()> {
    Err(invalid("Catalog downloads use the Hugging Face adapter."))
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
            return true;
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
    let root = std::path::absolute(root)?;
    check_local_path(&root)?;
    let root = root.canonicalize()?;
    check_local_path(&root)?;
    Ok(root.join("models"))
}

fn ensure_model_dir(root: &Path) -> io::Result<PathBuf> {
    let dir = models_directory(root)?;
    ensure_directory(&dir)?;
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
    save_native_speaker_selection(root, entry.id, &selected, storage)?;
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
    entry: &CatalogEntry,
    path: &Path,
    storage: Storage,
) -> io::Result<()> {
    save_native_speaker_selection(root, &entry.id, path, storage)
}

fn save_native_speaker_selection(
    root: &Path,
    id: &str,
    path: &Path,
    storage: Storage,
) -> io::Result<()> {
    let dir = ensure_model_dir(root)?;
    let mut reference = temporary_file(&dir)?;
    match storage {
        Storage::Copy => reference.as_file_mut().write_all(id.as_bytes())?,
        Storage::Reference => serde_json::to_writer(
            reference.as_file_mut(),
            &SpeakerReference {
                id: id.into(),
                path: path.to_owned(),
            },
        )?,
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
    File::open(marker)?
        .take(MAX_SELECTION_BYTES + 1)
        .read_to_string(&mut record)?;
    if record.len() as u64 > MAX_SELECTION_BYTES {
        return Err(invalid("The saved speaker selection is too large."));
    }
    let reference = if record.starts_with('{') {
        Some(serde_json::from_str::<SpeakerReference>(&record)?)
    } else {
        None
    };
    let id = reference
        .as_ref()
        .map_or(record.as_str(), |value| value.id.as_str());
    if let Some(entry) = MODEL_CATALOG
        .iter()
        .find(|entry| entry.kind == ModelKind::Speaker && entry.id == id)
    {
        let path = reference
            .as_ref()
            .map_or_else(|| dir.join(entry.filename), |value| value.path.clone());
        return verify(entry, &path).map(Some);
    }
    for catalog in custom::load_all(root)? {
        for variant in &catalog.variants {
            if custom_variant_id(&catalog.repo_id, &variant.quant) != id {
                continue;
            }
            if let Some(saved) = reference.as_ref().filter(|value| value.id == id) {
                if verify_custom_variant(root, &catalog, variant, &saved.path).is_ok() {
                    return Ok(Some(saved.path.clone()));
                }
            }
            let path = custom::variant_path(root, &catalog, variant).map_err(io::Error::other)?;
            verify_custom_variant(root, &catalog, variant, &path)?;
            return Ok(Some(path));
        }
    }
    Err(invalid(
        "Saved speaker selection is not in the pinned or added-model catalog.",
    ))
}

fn verify_custom_variant(
    root: &Path,
    catalog: &custom::CustomCatalog,
    variant: &custom::CustomVariant,
    path: &Path,
) -> io::Result<()> {
    let expected = custom::variant_path(root, catalog, variant).map_err(io::Error::other)?;
    if path != expected && path.canonicalize()? != expected.canonicalize()? {
        return Err(invalid(
            "The saved speaker model does not belong to its added-model catalog.",
        ));
    }
    let entry = CatalogEntry {
        id: custom_variant_id(&catalog.repo_id, &variant.quant),
        label: catalog.name.clone(),
        family: custom_family_id(&catalog.repo_id),
        family_name: catalog.name.clone(),
        quant: variant.quant.clone(),
        remote_name: variant.remote_name.clone(),
        bytes: variant.bytes,
        sha256: variant.sha256.clone(),
        source: variant.url.clone(),
        license: catalog.license.clone(),
        ram_mib: None,
        ram_measured: false,
        guidance: None,
        kind: catalog.kind,
        user_added: true,
        repo_id: Some(catalog.repo_id.clone()),
        revision: Some(catalog.revision.clone()),
        expected_path: expected,
        architecture: catalog.architecture.clone(),
        preferred: false,
    };
    verify_entry_file(&entry, path)?;
    if let Some(kind) = catalog.kind {
        let architecture = local_asr::gguf_architecture(path).map_err(io::Error::other)?;
        if !supported_architecture(kind, &architecture) {
            return Err(invalid(
                "The saved speaker model has an unsupported architecture.",
            ));
        }
    }
    Ok(())
}

/// Parse only a public model repository URL on the official endpoint.
pub(crate) fn parse_hf_repo_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    let path = value
        .strip_prefix("https://huggingface.co/")
        .ok_or_else(|| "Enter an https://huggingface.co repository URL.".to_owned())?;
    if path.contains('?')
        || path.contains('#')
        || path.contains('@')
        || path.contains(':')
        || path.contains('%')
    {
        return Err(
            "Enter a plain Hugging Face repository URL, without a query, port or credentials."
                .into(),
        );
    }
    let path = path.trim_end_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() != 2 || parts.iter().any(|part| part.is_empty()) {
        return Err("Enter a repository URL in the form https://huggingface.co/owner/repo.".into());
    }
    let repo_id = parts.join("/");
    custom::split_repo_id(&repo_id)
        .map_err(|_| "Enter a valid Hugging Face repository as owner/repo.".to_owned())?;
    Ok(repo_id)
}

/// Resolve a repository through the Hub adapter and build one card grouping every .gguf sibling.
pub(crate) fn resolve_hf(url: &str, hub: &dyn Hub) -> Result<HfPreview, String> {
    let repo_id = parse_hf_repo_url(url)?;
    let repo = hub.resolve(&repo_id)?;
    if repo.revision.len() < 7
        || repo.revision.len() > 64
        || !repo.revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("The Hub did not return a pinned repository revision.".into());
    }
    let ggufs: Vec<&HubFile> = repo
        .files
        .iter()
        .filter(|file| file.path.to_ascii_lowercase().ends_with(".gguf"))
        .collect();
    if ggufs.is_empty() {
        return Err("This repository contains no .gguf files.".into());
    }
    if ggufs.len() > MAX_CUSTOM_FILES {
        return Err(format!(
            "This repository contains {} .gguf files; the limit is {MAX_CUSTOM_FILES} per repository.",
            ggufs.len()
        ));
    }
    let mut warnings = Vec::new();
    let mut total = 0u64;
    let mut variants: Vec<HfPreviewVariant> = Vec::new();
    for file in ggufs {
        let remote_name = file.path.clone();
        let filename =
            custom::flatten_remote_name(&remote_name).map_err(|error| error.to_string())?;
        let mut quant = custom::quant_from_filename(&remote_name);
        let base = quant.clone();
        let mut suffix = 2;
        while variants
            .iter()
            .any(|variant| variant.quant.eq_ignore_ascii_case(&quant))
        {
            quant = format!("{base}-{suffix}");
            suffix += 1;
        }
        let mut filename = filename;
        let base_name = filename.clone();
        let mut suffix = 2;
        while variants
            .iter()
            .any(|variant| variant.filename.eq_ignore_ascii_case(&filename))
        {
            let path = Path::new(&base_name);
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("model");
            filename = format!("{stem}-{suffix}.gguf");
            suffix += 1;
        }
        if let Some(bytes) = file.bytes {
            total = total.saturating_add(bytes);
        } else {
            warnings.push(format!("{remote_name}: the Hub did not declare a size."));
        }
        if file.sha256.is_none() {
            warnings.push(format!("{remote_name}: the Hub did not declare an LFS SHA-256; this file cannot be installed."));
        }
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            repo.id, repo.revision, remote_name
        );
        variants.push(HfPreviewVariant {
            quant,
            remote_name,
            filename,
            url,
            bytes: file.bytes,
            sha256: file.sha256.clone(),
        });
    }
    if total > MAX_CUSTOM_BYTES {
        return Err(format!(
            "This repository totals {}; the limit is {} per repository.",
            display_size(total),
            display_size(MAX_CUSTOM_BYTES)
        ));
    }
    let selected = variants
        .iter()
        .find(|variant| variant.bytes.is_some() && variant.sha256.is_some())
        .or_else(|| variants.first())
        .map(|variant| variant.quant.clone())
        .ok_or_else(|| "This repository contains no usable .gguf file.".to_owned())?;
    Ok(HfPreview {
        repo_id: repo.id,
        name: repo.name,
        license: repo.license,
        revision: repo.revision,
        selected,
        variants,
        warnings,
    })
}

/// Persist the confirmed preview without downloading any weights. The selected quant is stored for the next launch.
pub(crate) fn add_custom(root: &Path, preview: &HfPreview) -> io::Result<()> {
    match custom::load(root, &preview.repo_id) {
        Ok(_) => return Err(invalid("This repository is already in your added models.")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let catalog = custom::CustomCatalog {
        version: custom::VERSION,
        repo_id: preview.repo_id.clone(),
        name: preview.name.clone(),
        license: preview.license.clone(),
        revision: preview.revision.clone(),
        kind: None,
        architecture: None,
        selected: Some(preview.selected.clone()),
        variants: preview
            .variants
            .iter()
            .map(|variant| custom::CustomVariant {
                quant: variant.quant.clone(),
                remote_name: variant.remote_name.clone(),
                filename: variant.filename.clone(),
                url: variant.url.clone(),
                bytes: variant.bytes,
                sha256: variant.sha256.clone(),
            })
            .collect(),
    };
    custom::save(root, &catalog)
}

/// Remove one added repository and, when it owned the saved speaker selection, clear that marker. Native catalog files are never touched.
pub(crate) fn remove_custom(root: &Path, repo_id: &str) -> io::Result<()> {
    custom::remove(root, repo_id)?;
    let marker = models_directory(root)?.join(SPEAKER_SELECTION);
    if regular_file_exists(&marker)? {
        let mut record = String::new();
        File::open(&marker)?.take(512).read_to_string(&mut record)?;
        let marker_repo = format!("custom:{repo_id}:");
        if record.starts_with(&marker_repo) {
            fs::remove_file(marker)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::tempdir;

    const PAD: usize = 130_004;

    fn fixture(architecture: &str) -> Vec<u8> {
        let value = architecture.as_bytes();
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&1u64.to_le_bytes());
        let key = b"general.architecture";
        bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
        bytes.extend_from_slice(key);
        bytes.extend_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value);
        bytes.resize(PAD, b'a');
        bytes
    }

    fn sha(bytes: &[u8]) -> String {
        use sha2::Digest;
        format!("{:x}", sha2::Sha256::digest(bytes))
    }

    fn preview(bytes: &[u8]) -> HfPreview {
        HfPreview {
            repo_id: "owner/repo".into(),
            name: "owner/repo".into(),
            license: Some("apache-2.0".into()),
            revision: "0123456789abcdef0123456789abcdef01234567".into(),
            selected: "q4_k".into(),
            variants: vec![HfPreviewVariant {
                quant: "q4_k".into(),
                remote_name: "model-q4_k.gguf".into(),
                filename: "model-q4_k.gguf".into(),
                url: "https://huggingface.co/owner/repo/resolve/0123456/model-q4_k.gguf".into(),
                bytes: Some(bytes.len() as u64),
                sha256: Some(sha(bytes)),
            }],
            warnings: vec![],
        }
    }

    struct FakeHub {
        bytes: Vec<u8>,
        downloads: Mutex<Vec<HubDownload>>,
    }

    impl FakeHub {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                bytes,
                downloads: Mutex::new(Vec::new()),
            }
        }
    }

    impl Hub for FakeHub {
        fn resolve(&self, _: &str) -> Result<HubRepo, String> {
            Err("not used".into())
        }

        fn download(
            &self,
            request: &HubDownload,
            staging: &Path,
            _: ProgressSink,
        ) -> Result<PathBuf, String> {
            self.downloads.lock().unwrap().push(request.clone());
            let path = staging.join(&request.remote_name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            std::fs::write(&path, &self.bytes).map_err(|error| error.to_string())?;
            Ok(path)
        }
    }

    fn sink() -> ProgressSink {
        Arc::new(|_| {})
    }

    fn added_entry(root: &Path) -> CatalogEntry {
        catalog(root)
            .unwrap()
            .into_iter()
            .find(|entry| entry.user_added && entry.quant == "q4_k")
            .expect("added q4_k entry")
    }

    #[test]
    fn downloaded_added_speaker_is_enabled_and_restored_offline() {
        let root = tempdir().unwrap();
        let bytes = fixture("sortformer");
        add_custom(root.path(), &preview(&bytes)).unwrap();
        let entry = added_entry(root.path());
        let hub = FakeHub::new(bytes.clone());
        let downloaded = download_model(root.path(), &entry, &hub, sink()).unwrap();
        let installed = entry.expected_path.canonicalize().unwrap();
        assert!(
            matches!(downloaded, AcquiredModel::Speaker(path) if path.canonicalize().unwrap() == installed)
        );
        assert_eq!(
            selected_speaker(root.path())
                .unwrap()
                .map(|path| path.canonicalize().unwrap()),
            Some(installed)
        );
        assert_eq!(ready_ids(root.path()).unwrap(), vec![entry.id.clone()]);
        assert_eq!(
            catalog(root.path())
                .unwrap()
                .iter()
                .find(|row| row.id == entry.id)
                .unwrap()
                .architecture
                .as_deref(),
            Some("sortformer")
        );
    }

    #[test]
    fn corrupt_or_wrong_sha_download_never_enables_or_replaces_selection() {
        let root = tempdir().unwrap();
        let bytes = fixture("sortformer");
        add_custom(root.path(), &preview(&bytes)).unwrap();
        let entry = added_entry(root.path());
        let hub = FakeHub::new(bytes.clone());
        download_model(root.path(), &entry, &hub, sink()).unwrap();
        let marker = root.path().join("models/selected-speaker");
        let saved = fs::read_to_string(&marker).unwrap();

        let mut corrupt = bytes.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        let corrupt_hub = FakeHub::new(corrupt);
        fs::write(&entry.expected_path, b"damaged").unwrap();
        assert!(download_model(root.path(), &entry, &corrupt_hub, sink()).is_err());
        assert_eq!(fs::read_to_string(&marker).unwrap(), saved);
        assert_eq!(fs::read(entry.expected_path).unwrap(), b"damaged");
        assert!(ready_ids(root.path()).unwrap().is_empty());
    }

    #[test]
    fn unsupported_architecture_is_persisted_and_not_enabled() {
        let root = tempdir().unwrap();
        let bytes = fixture("llama");
        add_custom(root.path(), &preview(&bytes)).unwrap();
        let entry = added_entry(root.path());
        let hub = FakeHub::new(bytes);
        let error = download_model(root.path(), &entry, &hub, sink()).unwrap_err();
        assert!(error.to_string().contains("architecture"), "{error}");
        assert!(!entry.expected_path.exists());
        let row = added_entry_after_failure(root.path());
        assert_eq!(row.architecture.as_deref(), Some("llama"));
        assert!(!row.installable());
        assert!(selected_speaker(root.path()).unwrap().is_none());
    }

    fn added_entry_after_failure(root: &Path) -> CatalogEntry {
        catalog(root)
            .unwrap()
            .into_iter()
            .find(|entry| entry.user_added && entry.quant == "q4_k")
            .expect("added q4_k entry")
    }

    #[test]
    fn ready_state_is_offline_from_the_persisted_catalog() {
        let root = tempdir().unwrap();
        let bytes = fixture("parakeet");
        add_custom(root.path(), &preview(&bytes)).unwrap();
        let entry = added_entry(root.path());
        fs::create_dir_all(entry.expected_path.parent().unwrap()).unwrap();
        fs::write(&entry.expected_path, &bytes).unwrap();
        // No Hub is constructed or called here.
        assert_eq!(ready_ids(root.path()).unwrap(), vec![entry.id.clone()]);
        let mut changed = bytes;
        *changed.last_mut().unwrap() ^= 1;
        fs::write(&entry.expected_path, changed).unwrap();
        assert!(ready_ids(root.path()).unwrap().is_empty());
    }

    #[test]
    fn native_catalog_is_complete_and_offline() {
        let root = tempdir().unwrap();
        let rows = catalog(root.path()).unwrap();
        let speaker: Vec<_> = rows.iter().filter(|row| row.speaker()).collect();
        for quant in [
            "q3_k", "iq4_xs", "iq4_nl", "q4_0", "q4_k", "q4_1", "q5_0", "q5_1", "q5_k", "q6_k",
            "q8_0",
        ] {
            assert!(
                speaker.iter().any(|row| row.quant == quant),
                "missing {quant}"
            );
        }
        assert!(!speaker.iter().any(|row| row.quant == "q2_k"));
        let q8 = speaker.iter().find(|row| row.quant == "q8_0").unwrap();
        assert_eq!(
            q8.source,
            "https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf"
        );
        assert_eq!(q8.bytes, Some(107_012_128));
        for row in &speaker {
            assert!(
                row.bytes.is_some()
                    && row.sha256.is_some()
                    && row.repo_id.is_some()
                    && row.revision.is_some()
            );
            assert!(row.license.is_some() && row.ram_mib.is_some());
        }
        for (family, quants) in [
            ("parakeet-ultra", vec!["f16", "q4_k", "q8_0"]),
            ("parakeet-redux", vec!["f16", "q2_0", "q4_k", "q8_0"]),
        ] {
            let offered: Vec<_> = rows
                .iter()
                .filter(|row| row.family == family)
                .map(|row| row.quant.as_str())
                .collect();
            for quant in quants {
                assert!(offered.contains(&quant), "{family} missing {quant}");
            }
        }
        assert!(rows.iter().all(|row| !row.user_added));
        assert!(rows.iter().all(|row| row.installable()));
    }

    #[test]
    fn native_cohere_entries_are_pinned_offline_and_never_preferred_by_default() {
        let root = tempdir().unwrap();
        let rows = catalog(root.path()).unwrap();
        let cohere: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.family == "cohere-transcribe-2" || row.family == "cohere-transcribe-2-nano"
            })
            .collect();
        assert_eq!(cohere.len(), 8);
        let expected = [
            (
                "cohere-transcribe-2-q4_k",
                "cohere-transcribe-2",
                "Cohere Transcribe 2",
                "q4_k",
                "cohere-transcribe-2-q4_k.gguf",
                "cstr/cohere-transcribe-2.0-GGUF",
                "22225efed010d41d55c7b6e188111088fab07be4",
                1_251_917_792_u64,
                "1d20179c4e6a1025b88be8b688e0fd3889064d81e78ba035c5dc9d1e1a722960",
            ),
            (
                "cohere-transcribe-2-q5_k",
                "cohere-transcribe-2",
                "Cohere Transcribe 2",
                "q5_k",
                "cohere-transcribe-2-q5_k.gguf",
                "cstr/cohere-transcribe-2.0-GGUF",
                "22225efed010d41d55c7b6e188111088fab07be4",
                1_517_371_360,
                "f13ebce25f139a2cff7055b185a54238bc63f47f849ca41cedc5592a9761bb41",
            ),
            (
                "cohere-transcribe-2-q6_k",
                "cohere-transcribe-2",
                "Cohere Transcribe 2",
                "q6_k",
                "cohere-transcribe-2-q6_k.gguf",
                "cstr/cohere-transcribe-2.0-GGUF",
                "22225efed010d41d55c7b6e188111088fab07be4",
                1_799_415_776,
                "ec82474c15aaa0b071b58fdb94fb989224fd4d44b1916dbcd0038b8d11a35fc9",
            ),
            (
                "cohere-transcribe-2-q8_0",
                "cohere-transcribe-2",
                "Cohere Transcribe 2",
                "q8_0",
                "cohere-transcribe-2-q8_0.gguf",
                "cstr/cohere-transcribe-2.0-GGUF",
                "22225efed010d41d55c7b6e188111088fab07be4",
                2_313_732_064,
                "4f9e7fa9b5af1f4f993d6984f2218ffa38502a8578dc821f99aecefbea561820",
            ),
            (
                "cohere-transcribe-2-nano-q4_k",
                "cohere-transcribe-2-nano",
                "Cohere Transcribe 2 Nano",
                "q4_k",
                "cohere-transcribe-2-nano-q4_k.gguf",
                "cstr/cohere-transcribe-2.0-nano-GGUF",
                "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
                283_641_920,
                "8371a9b6f043166d2775094de78bf070f949959abb5739be247c5300b8deb3b6",
            ),
            (
                "cohere-transcribe-2-nano-q5_k",
                "cohere-transcribe-2-nano",
                "Cohere Transcribe 2 Nano",
                "q5_k",
                "cohere-transcribe-2-nano-q5_k.gguf",
                "cstr/cohere-transcribe-2.0-nano-GGUF",
                "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
                338_856_000,
                "3382370e11f8bc6bf69e98873af20fc8fdb04f30bdc57521640f740405f5acbe",
            ),
            (
                "cohere-transcribe-2-nano-q6_k",
                "cohere-transcribe-2-nano",
                "Cohere Transcribe 2 Nano",
                "q6_k",
                "cohere-transcribe-2-nano-q6_k.gguf",
                "cstr/cohere-transcribe-2.0-nano-GGUF",
                "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
                397_520_960,
                "77919e89a45e898e34c73c91a2cecf1d7376ff7aed42422776596a3b3753a968",
            ),
            (
                "cohere-transcribe-2-nano-q8_0",
                "cohere-transcribe-2-nano",
                "Cohere Transcribe 2 Nano",
                "q8_0",
                "cohere-transcribe-2-nano-q8_0.gguf",
                "cstr/cohere-transcribe-2.0-nano-GGUF",
                "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
                504_498_240,
                "190d17c4cc5eb57cea55d4b8dae41ec1c033c6f7e8a7bd1efcd526d0cc4e9037",
            ),
        ];
        assert_eq!(
            cohere.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            expected.iter().map(|row| row.0).collect::<Vec<_>>()
        );
        for (id, family, family_name, quant, filename, repo, revision, bytes, sha) in expected {
            let row = cohere.iter().find(|row| row.id == id).unwrap();
            assert_eq!(
                row.label,
                format!("{family_name} {}", quant.to_ascii_uppercase())
            );
            assert_eq!(row.family, family);
            assert_eq!(row.family_name, family_name);
            assert_eq!(row.quant, quant);
            assert_eq!(row.remote_name, filename);
            assert_eq!(row.kind, Some(ModelKind::Speech));
            assert!(!row.user_added);
            assert_eq!(row.license.as_deref(), Some("Apache-2.0"));
            assert_eq!(row.bytes, Some(bytes));
            assert_eq!(row.sha256.as_deref(), Some(sha));
            assert_eq!(row.repo_id.as_deref(), Some(repo));
            assert_eq!(row.revision.as_deref(), Some(revision));
            assert_eq!(
                row.source,
                format!("https://huggingface.co/{repo}/resolve/{revision}/{filename}")
            );
            assert_eq!(row.ram_mib, None);
            assert!(!row.ram_measured);
            assert!(!row.preferred);
            assert!(row.installable());
            assert!(row.guidance.is_some());
        }
        let first = rows
            .iter()
            .find(|row| row.kind == Some(ModelKind::Speech) && !row.user_added)
            .unwrap();
        assert_eq!(first.id, "parakeet-ultra-q8_0");
        assert!(!first.preferred);
        assert!(rows.iter().all(|row| !row.preferred));
        assert!(ready_ids(root.path()).unwrap().is_empty());
    }

    #[test]
    fn custom_cohere_architecture_is_accepted_as_speech_and_legacy_names_rejected() {
        let root = tempdir().unwrap();
        let accepted = fixture("cohere-transcribe-v2");
        add_custom(root.path(), &preview(&accepted)).unwrap();
        let entry = added_entry(root.path());
        let downloaded =
            download_model(root.path(), &entry, &FakeHub::new(accepted), sink()).unwrap();
        assert!(matches!(downloaded, AcquiredModel::Speech(_)));
        let rows = catalog(root.path()).unwrap();
        let row = rows.iter().find(|row| row.id == entry.id).unwrap();
        assert_eq!(row.kind, Some(ModelKind::Speech));
        assert_eq!(row.architecture.as_deref(), Some("cohere-transcribe-v2"));
        assert!(row.installable());
        assert!(row.guidance.is_none());
        for legacy in ["cohere", "cohere-transcribe"] {
            let root = tempdir().unwrap();
            let bytes = fixture(legacy);
            add_custom(root.path(), &preview(&bytes)).unwrap();
            let entry = added_entry(root.path());
            let error =
                download_model(root.path(), &entry, &FakeHub::new(bytes), sink()).unwrap_err();
            assert!(
                error.to_string().contains("architecture"),
                "{legacy}: {error}"
            );
            let rows = catalog(root.path()).unwrap();
            let row = rows.iter().find(|row| row.id == entry.id).unwrap();
            assert_eq!(row.architecture.as_deref(), Some(legacy));
            assert!(!row.installable(), "{legacy} must stay unavailable");
            assert!(row.guidance.is_none());
        }
    }

    #[test]
    fn hf_url_parsing_is_strict() {
        assert_eq!(
            parse_hf_repo_url("https://huggingface.co/owner/repo").unwrap(),
            "owner/repo"
        );
        assert_eq!(
            parse_hf_repo_url(" https://huggingface.co/owner/repo/ ").unwrap(),
            "owner/repo"
        );
        for value in [
            "http://huggingface.co/owner/repo",
            "https://example.com/owner/repo",
            "https://huggingface.co/owner",
            "https://huggingface.co/owner/repo/tree/main",
            "https://huggingface.co/owner/repo?x=1",
            "https://huggingface.co/../repo",
            "https://user@huggingface.co/owner/repo",
            "https://huggingface.co:443/owner/repo",
        ] {
            assert!(parse_hf_repo_url(value).is_err(), "{value}");
        }
    }

    #[test]
    fn resolved_repository_groups_files_and_warns_about_missing_hashes() {
        struct ResolveHub;
        impl Hub for ResolveHub {
            fn resolve(&self, _: &str) -> Result<HubRepo, String> {
                Ok(HubRepo {
                    id: "owner/repo".into(),
                    name: "owner/repo".into(),
                    license: Some("apache-2.0".into()),
                    revision: "0123456789abcdef0123456789abcdef01234567".into(),
                    files: vec![
                        HubFile {
                            path: "model-q4_k.gguf".into(),
                            bytes: Some(10),
                            sha256: Some("a".repeat(64)),
                        },
                        HubFile {
                            path: "model-q6_k.gguf".into(),
                            bytes: Some(20),
                            sha256: None,
                        },
                        HubFile {
                            path: "README.md".into(),
                            bytes: Some(1),
                            sha256: None,
                        },
                    ],
                })
            }
            fn download(
                &self,
                _: &HubDownload,
                _: &Path,
                _: ProgressSink,
            ) -> Result<PathBuf, String> {
                Err("not used".into())
            }
        }
        let preview = resolve_hf("https://huggingface.co/owner/repo", &ResolveHub).unwrap();
        assert_eq!(preview.variants.len(), 2);
        assert_eq!(preview.selected, "q4_k");
        assert!(
            preview
                .warnings
                .iter()
                .any(|warning| warning.contains("SHA-256"))
        );
        assert_eq!(preview.license.as_deref(), Some("apache-2.0"));
        let root = tempdir().unwrap();
        add_custom(root.path(), &preview).unwrap();
        let rows = catalog(root.path()).unwrap();
        let added: Vec<_> = rows.iter().filter(|row| row.user_added).collect();
        assert_eq!(added.len(), 2);
        assert!(
            added
                .iter()
                .all(|row| row.kind.is_none() && row.ram_mib.is_none() && row.guidance.is_none())
        );
        let q6 = added.iter().find(|row| row.quant == "q6_k").unwrap();
        assert!(q6.bytes.is_some() && q6.sha256.is_none() && !q6.installable());
        assert!(
            custom::load_all(root.path())
                .unwrap()
                .iter()
                .all(|catalog| catalog.kind.is_none())
        );
    }

    #[test]
    fn added_repository_can_be_removed_without_touching_native_entries() {
        let root = tempdir().unwrap();
        let native = root.path().join("models/native.gguf");
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(&native, b"native").unwrap();
        let bytes = fixture("parakeet");
        add_custom(root.path(), &preview(&bytes)).unwrap();
        let entry = added_entry(root.path());
        fs::write(&entry.expected_path, &bytes).unwrap();
        remove_custom(root.path(), "owner/repo").unwrap();
        assert!(!entry.expected_path.exists());
        assert_eq!(fs::read(native).unwrap(), b"native");
        assert!(
            catalog(root.path())
                .unwrap()
                .iter()
                .all(|row| !row.user_added)
        );
    }

    #[test]
    fn same_size_speaker_quants_are_resolved_by_sha256() {
        let root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        let bytes = fixture("sortformer");
        let source = outside.path().join("speaker.gguf");
        fs::write(&source, &bytes).unwrap();
        let wrong = ModelArtifact {
            id: "wrong",
            name: "Wrong",
            family: "fixture",
            family_name: "Fixture",
            quant: "q4_0",
            kind: ModelKind::Speaker,
            filename: "wrong.gguf",
            url: "https://huggingface.co/fixture/repo/resolve/0123456/wrong.gguf",
            repo_id: "fixture/repo",
            revision: "0123456789abcdef0123456789abcdef01234567",
            bytes: bytes.len() as u64,
            sha256: "0000000000000000000000000000000000000000000000000000000000000000",
            license: "test",
            ram_mib: Some(1),
            ram_measured: false,
            guidance: None,
        };
        let correct = ModelArtifact {
            id: "correct",
            filename: "correct.gguf",
            quant: "q4_k",
            sha256: Box::leak(sha(&bytes).into_boxed_str()),
            ..wrong
        };
        let selected = select_speaker_with_storage(
            &[wrong, correct],
            root.path(),
            &source,
            Storage::Reference,
            |_| {},
        )
        .unwrap();
        assert_eq!(selected, source.canonicalize().unwrap());
        let marker = fs::read_to_string(root.path().join("models/selected-speaker")).unwrap();
        assert!(marker.contains("\"id\":\"correct\""), "{marker}");
    }

    #[test]
    fn verified_import_publishes_under_the_catalog_filename() {
        let root = tempdir().unwrap();
        let source = root.path().join("renamed file.gguf");
        let bytes = fixture("parakeet");
        fs::write(&source, &bytes).unwrap();
        let entry = ModelArtifact {
            id: "fixture",
            name: "Fixture",
            family: "fixture",
            family_name: "Fixture",
            quant: "q4_k",
            kind: ModelKind::Speech,
            filename: "catalog.gguf",
            url: "https://huggingface.co/fixture/repo/resolve/0123456/catalog.gguf",
            repo_id: "fixture/repo",
            revision: "0123456789abcdef0123456789abcdef01234567",
            bytes: bytes.len() as u64,
            sha256: Box::leak(sha(&bytes).into_boxed_str()),
            license: "test",
            ram_mib: Some(1),
            ram_measured: false,
            guidance: None,
        };
        let installed = install_artifact(
            root.path(),
            &entry,
            Some(&source),
            |_| {},
            download_placeholder,
        )
        .unwrap();
        assert_eq!(
            installed,
            root.path()
                .join("models/catalog.gguf")
                .canonicalize()
                .unwrap()
        );
        assert_eq!(fs::read(installed).unwrap(), bytes);
    }
}
