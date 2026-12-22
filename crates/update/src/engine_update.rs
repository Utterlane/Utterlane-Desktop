use crate::{
    BackendFallback, CancelToken, EngineIdentity, EngineRelease, Extractor, ReleaseClient,
    ReleaseDownload, UpdateError, UpdateManifest, validate_data_migrations, verify_engine_payload,
};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateProgress {
    Downloading { bytes: u64, total: u64 },
    Verifying,
    Extracting,
    VerifyingPayload,
    Probing,
    Ready,
}

#[derive(Clone, Debug)]
pub struct EngineUpdateContext {
    pub app_data: PathBuf,
    pub installed_app_version: semver::Version,
    pub platform: String,
    pub manifest: UpdateManifest,
    pub model: Option<PathBuf>,
}

pub trait EngineProber: Send + Sync {
    fn probe(&self, executable: &Path, model: Option<&Path>) -> Result<String, UpdateError>;
}

pub struct LocalEngineProber;

impl EngineProber for LocalEngineProber {
    fn probe(&self, executable: &Path, model: Option<&Path>) -> Result<String, UpdateError> {
        let cancellation = local_asr::Cancellation::default();
        local_asr::probe_engine_executable(executable, model, &cancellation).map_err(|error| {
            UpdateError::Verification(match error {
                local_asr::AsrError::Busy(_) => "The staged engine is busy with another update.".into(),
                local_asr::AsrError::Engine { .. } => {
                    "The staged engine failed its version check.".into()
                }
                local_asr::AsrError::InvalidOutput(_) => {
                    "The staged engine reported an invalid version.".into()
                }
                _ => "The staged engine could not be executed for its compatibility check.".into(),
            })
        })
    }
}

#[derive(Clone, Debug)]
pub struct StagedEngine {
    pub identity: EngineIdentity,
    pub root: PathBuf,
    _staging: std::sync::Arc<tempfile::TempDir>,
}

impl StagedEngine {
    /// Test-only constructor for state-machine fixtures. Real callers obtain this from staging.
    #[doc(hidden)]
    pub fn fixture(identity: EngineIdentity, root: PathBuf, staging: tempfile::TempDir) -> Self {
        Self {
            identity,
            root,
            _staging: std::sync::Arc::new(staging),
        }
    }
}

fn is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

fn ensure_directory(path: &Path) -> Result<bool, UpdateError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(UpdateError::Invalid(
                    "Update storage path must be a regular directory.".into(),
                ));
            }
            Ok(false)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(path)?;
            Ok(true)
        }
        Err(error) => Err(UpdateError::Io(error)),
    }
}

fn validate_updates_root(path: &Path) -> Result<(), UpdateError> {
    if path.as_os_str().is_empty() || path.parent().is_none() {
        return Err(UpdateError::Invalid(
            "Refusing to stage updates under a filesystem root.".into(),
        ));
    }
    let metadata = std::fs::symlink_metadata(path)?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(UpdateError::Invalid(
            "Application data must be a regular directory.".into(),
        ));
    }
    Ok(())
}

fn validate_entry(
    context: &EngineUpdateContext,
) -> Result<(EngineRelease, ReleaseDownload, crate::ArchiveFormat), UpdateError> {
    if context.platform != local_asr::engine::current_platform() {
        return Err(UpdateError::Invalid(
            "This update package is for a different platform.".into(),
        ));
    }
    let entry = context
        .manifest
        .engines
        .get(&context.platform)
        .ok_or_else(|| UpdateError::Verification("The update manifest has no engine entry for this platform.".into()))?;
    let expected_engine_id =
        local_asr::engine::derive_engine_id(&entry.crispasr_revision, &entry.ggml_revision)
            .map_err(|_| UpdateError::Verification("Invalid engine revision in update manifest.".into()))?;
    if entry.engine_id != expected_engine_id {
        return Err(UpdateError::Verification(
            "Engine identity does not match its pinned revisions.".into(),
        ));
    }
    let normalized = local_asr::engine::normalize_version(&entry.version)
        .map_err(|_| UpdateError::Verification("Invalid engine version in update manifest.".into()))?;
    if normalized != entry.version {
        return Err(UpdateError::Verification(
            "Engine version is not normalized.".into(),
        ));
    }
    validate_data_migrations(&entry.data_migrations)?;
    let minimum = semver::Version::parse(&entry.min_app_version)
        .map_err(|_| UpdateError::Verification("Invalid minimum application version.".into()))?;
    if context.installed_app_version < minimum {
        return Err(UpdateError::Ineligible(BackendFallback::Unavailable(
            "This engine update requires a newer application version.".into(),
        )));
    }
    let expected_format = expected_format(&context.platform);
    if entry.format != expected_format {
        return Err(UpdateError::Verification(
            "Engine archive format does not match the platform.".into(),
        ));
    }
    if entry.asset
        != crate::engine_asset_name(&entry.engine_id, &context.platform, entry.format)
    {
        return Err(UpdateError::Verification(
            "Engine archive name does not match the platform and identity.".into(),
        ));
    }
    let download_url = crate::release_download_url(&context.manifest.version, &entry.asset);
    let download = ReleaseDownload {
        asset_name: entry.asset.clone(),
        bytes: entry.bytes,
        sha256: entry.sha256.clone(),
        download_url,
    };
    Ok((entry.clone(), download, entry.format))
}

