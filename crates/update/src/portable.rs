use crate::backend::{
    AppUpdateBackend, AppUpdateContext, AppUpdateProgress, BackendEligibility, DetectedInstallation,
    InstallationKind, PreparedAppUpdate,
};
use crate::{
    BackendFallback, CancelToken, DataMigration, Extractor, ReleaseClient, ReleaseDownload,
    UpdateError, validate_data_migrations, verify_app_payload,
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

pub trait StorageProbe: Send + Sync {
    fn writable_dir(&self, dir: &Path) -> bool;
    fn free_bytes(&self, dir: &Path) -> io::Result<u64>;
    fn same_volume(&self, a: &Path, b: &Path) -> bool;
}

pub struct SystemStorageProbe;

impl StorageProbe for SystemStorageProbe {
    fn writable_dir(&self, dir: &Path) -> bool {
        if dir.as_os_str().is_empty() || dir.parent().is_none() {
            return false;
        }
        let Ok(metadata) = fs::symlink_metadata(dir) else {
            return false;
        };
        if is_link_or_reparse(&metadata) || !metadata.is_dir() {
            return false;
        }
        match tempfile::Builder::new()
            .prefix(".ut-write-probe-")
            .tempfile_in(dir)
        {
            Ok(probe) => {
                let _ = probe.close();
                true
            }
            Err(_) => false,
        }
    }

    fn free_bytes(&self, dir: &Path) -> io::Result<u64> {
        crate::ensure_free_space(dir, 0).map_err(|error| match error {
            UpdateError::Io(error) => error,
            other => io::Error::other(other.user_message()),
        })
    }

    fn same_volume(&self, a: &Path, b: &Path) -> bool {
        #[cfg(windows)]
        {
            fn volume(path: &Path) -> Option<String> {
                let canonical = path.canonicalize().ok()?;
                canonical.components().next().and_then(|component| match component {
                    Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().to_ascii_uppercase()),
                    _ => None,
                })
            }
            volume(a).is_some() && volume(a) == volume(b)
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let a = fs::metadata(a).ok().map(|metadata| metadata.dev());
            let b = fs::metadata(b).ok().map(|metadata| metadata.dev());
            a.is_some() && a == b
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (a, b);
            false
        }
    }
}

pub trait ProcessSpawner: Send + Sync {
    fn spawn_detached(
        &self,
        program: &Path,
        args: &[OsString],
        cwd: Option<&Path>,
    ) -> io::Result<()>;
}

pub struct SystemSpawner;

impl ProcessSpawner for SystemSpawner {
    fn spawn_detached(
        &self,
        program: &Path,
        args: &[OsString],
        cwd: Option<&Path>,
    ) -> io::Result<()> {
        let mut command = std::process::Command::new(program);
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000 | 0x00000200);
        }
        let _child = command.spawn()?;
        Ok(())
    }
}

pub struct PortablePrepared {
    _staging: tempfile::TempDir,
    pub(crate) payload_root: PathBuf,
    pub(crate) context: AppUpdateContext,
    pub(crate) installation: DetectedInstallation,
    pub(crate) package: crate::AppRelease,
}

pub struct PortableBackend {
    storage: Arc<dyn StorageProbe>,
    spawner: Arc<dyn ProcessSpawner>,
}

impl PortableBackend {
    pub fn system() -> Self {
        Self {
            storage: Arc::new(SystemStorageProbe),
            spawner: Arc::new(SystemSpawner),
        }
    }

    pub fn with(storage: Arc<dyn StorageProbe>, spawner: Arc<dyn ProcessSpawner>) -> Self {
        Self { storage, spawner }
    }

    pub(crate) fn storage(&self) -> &Arc<dyn StorageProbe> {
        &self.storage
    }

    pub(crate) fn spawner(&self) -> &Arc<dyn ProcessSpawner> {
        &self.spawner
    }
}

fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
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

fn regular_non_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file() && !is_link_or_reparse(&metadata))
}

fn directory_exists(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir() && !is_link_or_reparse(&metadata))
}

fn expected_format(platform: &str) -> Option<crate::ArchiveFormat> {
    match platform {
        "windows-x64" => Some(crate::ArchiveFormat::Zip),
        "linux-x64" | "macos-arm64" | "macos-x64" => Some(crate::ArchiveFormat::TarGz),
        _ => None,
    }
}

