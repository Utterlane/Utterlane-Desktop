mod support;

use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use support::{FixtureResponse, FixtureServer, routed_client};
use update::{
    AppUpdateBackend, AppUpdateContext, AppUpdateProgress, BackendEligibility, BackendFallback,
    CancelToken, DataMigration, DetectedInstallation, Extractor, InstallationKind, PortableBackend,
    ProcessSpawner, StorageProbe, UpdateError, UpdateManifest, detect_installation,
    pending_migrations_path, write_pending_migrations,
};

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sha(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

struct FakeStorage {
    writable: AtomicBool,
    free: AtomicU64,
    same_volume: AtomicBool,
}

impl FakeStorage {
    fn ok() -> Self {
        Self {
            writable: AtomicBool::new(true),
            free: AtomicU64::new(64 * 1024 * 1024 * 1024),
            same_volume: AtomicBool::new(true),
        }
    }
}

impl StorageProbe for FakeStorage {
    fn writable_dir(&self, _dir: &Path) -> bool {
        self.writable.load(Ordering::Acquire)
    }
    fn free_bytes(&self, _dir: &Path) -> std::io::Result<u64> {
        Ok(self.free.load(Ordering::Acquire))
    }
    fn same_volume(&self, _a: &Path, _b: &Path) -> bool {
        self.same_volume.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct FakeSpawner {
    calls: Mutex<Vec<(PathBuf, Vec<OsString>, Option<PathBuf>)>>,
}

impl ProcessSpawner for FakeSpawner {
    fn spawn_detached(&self, program: &Path, args: &[OsString], cwd: Option<&Path>) -> std::io::Result<()> {
        self.calls.lock().unwrap().push((program.to_path_buf(), args.to_vec(), cwd.map(Path::to_path_buf)));
        Ok(())
    }
}

struct AppFixture {
    root: tempfile::TempDir,
    app_data: PathBuf,
    install_root: PathBuf,
    executable: PathBuf,
    installation: DetectedInstallation,
    archive_name: String,
    archive_bytes: Vec<u8>,
    manifest: UpdateManifest,
    old_files: BTreeMap<PathBuf, Vec<u8>>,
}

fn current_layout(platform: &str) -> (&'static str, &'static str, &'static str) {
    match platform {
        "windows-x64" => ("utterlane.exe", "utterlane-updater.exe", "engine.json"),
        "linux-x64" => ("utterlane", "utterlane-updater", "engine.json"),
        _ => (
            "Utterlane.app/Contents/MacOS/utterlane",
            "Utterlane.app/Contents/MacOS/utterlane-updater",
            "Utterlane.app/Contents/MacOS/engine.json",
        ),
    }
}

fn write_zip(path: &Path, root: &str, entries: &[(String, Vec<u8>, Option<u32>)]) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    for (rel, data, mode) in entries {
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        if let Some(mode) = mode {
            options = options.unix_permissions(*mode);
        }
        zip.start_file(format!("{root}/{rel}"), options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

fn write_tar_gz(path: &Path, root: &str, entries: &[(String, Vec<u8>, Option<u32>)]) {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (rel, data, mode) in entries {
            let mut header = tar::Header::new_gnu();
            {
                let old = header.as_old_mut();
                let name = format!("{root}/{rel}");
                let bytes = name.as_bytes();
                old.name[..bytes.len()].copy_from_slice(bytes);
            }
            header.set_mode(mode.unwrap_or(0o644));
            header.set_size(data.len() as u64);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder.append(&header, data.as_slice()).unwrap();
        }
        builder.finish().unwrap();
    }
    let mut encoder = flate2::write::GzEncoder::new(
        fs::File::create(path).unwrap(),
        flate2::Compression::default(),
    );
    encoder.write_all(&tar_bytes).unwrap();
    encoder.finish().unwrap();
}

fn app_fixture(extra_file: bool) -> AppFixture {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let app_data = base.join("app-data");
    let install_root = base.join(if cfg!(windows) { "Utterlane-Desktop-0.51.0-windows-x64" } else if cfg!(target_os = "macos") { "mac" } else { "Utterlane-Desktop-0.51.0-linux-x64" });
    let platform = local_asr::engine::current_platform();
    let (exe_rel, helper_rel, engine_rel) = current_layout(platform);
    fs::create_dir_all(&app_data).unwrap();
    // Old installation with matching layout files.
    for rel in [exe_rel, helper_rel, engine_rel] {
        let path = install_root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("old-{rel}")).unwrap();
    }
    fs::write(install_root.join("manifest.json"), br#"{"schema":1,"old":true}"#).unwrap();
    let executable = install_root.join(exe_rel);
    let installation = detect_installation(&executable, platform);
    assert_eq!(installation.kind, InstallationKind::Portable);
    let mut old_files = BTreeMap::new();
    let mut stack = vec![install_root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                old_files.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }

    // New application payload and package manifest.
    let version = "0.52.0";
    let mut files: Vec<(String, Vec<u8>, Option<u32>)> = Vec::new();
    let add = |files: &mut Vec<(String, Vec<u8>, Option<u32>)>, rel: &str, data: Vec<u8>, exec: bool| {
        files.push((
            rel.to_string(),
            data,
            if platform == "windows-x64" { None } else { Some(if exec { 0o755 } else { 0o644 }) },
        ));
    };
    add(&mut files, exe_rel, b"new executable".to_vec(), true);
    add(&mut files, helper_rel, b"new helper".to_vec(), true);
    add(&mut files, engine_rel, b"new engine identity".to_vec(), false);
    add(&mut files, if platform == "windows-x64" { "NOTICE" } else { "licenses/Notice.txt" }, b"notice".to_vec(), false);
    if extra_file {
        add(&mut files, if platform == "windows-x64" { "licenses/extra.txt" } else { "licenses/extra.txt" }, b"not in manifest".to_vec(), false);
    }
    let manifest_files: Vec<_> = files
        .iter()
        .filter(|(rel, _, _)| !(extra_file && rel == "licenses/extra.txt"))
        .collect();
    let manifest_bytes = if platform == "windows-x64" {
        let entries: Vec<_> = manifest_files
            .iter()
            .map(|(rel, data, _)| serde_json::json!({"path": rel, "bytes": data.len() as u64, "sha256": sha256(data)}))
            .collect();
        serde_json::to_vec_pretty(&serde_json::json!({"schema":1,"version":version,"platform":platform,"files":entries})).unwrap()
    } else {
        let entries: BTreeMap<_, _> = manifest_files
            .iter()
            .map(|(rel, data, mode)| (rel.clone(), serde_json::json!({"mode": mode.unwrap(), "bytes": data.len() as u64, "sha256": sha256(data)})))
            .collect();
        serde_json::to_vec_pretty(&serde_json::json!({"schema":1,"version":version,"platform":platform,"files":entries})).unwrap()
    };
    files.push(("manifest.json".into(), manifest_bytes, if platform == "windows-x64" { None } else { Some(0o644) }));
    let archive_name = update::app_asset_name(version, platform, if platform == "windows-x64" { update::ArchiveFormat::Zip } else { update::ArchiveFormat::TarGz });
    let archive_path = base.join("fixture-app-archive");
    let root_name = format!("Utterlane-Desktop-{version}-{platform}");
    let entries: Vec<_> = files.iter().map(|(r,d,m)| (r.clone(), d.clone(), *m)).collect();
    if platform == "windows-x64" {
        write_zip(&archive_path, &root_name, &entries);
    } else {
        write_tar_gz(&archive_path, &root_name, &entries);
    }
    let archive_bytes = fs::read(&archive_path).unwrap();
    let format = if platform == "windows-x64" { update::ArchiveFormat::Zip } else { update::ArchiveFormat::TarGz };
    let mut manifest = UpdateManifest {
        schema: 1,
        version: version.into(),
        tag: format!("v{version}"),
        release_url: update::canonical_release_url(version),
        platforms: BTreeMap::new(),
        engines: BTreeMap::new(),
    };
    manifest.platforms.insert(
        platform.into(),
        update::AppRelease {
            asset: archive_name.clone(),
            bytes: archive_bytes.len() as u64,
            sha256: sha256(&archive_bytes),
            format,
            installer: None,
            data_migrations: vec![DataMigration { id: "settings-v2".into(), summary: "Update settings layout".into() }],
        },
    );
    AppFixture {
        root,
        app_data,
        install_root,
        executable,
        installation,
        archive_name,
        archive_bytes,
        manifest,
        old_files,
    }
}

fn context(fixture: &AppFixture) -> AppUpdateContext {
    AppUpdateContext {
        app_data: fixture.app_data.clone(),
        current_exe: fixture.executable.clone(),
        launch_args: vec!["--fixture".into()],
        parent_pid: 42,
        installed_version: semver::Version::new(0, 51, 0),
        target_version: semver::Version::new(0, 52, 0),
        platform: local_asr::engine::current_platform().into(),
        release_url: update::canonical_release_url("0.52.0"),
        manifest: fixture.manifest.clone(),
    }
}

fn app_server(fixture: &AppFixture) -> FixtureServer {
    let asset = fixture.archive_name.clone();
    let bytes = fixture.archive_bytes.clone();
    FixtureServer::new(move |request| {
        if request.target.ends_with(&asset) {
            FixtureResponse::new(200, vec![], bytes.clone())
        } else {
            FixtureResponse::new(404, vec![], vec![])
        }
    })
}

fn staging_dirs(parent: &Path) -> Vec<PathBuf> {
    fs::read_dir(parent)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with(".utterlane-stage-"))
                .collect()
        })
        .unwrap_or_default()
}

fn assert_old_install_unchanged(fixture: &AppFixture) {
    for (path, bytes) in &fixture.old_files {
        assert_eq!(&fs::read(path).unwrap(), bytes, "installation changed: {path:?}");
    }
    assert!(staging_dirs(fixture.install_root.parent().unwrap()).is_empty());
    assert!(!fixture.app_data.join("updates").exists());
}

fn prepare_result(
    backend: &PortableBackend,
    fixture: &AppFixture,
    client: &update::ReleaseClient,
    progress: &mut dyn FnMut(AppUpdateProgress),
    cancel: &CancelToken,
) -> Result<update::PreparedAppUpdate, UpdateError> {
    backend.prepare(&context(fixture), &fixture.installation, client, progress, cancel)
}

#[test]
fn prepare_stages_sibling_on_same_volume_and_cleans_up_on_failure_or_cancel() {
    let fixture = app_fixture(false);
    let server = app_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let storage = Arc::new(FakeStorage::ok());
    let spawner = Arc::new(FakeSpawner::default());
    let backend = PortableBackend::with(storage.clone(), spawner.clone());
    assert_eq!(backend.eligibility(&context(&fixture), &fixture.installation), BackendEligibility::Eligible);
    let mut progress = Vec::new();
    let prepared = match prepare_result(&backend, &fixture, &client, &mut |event| progress.push(event), &CancelToken::new()) {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("PREP ERR {error:?} requests={:?} url={:?}", server.requests().iter().map(|r| r.target.clone()).collect::<Vec<_>>(), context(&fixture).manifest.platforms.get(local_asr::engine::current_platform()).map(|p| p.asset.clone()));
            panic!("{error:?}");
        }
    };
    assert_eq!(prepared.backend(), "portable");
    assert_eq!(((prepared.from_version()), prepared.to_version()), ("0.51.0", "0.52.0"));
    let staging = staging_dirs(fixture.install_root.parent().unwrap());
    assert_eq!(staging.len(), 1);
    assert!(staging[0].starts_with(fixture.install_root.parent().unwrap()));
    assert_old_install_unchanged_before_drop(&fixture);
    let stages: Vec<_> = progress.iter().map(|event| match event {
        AppUpdateProgress::Downloading { .. } => 0,
        AppUpdateProgress::Verifying => 1,
        AppUpdateProgress::Extracting => 2,
        AppUpdateProgress::VerifyingPayload => 3,
        AppUpdateProgress::Ready => 4,
    }).collect();
    assert!(stages.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(*stages.last().unwrap(), 4);
    drop(prepared);
    assert!(staging_dirs(fixture.install_root.parent().unwrap()).is_empty());

    // Low free space fails with Ineligible and cleans up.
    let fixture_low = app_fixture(false);
    let server_low = app_server(&fixture_low);
    let client_low = routed_client(&server_low, "0.51.0");
    let low = Arc::new(FakeStorage::ok());
    low.free.store(1, Ordering::Release);
    let backend_low = PortableBackend::with(low, spawner.clone());
    let error = prepare_result(&backend_low, &fixture_low, &client_low, &mut |_| {}, &CancelToken::new()).unwrap_err();
    assert!(matches!(error, UpdateError::Ineligible(BackendFallback::InsufficientSpace)), "{error:?}");
    assert_old_install_unchanged(&fixture_low);

    // Wrong hash fails verification and cleans up.
    let fixture_hash = app_fixture(false);
    let server_hash = app_server(&fixture_hash);
    let client_hash = routed_client(&server_hash, "0.51.0");
    let mut bad_context = context(&fixture_hash);
    bad_context.manifest.platforms.get_mut(&bad_context.platform).unwrap().sha256 = sha('0');
    let backend = PortableBackend::with(Arc::new(FakeStorage::ok()), spawner.clone());
    let error = backend.prepare(&bad_context, &fixture_hash.installation, &client_hash, &mut |_| {}, &CancelToken::new()).unwrap_err();
    assert!(matches!(error, UpdateError::Verification(_)), "{error:?}");
    assert_old_install_unchanged(&fixture_hash);

    // Extra payload file not in manifest fails package verification.
    let fixture_bad = app_fixture(true);
    let server_bad = app_server(&fixture_bad);
    let client_bad = routed_client(&server_bad, "0.51.0");
    let error = prepare_result(&backend, &fixture_bad, &client_bad, &mut |_| {}, &CancelToken::new()).unwrap_err();
    assert!(matches!(error, UpdateError::Verification(_)), "{error:?}");
    assert_old_install_unchanged(&fixture_bad);

    // Cancellation before and during download cleans up.
    let fixture_cancel = app_fixture(false);
    let server_cancel = app_server(&fixture_cancel);
    let client_cancel = routed_client(&server_cancel, "0.51.0");
    let mut cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        prepare_result(&backend, &fixture_cancel, &client_cancel, &mut |_| {}, &cancel),
        Err(UpdateError::Cancelled)
    ));
    assert_old_install_unchanged(&fixture_cancel);
    let cancel = CancelToken::new();
    let signal = cancel.clone();
    let error = prepare_result(
        &backend,
        &fixture_cancel,
        &client_cancel,
        &mut |event| {
            if let AppUpdateProgress::Downloading { bytes, .. } = event
                && bytes > 0
            {
                signal.cancel();
            }
        },
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(error, UpdateError::Cancelled), "{error:?}");
    assert_old_install_unchanged(&fixture_cancel);
}