fn expected_format(platform: &str) -> crate::ArchiveFormat {
    if platform == "windows-x64" {
        crate::ArchiveFormat::Zip
    } else {
        crate::ArchiveFormat::TarGz
    }
}

pub(crate) fn stage_engine_update_with(
    client: &ReleaseClient,
    context: &EngineUpdateContext,
    prober: &dyn EngineProber,
    progress: &mut dyn FnMut(UpdateProgress),
    cancel: &CancelToken,
) -> Result<StagedEngine, UpdateError> {
    cancel.check()?;
    validate_updates_root(&context.app_data)?;
    let (entry, download, format) = validate_entry(context)?;

    let updates = context.app_data.join("updates");
    let created_updates = ensure_directory(&updates)?;
    let engine_base = updates.join(format!("engine-{}", entry.engine_id));
    let created_base = ensure_directory(&engine_base)?;
    let download_dir = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(&engine_base)?;
    let cleanup_download = |download_dir: tempfile::TempDir| {
        drop(download_dir);
        if created_base {
            let _ = std::fs::remove_dir(&engine_base);
        }
        if created_updates {
            let _ = std::fs::remove_dir(&updates);
        }
    };

    progress(UpdateProgress::Downloading {
        bytes: 0,
        total: entry.bytes,
    });
    let destination = download_dir.path().join(match format {
        crate::ArchiveFormat::Zip => "archive.zip",
        crate::ArchiveFormat::TarGz => "archive.tar.gz",
    });
    if let Err(error) = client.download_verified(
        &download,
        &destination,
        &mut |bytes, total| {
            progress(UpdateProgress::Downloading { bytes, total });
        },
        cancel,
    ) {
        cleanup_download(download_dir);
        return Err(error);
    }
    cancel.check()?;
    progress(UpdateProgress::Verifying);

    let engines = context.app_data.join("engines");
    let created_engines = ensure_directory(&engines)?;
    progress(UpdateProgress::Extracting);
    let staging = match tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&engines)
    {
        Ok(staging) => staging,
        Err(error) => {
            cleanup_download(download_dir);
            if created_engines {
                let _ = std::fs::remove_dir(&engines);
            }
            return Err(UpdateError::Io(error));
        }
    };
    let extracted = match Extractor::new().extract_engine(
        &destination,
        format,
        &context.platform,
        staging.path(),
        &mut |_, _| {},
        cancel,
    ) {
        Ok(extracted) => extracted,
        Err(error) => {
            drop(staging);
            cleanup_download(download_dir);
            if created_engines {
                let _ = std::fs::remove_dir(&engines);
            }
            return Err(error);
        }
    };
    cleanup_download(download_dir);

    let identity = extracted.identity.clone();
    if identity.engine_id != entry.engine_id
        || identity.version != entry.version
        || identity.crispasr_revision != entry.crispasr_revision
        || identity.ggml_revision != entry.ggml_revision
        || identity.platform != context.platform
        || identity.min_app_version != entry.min_app_version
    {
        return Err(UpdateError::Verification(
            "Extracted engine identity differs from the update manifest.".into(),
        ));
    }
    progress(UpdateProgress::VerifyingPayload);
    verify_engine_payload(&extracted, &entry, &context.platform)?;
    let selected = local_asr::engine_in_root(&extracted.engine_root, local_asr::CpuFeatures::detect())
        .ok_or_else(|| {
            UpdateError::Verification("The staged engine has no executable for this CPU.".into())
        })?;
    progress(UpdateProgress::Probing);
    let model = context.model.as_deref().filter(|model| model.is_file());
    let probed = prober.probe(&selected.executable, model)?;
    let normalized = local_asr::engine::normalize_version(&probed)
        .map_err(|_| UpdateError::Verification("The staged engine reported an invalid version.".into()))?;
    if normalized != identity.version {
        return Err(UpdateError::Verification(
            "The staged engine version differs from the update manifest.".into(),
        ));
    }
    cancel.check()?;
    progress(UpdateProgress::Ready);
    Ok(StagedEngine {
        identity,
        root: extracted.engine_root,
        _staging: std::sync::Arc::new(staging),
    })
}

pub fn stage_engine_update(
    client: &ReleaseClient,
    context: &EngineUpdateContext,
    progress: &mut dyn FnMut(UpdateProgress),
    cancel: &CancelToken,
) -> Result<StagedEngine, UpdateError> {
    stage_engine_update_with(client, context, &LocalEngineProber, progress, cancel)
}