fn helper_rel(platform: &str) -> Option<&'static Path> {
    Some(Path::new(match platform {
        "windows-x64" => "utterlane-updater.exe",
        "linux-x64" => "utterlane-updater",
        "macos-arm64" | "macos-x64" => "Utterlane.app/Contents/MacOS/utterlane-updater",
        _ => return None,
    }))
}

fn engine_json_rel(platform: &str) -> Option<&'static Path> {
    Some(Path::new(match platform {
        "windows-x64" | "linux-x64" => "engine.json",
        "macos-arm64" | "macos-x64" => "Utterlane.app/Contents/MacOS/engine.json",
        _ => return None,
    }))
}

fn validate_identity(left: &str, right: &str) -> Result<(), UpdateError> {
    if left.is_empty() || left.len() > 64 || left.chars().any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':')) {
        return Err(UpdateError::Invalid("Invalid migration version.".into()));
    }
    if left != right && (left.is_empty() || right.is_empty()) {
        return Err(UpdateError::Invalid("Invalid migration version.".into()));
    }
    Ok(())
}

impl AppUpdateBackend for PortableBackend {
    fn id(&self) -> &'static str {
        "portable"
    }

    fn eligibility(
        &self,
        context: &AppUpdateContext,
        installation: &DetectedInstallation,
    ) -> BackendEligibility {
        if installation.kind == InstallationKind::Development {
            return BackendEligibility::Fallback(BackendFallback::DevelopmentBuild);
        }
        if installation.kind != InstallationKind::Portable {
            return BackendEligibility::Fallback(BackendFallback::UnsupportedLayout);
        }
        let (Some(install_root), Some(_executable_rel)) =
            (installation.install_root.as_deref(), installation.executable_rel.as_deref())
        else {
            return BackendEligibility::Fallback(BackendFallback::UnsupportedLayout);
        };
        let Some(parent) = install_root.parent() else {
            return BackendEligibility::Fallback(BackendFallback::UnsupportedLayout);
        };
        let Some(manifest_path) = installation.package_manifest.as_deref() else {
            return BackendEligibility::Fallback(BackendFallback::MissingPackageManifest);
        };
        if !regular_non_link(manifest_path) {
            return BackendEligibility::Fallback(BackendFallback::MissingPackageManifest);
        }
        let Ok(bytes) = fs::read(manifest_path) else {
            return BackendEligibility::Fallback(BackendFallback::MissingPackageManifest);
        };
        if bytes.len() > 8 * 1024 * 1024 || serde_json::from_slice::<serde_json::Value>(&bytes).is_err() {
            return BackendEligibility::Fallback(BackendFallback::MissingPackageManifest);
        }
        let Some(helper) = installation.helper.as_deref() else {
            return BackendEligibility::Fallback(BackendFallback::MissingHelper);
        };
        if !helper.starts_with(install_root) || !regular_non_link(helper) {
            return BackendEligibility::Fallback(BackendFallback::MissingHelper);
        }
        if let Some(rel) = engine_json_rel(&context.platform)
            && !regular_non_link(&install_root.join(rel))
        {
            return BackendEligibility::Fallback(BackendFallback::UnsupportedLayout);
        }
        if !self.storage.writable_dir(parent) {
            return BackendEligibility::Fallback(BackendFallback::ReadOnlyInstall);
        }
        if !self.storage.same_volume(install_root, parent) {
            return BackendEligibility::Fallback(BackendFallback::UnsupportedLayout);
        }
        BackendEligibility::Eligible
    }

    fn prepare(
        &self,
        context: &AppUpdateContext,
        installation: &DetectedInstallation,
        client: &ReleaseClient,
        progress: &mut dyn FnMut(AppUpdateProgress),
        cancel: &CancelToken,
    ) -> Result<PreparedAppUpdate, UpdateError> {
        cancel.check()?;
        if !matches!(self.eligibility(context, installation), BackendEligibility::Eligible) {
            return Err(match self.eligibility(context, installation) {
                BackendEligibility::Fallback(reason) => UpdateError::Ineligible(reason),
                BackendEligibility::Eligible => unreachable!(),
            });
        }
        let package = context.package()?.clone();
        let format = expected_format(&context.platform)
            .ok_or_else(|| UpdateError::Invalid("Unsupported update platform.".into()))?;
        if package.format != format
            || package.asset != crate::app_asset_name(&context.target_version.to_string(), &context.platform, format)
        {
            return Err(UpdateError::Verification(
                "Application package entry does not match the target platform.".into(),
            ));
        }
        let install_root = installation.install_root.clone().unwrap();
        let install_parent = install_root.parent().unwrap().to_path_buf();
        let app_data = &context.app_data;
        if app_data.as_os_str().is_empty() || app_data.parent().is_none() {
            return Err(UpdateError::Invalid("Invalid application data directory.".into()));
        }
        let app_meta = fs::symlink_metadata(app_data)?;
        if is_link_or_reparse(&app_meta) || !app_meta.is_dir() {
            return Err(UpdateError::Invalid("Application data must be a regular directory.".into()));
        }
        let target_version = context.target_version.to_string();
        if target_version.is_empty()
            || target_version.len() > 64
            || target_version.chars().any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+')))
        {
            return Err(UpdateError::Invalid("Invalid target application version.".into()));
        }
        let updates = app_data.join("updates");
        let created_updates = create_dir_if_missing(&updates)?;
        let version_dir = updates.join(&target_version);
        let created_version_dir = create_dir_if_missing(&version_dir)?;
        struct Cleanup {
            version_dir: PathBuf,
            updates: PathBuf,
            created_version: bool,
            created_updates: bool,
            armed: bool,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if self.armed {
                    if self.created_version {
                        let _ = fs::remove_dir(&self.version_dir);
                    }
                    if self.created_updates {
                        let _ = fs::remove_dir(&self.updates);
                    }
                }
            }
        }
        let mut cleanup = Cleanup {
            version_dir: version_dir.clone(),
            updates: updates.clone(),
            created_version: created_version_dir,
            created_updates,
            armed: true,
        };
        let download_dir = tempfile::Builder::new()
            .prefix("download-")
            .tempdir_in(&version_dir)?;
        let download = ReleaseDownload {
            asset_name: package.asset.clone(),
            bytes: package.bytes,
            sha256: package.sha256.clone(),
            download_url: crate::release_download_url(&context.manifest.version, &package.asset),
        };
        progress(AppUpdateProgress::Downloading {
            bytes: 0,
            total: package.bytes,
        });
        let destination = download_dir.path().join(match format {
            crate::ArchiveFormat::Zip => "package.zip",
            crate::ArchiveFormat::TarGz => "package.tar.gz",
        });
        client.download_verified(
            &download,
            &destination,
            &mut |bytes, total| progress(AppUpdateProgress::Downloading { bytes, total }),
            cancel,
        )?;
        progress(AppUpdateProgress::Verifying);
        if !self.storage.writable_dir(&install_parent) {
            return Err(UpdateError::Ineligible(BackendFallback::ReadOnlyInstall));
        }
        if !self.storage.same_volume(&install_root, &install_parent) {
            return Err(UpdateError::Ineligible(BackendFallback::UnsupportedLayout));
        }
        let plan = Extractor::new().inspect_app(
            &destination,
            format,
            &context.platform,
            &target_version,
        )?;
        const RESERVE: u64 = 256 * 1024 * 1024;
        let required = plan
            .archive_bytes
            .checked_add(plan.expanded_bytes)
            .and_then(|value| value.checked_add(RESERVE))
            .ok_or(UpdateError::Ineligible(BackendFallback::InsufficientSpace))?;
        let free = self.storage.free_bytes(&install_parent)?;
        if free < required {
            return Err(UpdateError::Ineligible(BackendFallback::InsufficientSpace));
        }
        progress(AppUpdateProgress::Extracting);
        let staging = tempfile::Builder::new()
            .prefix(".utterlane-stage-")
            .tempdir_in(&install_parent)?;
        let extracted = Extractor::new().extract_app(
            &destination,
            format,
            &context.platform,
            &target_version,
            staging.path(),
            &mut |_, _| {},
            cancel,
        )?;
        progress(AppUpdateProgress::VerifyingPayload);
        verify_app_payload(&extracted, &context.platform, &target_version)?;
        cancel.check()?;
        let _ = installation.helper.as_ref();
        let _ = helper_rel;
        let payload_root = extracted.payload_root.clone();
        if !regular_non_link(&payload_root.join(&extracted.executable_rel)) {
            return Err(UpdateError::Verification("Staged application executable is missing.".into()));
        }
        let helper_rel_path = match context.platform.as_str() {
            "windows-x64" => "utterlane-updater.exe",
            "linux-x64" => "utterlane-updater",
            "macos-arm64" | "macos-x64" => "Utterlane.app/Contents/MacOS/utterlane-updater",
            _ => return Err(UpdateError::Invalid("Unsupported update platform.".into())),
        };
        if !regular_non_link(&payload_root.join(helper_rel_path)) {
            return Err(UpdateError::Verification("Staged update helper is missing.".into()));
        }
        let engine_rel = match context.platform.as_str() {
            "windows-x64" | "linux-x64" => "engine.json",
            "macos-arm64" | "macos-x64" => "Utterlane.app/Contents/MacOS/engine.json",
            _ => return Err(UpdateError::Invalid("Unsupported update platform.".into())),
        };
        if !regular_non_link(&payload_root.join(engine_rel)) {
            return Err(UpdateError::Verification("Staged engine identity is missing.".into()));
        }
        // Verify no model weights were extracted.
        let mut stack = vec![payload_root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path)?;
                if is_link_or_reparse(&metadata) {
                    return Err(UpdateError::Verification("Links are not allowed in update payloads.".into()));
                }
                if entry.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".gguf") {
                    return Err(UpdateError::Verification("Model weights are not allowed in update payloads.".into()));
                }
                if metadata.is_dir() {
                    stack.push(path);
                }
            }
        }
        cancel.check()?;
        progress(AppUpdateProgress::Ready);
        cancel.check()?;
        drop(download_dir);
        let prepared = PortablePrepared {
            _staging: staging,
            payload_root,
            context: context.clone(),
            installation: installation.clone(),
            package,
        };
        cancel.check()?;
        drop(cleanup);
        Ok(PreparedAppUpdate::boxed(
            "portable",
            &context.installed_version.to_string(),
            &target_version,
            Box::new(prepared),
        ))
    }

    fn activate(
        &self,
        prepared: &PreparedAppUpdate,
        context: &AppUpdateContext,
    ) -> Result<(), UpdateError> {
        crate::helper::launch_portable_activate(prepared, context, self.spawner.as_ref())
    }
}