fn assert_old_install_unchanged_before_drop(fixture: &AppFixture) {
    for (path, bytes) in &fixture.old_files {
        assert_eq!(&fs::read(path).unwrap(), bytes);
    }
}

#[test]
fn eligibility_covers_readonly_cross_volume_missing_files_and_invalid_manifest() {
    let fixture = app_fixture(false);
    let context = context(&fixture);
    let spawner = Arc::new(FakeSpawner::default());
    let storage = Arc::new(FakeStorage::ok());
    let backend = PortableBackend::with(storage.clone(), spawner);
    assert_eq!(backend.eligibility(&context, &fixture.installation), BackendEligibility::Eligible);
    storage.writable.store(false, Ordering::Release);
    assert_eq!(backend.eligibility(&context, &fixture.installation), BackendEligibility::Fallback(BackendFallback::ReadOnlyInstall));
    storage.writable.store(true, Ordering::Release);
    storage.same_volume.store(false, Ordering::Release);
    assert_eq!(backend.eligibility(&context, &fixture.installation), BackendEligibility::Fallback(BackendFallback::UnsupportedLayout));
    storage.same_volume.store(true, Ordering::Release);

    let mut missing_helper = fixture.installation.clone();
    missing_helper.helper = None;
    assert_eq!(backend.eligibility(&context, &missing_helper), BackendEligibility::Fallback(BackendFallback::MissingHelper));
    let mut missing_manifest = fixture.installation.clone();
    missing_manifest.package_manifest = None;
    assert_eq!(backend.eligibility(&context, &missing_manifest), BackendEligibility::Fallback(BackendFallback::MissingPackageManifest));
    let mut bad_manifest = fixture.installation.clone();
    let bad_path = fixture.root.path().join("bad-manifest.json");
    fs::write(&bad_path, b"not-json").unwrap();
    bad_manifest.package_manifest = Some(bad_path);
    assert_eq!(backend.eligibility(&context, &bad_manifest), BackendEligibility::Fallback(BackendFallback::MissingPackageManifest));
    let mut dev = fixture.installation.clone();
    dev.kind = InstallationKind::Development;
    assert_eq!(backend.eligibility(&context, &dev), BackendEligibility::Fallback(BackendFallback::DevelopmentBuild));
    let mut unknown = fixture.installation.clone();
    unknown.kind = InstallationKind::Unknown;
    assert_eq!(backend.eligibility(&context, &unknown), BackendEligibility::Fallback(BackendFallback::UnsupportedLayout));
    // Symlinked helper/manifest paths are refused when link creation is available.
    #[cfg(windows)]
    let link_ok = std::os::windows::fs::symlink_file(fixture.root.path().join("missing-target"), fixture.root.path().join("link")).is_ok();
    #[cfg(unix)]
    let link_ok = std::os::unix::fs::symlink(fixture.root.path().join("missing-target"), fixture.root.path().join("link")).is_ok();
    if link_ok {
        let mut linked = fixture.installation.clone();
        linked.helper = Some(fixture.root.path().join("link"));
        assert_eq!(backend.eligibility(&context, &linked), BackendEligibility::Fallback(BackendFallback::MissingHelper));
    }
    let _ = context.package().unwrap();
}

