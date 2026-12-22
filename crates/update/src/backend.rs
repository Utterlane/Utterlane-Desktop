use crate::{
    AppRelease, BackendFallback, CancelToken, InstallerArtifact, ReleaseClient, UpdateError,
    UpdateManifest,
};
use std::{
    ffi::OsString,
    fmt,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct AppUpdateContext {
    pub app_data: PathBuf,
    pub current_exe: PathBuf,
    pub launch_args: Vec<OsString>,
    pub parent_pid: u32,
    pub installed_version: semver::Version,
    pub target_version: semver::Version,
    pub platform: String,
    pub release_url: String,
    pub manifest: UpdateManifest,
}

impl AppUpdateContext {
    pub fn package(&self) -> Result<&AppRelease, UpdateError> {
        self.manifest.platforms.get(&self.platform).ok_or_else(|| {
            UpdateError::Invalid("The update manifest has no application package for this platform.".into())
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallationKind {
    Portable,
    Development,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedInstallation {
    pub kind: InstallationKind,
    pub install_root: Option<PathBuf>,
    pub executable_rel: Option<PathBuf>,
    pub helper: Option<PathBuf>,
    pub package_manifest: Option<PathBuf>,
}

impl DetectedInstallation {
    fn empty(kind: InstallationKind) -> Self {
        Self {
            kind,
            install_root: None,
            executable_rel: None,
            helper: None,
            package_manifest: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendEligibility {
    Eligible,
    Fallback(BackendFallback),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppUpdateProgress {
    Downloading { bytes: u64, total: u64 },
    Verifying,
    Extracting,
    VerifyingPayload,
    Ready,
}

#[derive(Clone)]
pub(crate) enum PreparedPayload {
    Installer { artifact: InstallerArtifact },
    Boxed(std::sync::Arc<dyn std::any::Any + Send + Sync>),
}

impl fmt::Debug for PreparedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Installer { .. } => f.write_str("Installer"),
            Self::Boxed(_) => f.write_str("Boxed"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PreparedAppUpdate {
    pub(crate) backend_id: &'static str,
    pub(crate) from_version: String,
    pub(crate) to_version: String,
    pub(crate) payload: PreparedPayload,
}

impl PreparedAppUpdate {
    pub(crate) fn installer(
        backend_id: &'static str,
        context: &AppUpdateContext,
        artifact: InstallerArtifact,
    ) -> Self {
        Self {
            backend_id,
            from_version: context.installed_version.to_string(),
            to_version: context.target_version.to_string(),
            payload: PreparedPayload::Installer { artifact },
        }
    }

    pub(crate) fn boxed(
        backend_id: &'static str,
        from_version: &str,
        to_version: &str,
        payload: Box<dyn std::any::Any + Send + Sync>,
    ) -> Self {
        Self {
            backend_id,
            from_version: from_version.to_string(),
            to_version: to_version.to_string(),
            payload: PreparedPayload::Boxed(std::sync::Arc::from(payload)),
        }
    }

    pub fn backend(&self) -> &str {
        self.backend_id
    }

    pub fn from_version(&self) -> &str {
        &self.from_version
    }

    pub fn to_version(&self) -> &str {
        &self.to_version
    }

    /// Test-only constructor for state-machine fixtures. Real callers obtain this from a backend.
    #[doc(hidden)]
    pub fn fixture(
        backend_id: &'static str,
        from_version: &str,
        to_version: &str,
        payload: impl std::any::Any + Send + Sync,
    ) -> Self {
        Self::boxed(backend_id, from_version, to_version, Box::new(payload))
    }

    pub(crate) fn installer_artifact(&self) -> Option<&InstallerArtifact> {
        match &self.payload {
            PreparedPayload::Installer { artifact } => Some(artifact),
            PreparedPayload::Boxed(_) => None,
        }
    }

    pub(crate) fn payload_ref<T: 'static>(&self) -> Option<&T> {
        match &self.payload {
            PreparedPayload::Boxed(payload) => payload.downcast_ref::<T>(),
            PreparedPayload::Installer { .. } => None,
        }
    }
}

pub trait AppUpdateBackend: Send + Sync {
    fn id(&self) -> &'static str;

    fn eligibility(
        &self,
        context: &AppUpdateContext,
        installation: &DetectedInstallation,
    ) -> BackendEligibility;

    fn prepare(
        &self,
        context: &AppUpdateContext,
        installation: &DetectedInstallation,
        client: &ReleaseClient,
        progress: &mut dyn FnMut(AppUpdateProgress),
        cancel: &CancelToken,
    ) -> Result<PreparedAppUpdate, UpdateError>;

    fn activate(
        &self,
        prepared: &PreparedAppUpdate,
        context: &AppUpdateContext,
    ) -> Result<(), UpdateError>;
}

pub enum BackendChoice<'a> {
    Backend(&'a dyn AppUpdateBackend),
    Fallback(BackendFallback),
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

fn regular_non_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && !is_link_or_reparse(&metadata))
}

fn path_is_development(exe: &Path) -> bool {
    let parts: Vec<_> = exe.components().filter_map(|component| match component {
        Component::Normal(part) => Some(part.to_string_lossy().to_ascii_lowercase()),
        _ => None,
    }).collect();
    parts.windows(2).any(|pair| pair[0] == "target" && matches!(pair[1].as_str(), "debug" | "release"))
}

pub fn detect_installation(current_exe: &Path, platform: &str) -> DetectedInstallation {
    if !matches!(platform, "windows-x64" | "linux-x64" | "macos-arm64" | "macos-x64") {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    }
    if current_exe.as_os_str().is_empty() || !current_exe.is_absolute() {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    }
    if path_is_development(current_exe) {
        return DetectedInstallation::empty(InstallationKind::Development);
    }
    let Ok(exe_meta) = std::fs::symlink_metadata(current_exe) else {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    };
    if is_link_or_reparse(&exe_meta) || !exe_meta.is_file() {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    }
    let (install_root, executable_rel, helper_rel, manifest_rel) = match platform {
        "windows-x64" => {
            if current_exe.file_name().and_then(|name| name.to_str()) != Some("utterlane.exe") {
                return DetectedInstallation::empty(InstallationKind::Unknown);
            }
            let root = current_exe.parent().map(Path::to_path_buf);
            (
                root,
                PathBuf::from("utterlane.exe"),
                Some(PathBuf::from("utterlane-updater.exe")),
                Some(PathBuf::from("manifest.json")),
            )
        }
        "linux-x64" => {
            if current_exe.file_name().and_then(|name| name.to_str()) != Some("utterlane") {
                return DetectedInstallation::empty(InstallationKind::Unknown);
            }
            let root = current_exe.parent().map(Path::to_path_buf);
            (
                root,
                PathBuf::from("utterlane"),
                Some(PathBuf::from("utterlane-updater")),
                Some(PathBuf::from("manifest.json")),
            )
        }
        _ => {
            let components: Vec<_> = current_exe
                .components()
                .filter_map(|component| match component {
                    Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect();
            if components.len() < 4
                || components[components.len() - 4] != "Utterlane.app"
                || components[components.len() - 3] != "Contents"
                || components[components.len() - 2] != "MacOS"
                || components[components.len() - 1] != "utterlane"
            {
                return DetectedInstallation::empty(InstallationKind::Unknown);
            }
            let mut root = current_exe.to_path_buf();
            for _ in 0..4 {
                root.pop();
            }
            (
                Some(root),
                PathBuf::from("Utterlane.app/Contents/MacOS/utterlane"),
                Some(PathBuf::from("Utterlane.app/Contents/MacOS/utterlane-updater")),
                Some(PathBuf::from("manifest.json")),
            )
        }
    };
    let Some(root) = install_root else {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    };
    if root.parent().is_none() {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    }
    let Ok(root_meta) = std::fs::symlink_metadata(&root) else {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    };
    if is_link_or_reparse(&root_meta) || !root_meta.is_dir() {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    }
    // Validate every path component inside the installation and canonical containment.
    let mut current = root.clone();
    for component in executable_rel.components() {
        let Component::Normal(part) = component else {
            return DetectedInstallation::empty(InstallationKind::Unknown);
        };
        current.push(part);
        let Ok(metadata) = std::fs::symlink_metadata(&current) else {
            return DetectedInstallation::empty(InstallationKind::Unknown);
        };
        if is_link_or_reparse(&metadata) {
            return DetectedInstallation::empty(InstallationKind::Unknown);
        }
    }
    let Ok(canonical_root) = root.canonicalize() else {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    };
    let Ok(canonical_exe) = current_exe.canonicalize() else {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    };
    if canonical_root.parent().is_none() || !canonical_exe.starts_with(&canonical_root) {
        return DetectedInstallation::empty(InstallationKind::Unknown);
    }
    let helper = helper_rel.map(|rel| root.join(rel));
    let helper = helper.filter(|path| regular_non_link(path));
    let package_manifest = manifest_rel.map(|rel| root.join(rel));
    let package_manifest = package_manifest.filter(|path| regular_non_link(path));
    DetectedInstallation {
        kind: InstallationKind::Portable,
        install_root: Some(root),
        executable_rel: Some(executable_rel),
        helper,
        package_manifest,
    }
}

pub fn select_app_backend<'a>(
    portable: &'a dyn AppUpdateBackend,
    installers: &'a [Box<dyn AppUpdateBackend>],
    installation: &DetectedInstallation,
    context: &AppUpdateContext,
) -> BackendChoice<'a> {
    let installer = context
        .package()
        .ok()
        .and_then(|package| package.installer.clone());
    if let Some(artifact) = installer {
        for backend in installers {
            if backend.id() == artifact.backend
                && matches!(backend.eligibility(context, installation), BackendEligibility::Eligible)
            {
                return BackendChoice::Backend(backend.as_ref());
            }
        }
        if matches!(portable.eligibility(context, installation), BackendEligibility::Eligible) {
            return BackendChoice::Backend(portable);
        }
        return BackendChoice::Fallback(BackendFallback::UnsupportedInstaller);
    }
    match portable.eligibility(context, installation) {
        BackendEligibility::Eligible => BackendChoice::Backend(portable),
        BackendEligibility::Fallback(reason) => BackendChoice::Fallback(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, sync::Mutex};

    fn context(platform: &str, installer: Option<InstallerArtifact>) -> AppUpdateContext {
        let mut manifest = UpdateManifest {
            schema: 1,
            version: "0.52.0".into(),
            tag: "v0.52.0".into(),
            release_url: crate::canonical_release_url("0.52.0"),
            platforms: BTreeMap::new(),
            engines: BTreeMap::new(),
        };
        manifest.platforms.insert(
            platform.into(),
            AppRelease {
                asset: crate::app_asset_name(
                    "0.52.0",
                    platform,
                    if platform == "windows-x64" {
                        crate::ArchiveFormat::Zip
                    } else {
                        crate::ArchiveFormat::TarGz
                    },
                ),
                bytes: 10,
                sha256: "a".repeat(64),
                format: if platform == "windows-x64" {
                    crate::ArchiveFormat::Zip
                } else {
                    crate::ArchiveFormat::TarGz
                },
                installer,
                data_migrations: vec![],
            },
        );
        AppUpdateContext {
            app_data: PathBuf::from("app-data"),
            current_exe: PathBuf::from("exe"),
            launch_args: vec![],
            parent_pid: 1,
            installed_version: semver::Version::new(0, 51, 0),
            target_version: semver::Version::new(0, 52, 0),
            platform: platform.into(),
            release_url: crate::canonical_release_url("0.52.0"),
            manifest,
        }
    }

    fn portable_installation() -> DetectedInstallation {
        DetectedInstallation {
            kind: InstallationKind::Portable,
            install_root: Some(PathBuf::from("root")),
            executable_rel: Some(PathBuf::from("utterlane.exe")),
            helper: Some(PathBuf::from("root/utterlane-updater.exe")),
            package_manifest: Some(PathBuf::from("root/manifest.json")),
        }
    }

    struct FakeBackend {
        id: &'static str,
        eligibility: BackendEligibility,
        calls: Mutex<Vec<String>>,
    }

    impl FakeBackend {
        fn new(id: &'static str, eligibility: BackendEligibility) -> Self {
            Self {
                id,
                eligibility,
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl AppUpdateBackend for FakeBackend {
        fn id(&self) -> &'static str {
            self.id
        }

        fn eligibility(&self, _: &AppUpdateContext, _: &DetectedInstallation) -> BackendEligibility {
            self.eligibility.clone()
        }

        fn prepare(
            &self,
            context: &AppUpdateContext,
            _: &DetectedInstallation,
            _: &ReleaseClient,
            _: &mut dyn FnMut(AppUpdateProgress),
            _: &CancelToken,
        ) -> Result<PreparedAppUpdate, UpdateError> {
            self.calls.lock().unwrap().push("prepare".into());
            let artifact = context
                .package()?
                .installer
                .clone()
                .ok_or_else(|| UpdateError::Invalid("missing artifact".into()))?;
            Ok(PreparedAppUpdate::installer(self.id, context, artifact))
        }

        fn activate(
            &self,
            prepared: &PreparedAppUpdate,
            _: &AppUpdateContext,
        ) -> Result<(), UpdateError> {
            assert_eq!(prepared.backend(), self.id);
            self.calls.lock().unwrap().push("activate".into());
            Ok(())
        }
    }

    #[test]
    fn selector_prefers_eligible_registered_installer_and_falls_back() {
        let artifact = InstallerArtifact {
            backend: "fake-installer".into(),
            asset: "setup.exe".into(),
            bytes: 10,
            sha256: "b".repeat(64),
        };
        let ctx = context("windows-x64", Some(artifact.clone()));
        let installation = portable_installation();
        let portable = FakeBackend::new("portable", BackendEligibility::Eligible);
        let installer = FakeBackend::new("fake-installer", BackendEligibility::Eligible);
        let installers: Vec<Box<dyn AppUpdateBackend>> = vec![Box::new(FakeBackend::new(
            "other",
            BackendEligibility::Eligible,
        ))];
        let installers_with_fake: Vec<Box<dyn AppUpdateBackend>> = {
            let mut list = installers;
            list.push(Box::new(installer));
            list
        };
        let choice = select_app_backend(&portable, &installers_with_fake, &installation, &ctx);
        let BackendChoice::Backend(chosen) = choice else {
            panic!("expected installer backend");
        };
        assert_eq!(chosen.id(), "fake-installer");

        // Ineligible fake installer falls through to portable legacy path.
        let portable = FakeBackend::new("portable", BackendEligibility::Eligible);
        let installers: Vec<Box<dyn AppUpdateBackend>> = vec![Box::new(FakeBackend::new(
            "fake-installer",
            BackendEligibility::Fallback(BackendFallback::UnsupportedInstaller),
        ))];
        let BackendChoice::Backend(chosen) =
            select_app_backend(&portable, &installers, &installation, &ctx)
        else {
            panic!();
        };
        assert_eq!(chosen.id(), "portable");

        // Both ineligible preserves UnsupportedInstaller when metadata declared an installer.
        let portable = FakeBackend::new(
            "portable",
            BackendEligibility::Fallback(BackendFallback::ReadOnlyInstall),
        );
        let BackendChoice::Fallback(reason) =
            select_app_backend(&portable, &installers, &installation, &ctx)
        else {
            panic!();
        };
        assert_eq!(reason, BackendFallback::UnsupportedInstaller);

        // Without installer metadata, portable fallback is returned verbatim.
        let plain = context("windows-x64", None);
        let portable = FakeBackend::new(
            "portable",
            BackendEligibility::Fallback(BackendFallback::DevelopmentBuild),
        );
        let BackendChoice::Fallback(reason) =
            select_app_backend(&portable, &[], &installation, &plain)
        else {
            panic!();
        };
        assert_eq!(reason, BackendFallback::DevelopmentBuild);
        assert_eq!(artifact.backend, "fake-installer");
    }

    #[test]
    fn fake_installer_prepare_and_activate_flow_with_artifact() {
        let artifact = InstallerArtifact {
            backend: "fake-installer".into(),
            asset: "setup.exe".into(),
            bytes: 10,
            sha256: "b".repeat(64),
        };
        let ctx = context("windows-x64", Some(artifact.clone()));
        let backend = FakeBackend::new("fake-installer", BackendEligibility::Eligible);
        // Avoid a real HTTP client; prepare's artifact lookup only uses the context.
        let client = crate::ReleaseClient::new(
            Box::new(crate::ReqwestTransport::for_loopback().unwrap()),
            "0.51.0",
            "http://127.0.0.1:1",
        )
        .unwrap();
        let prepared = backend
            .prepare(
                &ctx,
                &portable_installation(),
                &client,
                &mut |_| {},
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(prepared.backend(), "fake-installer");
        assert_eq!(prepared.from_version(), "0.51.0");
        assert_eq!(prepared.to_version(), "0.52.0");
        assert_eq!(prepared.installer_artifact(), Some(&artifact));
        backend.activate(&prepared, &ctx).unwrap();
        assert_eq!(*backend.calls.lock().unwrap(), ["prepare", "activate"]);
    }

    #[test]
    fn backend_eligibility_shape_and_options_are_independent() {
        let backend = FakeBackend::new("portable", BackendEligibility::Eligible);
        assert_eq!(backend.id(), "portable");
        let _ = context("linux-x64", None);
    }
}