fn create_dir_if_missing(path: &Path) -> Result<bool, UpdateError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(UpdateError::Invalid("Update storage path must be a regular directory.".into()));
            }
            Ok(false)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path)?;
            Ok(true)
        }
        Err(error) => Err(UpdateError::Io(error)),
    }
}

pub fn pending_migrations_path(app_data: &Path) -> PathBuf {
    app_data.join("updates/pending-migrations.json")
}

pub fn write_pending_migrations(
    app_data: &Path,
    from_version: &str,
    to_version: &str,
    app: &[DataMigration],
    engine: &[DataMigration],
) -> Result<(), UpdateError> {
    validate_identity(from_version, to_version)?;
    validate_data_migrations(app)?;
    validate_data_migrations(engine)?;
    if app_data.as_os_str().is_empty() || app_data.parent().is_none() {
        return Err(UpdateError::Invalid("Invalid application data directory.".into()));
    }
    let root_meta = fs::symlink_metadata(app_data)?;
    if is_link_or_reparse(&root_meta) || !root_meta.is_dir() {
        return Err(UpdateError::Invalid("Application data must be a regular directory.".into()));
    }
    let updates = app_data.join("updates");
    create_dir_if_missing(&updates)?;
    let path = pending_migrations_path(app_data);
    if let Ok(metadata) = fs::symlink_metadata(&path)
        && (is_link_or_reparse(&metadata) || !metadata.is_file())
    {
        return Err(UpdateError::Invalid("Pending migration path must be a regular file.".into()));
    }
    #[derive(serde::Serialize)]
    struct Pending<'a> {
        schema: u32,
        from_version: &'a str,
        to_version: &'a str,
        app: &'a [DataMigration],
        engine: &'a [DataMigration],
    }
    let bytes = serde_json::to_vec_pretty(&Pending {
        schema: 1,
        from_version,
        to_version,
        app,
        engine,
    })
    .map_err(|_| UpdateError::Invalid("Cannot serialize pending migrations.".into()))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".pending-")
        .tempfile_in(&updates)?;
    use std::io::Write;
    temp.write_all(&bytes).map_err(UpdateError::Io)?;
    temp.as_file().sync_all().map_err(UpdateError::Io)?;
    temp.persist(&path)
        .map_err(|error| UpdateError::Io(error.error))?;
    let _ = BTreeMap::<String, String>::new();
    Ok(())
}