#[test]
fn cancellation_during_verification_or_ready_does_not_return_a_prepared_update() {
    for cancel_stage in [AppUpdateProgress::VerifyingPayload, AppUpdateProgress::Ready] {
        let fixture = app_fixture(false);
        let server = app_server(&fixture);
        let client = routed_client(&server, "0.51.0");
        let backend = PortableBackend::with(Arc::new(FakeStorage::ok()), Arc::new(FakeSpawner::default()));
        let cancel = CancelToken::new();
        let signal = cancel.clone();
        let error = prepare_result(
            &backend,
            &fixture,
            &client,
            &mut |event| {
                if std::mem::discriminant(&event) == std::mem::discriminant(&cancel_stage) {
                    signal.cancel();
                }
            },
            &cancel,
        )
        .unwrap_err();
        assert!(matches!(error, UpdateError::Cancelled), "{cancel_stage:?}: {error:?}");
        assert_old_install_unchanged(&fixture);
    }
}

#[test]
fn pending_migrations_are_atomic_validated_and_inspect_rejects_bad_archives() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = vec![DataMigration { id: "settings-v2".into(), summary: "Update settings layout".into() }];
    write_pending_migrations(root, "0.51.0", "0.52.0", &app, &[]).unwrap();
    let path = pending_migrations_path(root);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"schema\": 1") || text.contains("\"schema\":1"));
    assert!(text.contains("\"from_version\": \"0.51.0\""));
    assert!(text.contains("\"to_version\": \"0.52.0\""));
    assert!(text.contains("settings-v2"));
    let entries: Vec<_> = fs::read_dir(root.join("updates")).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(entries, ["pending-migrations.json"]);
    assert!(write_pending_migrations(root, "0.51.0", "0.52.0", &[DataMigration { id: "same".into(), summary: "one".into() }, DataMigration { id: "same".into(), summary: "two".into() }], &[]).is_err());
    assert!(write_pending_migrations(root, "0.51.0", "0.52.0", &[DataMigration { id: "bad".into(), summary: "line\nbreak".into() }], &[]).is_err());
    assert!(write_pending_migrations(Path::new(""), "0.51.0", "0.52.0", &[], &[]).is_err());

    let fixture = app_fixture(false);
    let plan = Extractor::new().inspect_app(
        &fixture.root.path().join("fixture-app-archive"),
        fixture.manifest.platforms.values().next().unwrap().format,
        local_asr::engine::current_platform(),
        "0.52.0",
    ).unwrap();
    assert!(plan.expanded_bytes > 0 && plan.archive_bytes > 0 && plan.entry_count >= 4);
    let corrupt = fixture.root.path().join("corrupt.zip");
    fs::write(&corrupt, b"not an archive").unwrap();
    assert!(Extractor::new().inspect_app(
        &corrupt,
        fixture.manifest.platforms.values().next().unwrap().format,
        local_asr::engine::current_platform(),
        "0.52.0",
    ).is_err());
}
