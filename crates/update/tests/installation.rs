use std::fs;
use update::{
    BackendEligibility, InstallerArtifact, UpdateManifest, detect_installation,
    select_app_backend,
};
use std::collections::BTreeMap;

fn manifest(platform: &str, installer: Option<InstallerArtifact>) -> UpdateManifest {
    let format = if platform == "windows-x64" {
        update::ArchiveFormat::Zip
    } else {
        update::ArchiveFormat::TarGz
    };
    let mut manifest = UpdateManifest {
        schema: 1,
        version: "0.52.0".into(),
        tag: "v0.52.0".into(),
        release_url: update::canonical_release_url("0.52.0"),
        platforms: BTreeMap::new(),
        engines: BTreeMap::new(),
    };
    manifest.platforms.insert(
        platform.into(),
        update::AppRelease {
            asset: update::app_asset_name("0.52.0", platform, format),
            bytes: 10,
            sha256: "a".repeat(64),
            format,
            installer,
            data_migrations: vec![],
        },
    );
    manifest
}

fn context(platform: &str, current_exe: std::path::PathBuf, installer: Option<InstallerArtifact>) -> update::AppUpdateContext {
    update::AppUpdateContext {
        app_data: std::path::PathBuf::from("app-data"),
        current_exe,
        launch_args: vec![],
        parent_pid: 1,
        installed_version: semver::Version::new(0, 51, 0),
        target_version: semver::Version::new(0, 52, 0),
        platform: platform.into(),
        release_url: update::canonical_release_url("0.52.0"),
        manifest: manifest(platform, installer),
    }
}

#[test]
fn portable_layout_detection_handles_windows_linux_and_macos_shapes_and_rejects_development_builds() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path();
    // Windows shape.
    let win_root = root_path.join("windows");
    fs::create_dir_all(&win_root).unwrap();
    for name in ["utterlane.exe", "utterlane-updater.exe", "manifest.json", "engine.json"] {
        fs::write(win_root.join(name), b"fixture").unwrap();
    }
    let windows_exe = win_root.join("utterlane.exe");
    let detected = detect_installation(&windows_exe, "windows-x64");
    assert_eq!(detected.kind, update::InstallationKind::Portable);
    assert_eq!(detected.install_root.as_deref(), Some(win_root.as_path()));
    assert!(detected.helper.unwrap().ends_with("utterlane-updater.exe"));
    assert!(detected.package_manifest.unwrap().ends_with("manifest.json"));
    assert_eq!(windows_exe.file_name().unwrap(), "utterlane.exe");

    // Linux shape.
    let linux_root = root_path.join("linux");
    fs::create_dir_all(&linux_root).unwrap();
    for name in ["utterlane", "utterlane-updater", "manifest.json", "engine.json"] {
        fs::write(linux_root.join(name), b"fixture").unwrap();
    }
    let linux_exe = linux_root.join("utterlane");
    let detected = detect_installation(&linux_exe, "linux-x64");
    assert_eq!(detected.kind, update::InstallationKind::Portable);
    assert_eq!(detected.install_root.as_deref(), Some(linux_root.as_path()));

    // macOS shape.
    let mac_root = root_path.join("mac-install");
    let macos = mac_root.join("Utterlane.app/Contents/MacOS");
    fs::create_dir_all(&macos).unwrap();
    for name in ["utterlane", "utterlane-updater", "engine.json"] {
        fs::write(macos.join(name), b"fixture").unwrap();
    }
    fs::write(mac_root.join("manifest.json"), b"fixture").unwrap();
    let mac_exe = macos.join("utterlane");
    let mac = detect_installation(&mac_exe, "macos-arm64");
    assert_eq!(mac.kind, update::InstallationKind::Portable);
    assert_eq!(mac.install_root.as_deref(), Some(mac_root.as_path()));
    assert!(mac.install_root.unwrap().join("Utterlane.app").is_dir());
    assert_eq!(
        mac.executable_rel.as_deref(),
        Some(std::path::Path::new("Utterlane.app/Contents/MacOS/utterlane"))
    );
    assert!(detect_installation(&mac_exe, "macos-x64").kind == update::InstallationKind::Portable);

    // Development and stray executables.
    let dev_exe = root_path.join("target/debug/utterlane.exe");
    fs::create_dir_all(dev_exe.parent().unwrap()).unwrap();
    fs::write(&dev_exe, b"dev").unwrap();
    assert_eq!(detect_installation(&dev_exe, "windows-x64").kind, update::InstallationKind::Development);
    let stray = root_path.join("stray/utterlane.exe");
    fs::create_dir_all(stray.parent().unwrap()).unwrap();
    fs::write(&stray, b"stray").unwrap();
    assert_eq!(detect_installation(&stray, "linux-x64").kind, update::InstallationKind::Unknown);

    // Selection with no installer backend uses portable eligibility.
    let installation = detect_installation(&windows_exe, "windows-x64");
    let ctx = context("windows-x64", windows_exe.clone(), None);
    // A fake backend is defined in unit tests; compile-time selection returns a fallback here
    // when portable has no matching manifest in this fixture? manifest exists, so eligible.
    struct Stub;
    impl update::AppUpdateBackend for Stub {
        fn id(&self) -> &'static str { "portable" }
        fn eligibility(&self, _: &update::AppUpdateContext, _: &update::DetectedInstallation) -> BackendEligibility {
            BackendEligibility::Fallback(update::BackendFallback::UnsupportedLayout)
        }
        fn prepare(&self, _: &update::AppUpdateContext, _: &update::DetectedInstallation, _: &update::ReleaseClient, _: &mut dyn FnMut(update::AppUpdateProgress), _: &update::CancelToken) -> Result<update::PreparedAppUpdate, update::UpdateError> {
            unreachable!()
        }
        fn activate(&self, _: &update::PreparedAppUpdate, _: &update::AppUpdateContext) -> Result<(), update::UpdateError> {
            unreachable!()
        }
    }
    let stub = Stub;
    match select_app_backend(&stub, &[], &installation, &ctx) {
        update::BackendChoice::Fallback(update::BackendFallback::UnsupportedLayout) => {}
        _ => panic!("expected fallback"),
    }
}
