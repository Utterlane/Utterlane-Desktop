//! Local fixture end-to-end release flow; no live GitHub or network URL.
//!
//! The fixture HTTP server stands in for the GitHub API and release asset
//! downloads through the loopback-only transport. A rustc-compiled fixture
//! engine is the actual executable probed by `stage_engine_update`.

mod support;

use semver::Version;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use support::{FixtureResponse, FixtureServer, routed_client};
use update::{
    ActiveEngineStatus, AppAvailability, AppRelease, AppUpdateBackend, AppUpdateContext,
    AppUpdateProgress, ArchiveFormat, CancelToken, DataMigration, EngineAvailability, EngineFile,
    EngineIdentity, EngineRelease, EngineSource, EngineUpdateContext, PortableBackend,
    ProcessSpawner, StorageProbe, UpdateError, UpdateManifest, UpdateProgress, UpdateState,
    compute_availability, detect_installation, pending_migrations_path, run_check,
    stage_engine_update,
};

const INSTALLED_VERSION: &str = "0.51.0";
const TARGET_VERSION: &str = "0.52.0";
const ENGINE_VERSION: &str = "CrispASR 2.0";
const ENGINE_MIGRATION: &str = "Update engine cache";
const APP_MIGRATION: &str = "Update settings layout";

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sha(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn platform() -> &'static str {
    local_asr::engine::current_platform()
}

fn archive_format() -> ArchiveFormat {
    if platform() == "windows-x64" {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    }
}

fn exe_suffix() -> String {
    std::env::consts::EXE_SUFFIX.to_string()
}

fn compile_fixture_engine(root: &Path, version_line: &str) -> Vec<u8> {
    let source = format!(
        r#"
fn main() {{
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--version") {{
        println!("{version_line}");
        return;
    }}
    std::process::exit(2);
}}
"#
    );
    let source_path = root.join("fixture-release-engine.rs");
    fs::write(&source_path, source).unwrap();
    let executable = root.join(format!("fixture-release-engine{}", exe_suffix()));
    let output = Command::new("rustc")
        .args(["--edition=2024", "-C", "debuginfo=0"])
        .arg(&source_path)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture engine compilation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read(executable).unwrap()
}

fn write_zip(path: &Path, root: &str, entries: &[(String, Vec<u8>, Option<u32>)]) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    for (rel, data, mode) in entries {
        let mut options =
            zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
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

fn write_archive(path: &Path, root: &str, entries: &[(String, Vec<u8>, Option<u32>)]) {
    if platform() == "windows-x64" {
        write_zip(path, root, entries);
    } else {
        write_tar_gz(path, root, entries);
    }
}

fn app_layout() -> (&'static str, &'static str, &'static str) {
    match platform() {
        "windows-x64" => ("utterlane.exe", "utterlane-updater.exe", "engine.json"),
        "linux-x64" => ("utterlane", "utterlane-updater", "engine.json"),
        _ => (
            "Utterlane.app/Contents/MacOS/utterlane",
            "Utterlane.app/Contents/MacOS/utterlane-updater",
            "Utterlane.app/Contents/MacOS/engine.json",
        ),
    }
}

fn compile_engine(root: &Path) -> (EngineIdentity, Vec<u8>) {
    let crispasr_revision = "c".repeat(40);
    let ggml_revision = "d".repeat(40);
    let engine_id = update::derive_engine_id(&crispasr_revision, &ggml_revision).unwrap();
    let executable = compile_fixture_engine(root, ENGINE_VERSION);
    let relative = format!("crispasr/crispasr{}", exe_suffix());
    let identity = EngineIdentity {
        schema: 1,
        engine_id,
        version: ENGINE_VERSION.into(),
        crispasr_revision,
        ggml_revision,
        platform: platform().into(),
        min_app_version: INSTALLED_VERSION.into(),
        files: vec![EngineFile {
            path: relative,
            bytes: executable.len() as u64,
            sha256: sha256(&executable),
            mode: if platform() == "windows-x64" {
                None
            } else {
                Some(0o755)
            },
        }],
    };
    (identity, executable)
}

fn build_engine_archive(root: &Path, identity: &EngineIdentity, executable: &[u8]) -> Vec<u8> {
    let archive_path = root.join("fixture-engine-archive");
    let root_name = format!(
        "Utterlane-CrispASR-{}-{}",
        identity.engine_id,
        platform()
    );
    let file = &identity.files[0];
    let mode = file.mode;
    let entries = vec![
        (
            "engine.json".to_string(),
            serde_json::to_vec_pretty(identity).unwrap(),
            if platform() == "windows-x64" {
                None
            } else {
                Some(0o644)
            },
        ),
        (file.path.clone(), executable.to_vec(), mode),
    ];
    write_archive(&archive_path, &root_name, &entries);
    fs::read(archive_path).unwrap()
}

struct AppFixture {
    archive_bytes: Vec<u8>,
    install_root: PathBuf,
    executable: PathBuf,
    app_data: PathBuf,
    old_files: BTreeMap<PathBuf, Vec<u8>>,
}

fn app_fixture(root: &Path) -> AppFixture {
    let base = root.join("app").canonicalize().unwrap_or_else(|_| {
        fs::create_dir_all(root.join("app")).unwrap();
        root.join("app").canonicalize().unwrap()
    });
    let app_data = base.join("app-data");
    fs::create_dir_all(&app_data).unwrap();
    let install_root = base.join(format!(
        "Utterlane-Desktop-{INSTALLED_VERSION}-{}",
        platform()
    ));
    let (exe_rel, helper_rel, engine_rel) = app_layout();
    for rel in [exe_rel, helper_rel, engine_rel] {
        let path = install_root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("old-{rel}")).unwrap();
    }
    fs::write(install_root.join("manifest.json"), br#"{"schema":1,"old":true}"#).unwrap();
    let executable = install_root.join(exe_rel);
    let mut old_files = BTreeMap::new();
    let mut stack = vec![install_root.clone()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                old_files.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }

    let mut entries: Vec<(String, Vec<u8>, Option<u32>)> = Vec::new();
    let add = |entries: &mut Vec<(String, Vec<u8>, Option<u32>)>, rel: &str, data: Vec<u8>, exec: bool| {
        let mode = if platform() == "windows-x64" {
            None
        } else if exec {
            Some(0o755)
        } else {
            Some(0o644)
        };
        entries.push((rel.to_string(), data, mode));
    };
    add(&mut entries, exe_rel, b"new application fixture".to_vec(), true);
    add(&mut entries, helper_rel, b"new updater fixture".to_vec(), true);
    add(&mut entries, engine_rel, b"new engine identity fixture".to_vec(), false);
    let manifest_files: Vec<_> = entries
        .iter()
        .map(|(rel, data, mode)| {
            if platform() == "windows-x64" {
                serde_json::json!({"path": rel, "bytes": data.len() as u64, "sha256": sha256(data)})
            } else {
                serde_json::json!({"path": rel, "bytes": data.len() as u64, "sha256": sha256(data), "mode": mode.unwrap()})
            }
        })
        .collect();
    let manifest = if platform() == "windows-x64" {
        serde_json::json!({
            "schema": 1, "version": TARGET_VERSION, "platform": platform(), "files": manifest_files
        })
    } else {
        let files: BTreeMap<_, _> = entries
            .iter()
            .map(|(rel, data, mode)| {
                (rel.clone(), serde_json::json!({
                    "mode": mode.unwrap(), "bytes": data.len() as u64, "sha256": sha256(data)
                }))
            })
            .collect();
        serde_json::json!({
            "schema": 1, "version": TARGET_VERSION, "platform": platform(), "files": files
        })
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    entries.push((
        "manifest.json".into(),
        manifest_bytes,
        if platform() == "windows-x64" { None } else { Some(0o644) },
    ));
    let archive_path = base.join("fixture-app-archive");
    let root_name = format!("Utterlane-Desktop-{TARGET_VERSION}-{}", platform());
    write_archive(&archive_path, &root_name, &entries);
    AppFixture {
        archive_bytes: fs::read(archive_path).unwrap(),
        install_root,
        executable,
        app_data,
        old_files,
    }
}

fn fixture_manifest(
    _app_name: &str,
    app_bytes: &[u8],
    engine_identity: &EngineIdentity,
    engine_name: &str,
    engine_bytes: &[u8],
) -> UpdateManifest {
    let app_migrations = vec![DataMigration {
        id: "settings-v2".into(),
        summary: APP_MIGRATION.into(),
    }];
    let engine_migrations = vec![DataMigration {
        id: "engine-cache-v2".into(),
        summary: ENGINE_MIGRATION.into(),
    }];
    let mut manifest = UpdateManifest {
        schema: 1,
        version: TARGET_VERSION.into(),
        tag: format!("v{TARGET_VERSION}"),
        release_url: update::canonical_release_url(TARGET_VERSION),
        platforms: Default::default(),
        engines: Default::default(),
    };
    for entry_platform in update::PLATFORMS {
        let entry_format = if entry_platform == "windows-x64" {
            ArchiveFormat::Zip
        } else {
            ArchiveFormat::TarGz
        };
        let current = entry_platform == platform();
        manifest.platforms.insert(
            entry_platform.into(),
            AppRelease {
                asset: update::app_asset_name(TARGET_VERSION, entry_platform, entry_format),
                bytes: if current { app_bytes.len() as u64 } else { 10 },
                sha256: if current {
                    sha256(app_bytes)
                } else {
                    sha('1')
                },
                format: entry_format,
                installer: None,
                data_migrations: app_migrations.clone(),
            },
        );
        manifest.engines.insert(
            entry_platform.into(),
            EngineRelease {
                engine_id: engine_identity.engine_id.clone(),
                version: ENGINE_VERSION.into(),
                crispasr_revision: engine_identity.crispasr_revision.clone(),
                ggml_revision: engine_identity.ggml_revision.clone(),
                asset: if current {
                    engine_name.to_string()
                } else {
                    update::engine_asset_name(&engine_identity.engine_id, entry_platform, entry_format)
                },
                bytes: if current {
                    engine_bytes.len() as u64
                } else {
                    20
                },
                sha256: if current {
                    sha256(engine_bytes)
                } else {
                    sha('2')
                },
                format: entry_format,
                min_app_version: INSTALLED_VERSION.into(),
                data_migrations: engine_migrations.clone(),
            },
        );
    }
    manifest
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
    fn spawn_detached(
        &self,
        program: &Path,
        args: &[OsString],
        cwd: Option<&Path>,
    ) -> std::io::Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push((program.to_path_buf(), args.to_vec(), cwd.map(Path::to_path_buf)));
        Ok(())
    }
}

fn arg_value<'a>(args: &'a [OsString], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .and_then(|value| value.to_str())
}

fn launch_args(args: &[OsString]) -> Vec<String> {
    let mut values = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--launch-arg" {
            if let Some(value) = iter.next().and_then(|value| value.to_str()) {
                values.push(value.to_owned());
            }
        }
    }
    values
}

fn staging_dirs(parent: &Path) -> Vec<PathBuf> {
    fs::read_dir(parent)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with(".utterlane-stage-"))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn assert_old_install_unchanged(fixture: &AppFixture) {
    for (path, bytes) in &fixture.old_files {
        assert_eq!(&fs::read(path).unwrap(), bytes, "{path:?} changed");
    }
}

fn install_status(install_root: &Path, executable: &Path) -> ActiveEngineStatus {
    let old_identity = EngineIdentity {
        schema: 1,
        engine_id: update::derive_engine_id(&"1".repeat(40), &"2".repeat(40)).unwrap(),
        version: "CrispASR 1.0".into(),
        crispasr_revision: "1".repeat(40),
        ggml_revision: "2".repeat(40),
        platform: platform().into(),
        min_app_version: INSTALLED_VERSION.into(),
        files: vec![EngineFile {
            path: "crispasr/old".into(),
            bytes: 1,
            sha256: sha('0'),
            mode: None,
        }],
    };
    ActiveEngineStatus {
        source: EngineSource::Bundled,
        identity: Some(old_identity),
        root: Some(install_root.to_path_buf()),
        executable: Some(executable.to_path_buf()),
    }
}

#[test]
fn local_fixture_release_flow_checks_stages_prepares_activates_and_cleans_up() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let (engine_identity, engine_executable) = compile_engine(&base);
    let engine_bytes = build_engine_archive(&base, &engine_identity, &engine_executable);
    let engine_name = update::engine_asset_name(
        &engine_identity.engine_id,
        platform(),
        archive_format(),
    );
    let app = app_fixture(&base);
    let app_name = update::app_asset_name(TARGET_VERSION, platform(), archive_format());
    let manifest = fixture_manifest(
        &app_name,
        &app.archive_bytes,
        &engine_identity,
        &engine_name,
        &engine_bytes,
    );
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    let manifest_name = update::update_manifest_asset_name(TARGET_VERSION);
    let release_url = update::canonical_release_url(TARGET_VERSION);
    let asset_base = format!(
        "https://github.com/Utterlane/Utterlane-Desktop/releases/download/v{TARGET_VERSION}"
    );
    let latest_body = serde_json::json!({
        "draft": false,
        "prerelease": false,
        "tag_name": format!("v{TARGET_VERSION}"),
        "html_url": release_url,
        "assets": [
            {
                "name": manifest_name,
                "size": manifest_bytes.len(),
                "digest": format!("sha256:{}", sha256(&manifest_bytes)),
                "browser_download_url": format!("{asset_base}/{manifest_name}")
            },
            {
                "name": app_name,
                "size": app.archive_bytes.len(),
                "digest": format!("sha256:{}", sha256(&app.archive_bytes)),
                "browser_download_url": format!("{asset_base}/{app_name}")
            },
            {
                "name": engine_name,
                "size": engine_bytes.len(),
                "digest": format!("sha256:{}", sha256(&engine_bytes)),
                "browser_download_url": format!("{asset_base}/{engine_name}")
            }
        ]
    })
    .to_string();
    let manifest_for_server = manifest_name.clone();
    let app_for_server = app_name.clone();
    let engine_for_server = engine_name.clone();
    let manifest_visible = manifest_bytes.clone();
    let app_visible = app.archive_bytes.clone();
    let engine_visible = engine_bytes.clone();
    let latest_visible = latest_body.clone();
    let server = FixtureServer::new(move |request| {
        if request.target.ends_with(&manifest_for_server) {
            FixtureResponse::new(200, vec![], manifest_visible.clone())
        } else if request.target.ends_with(&app_for_server) {
            FixtureResponse::new(200, vec![], app_visible.clone())
        } else if request.target.ends_with(&engine_for_server) {
            FixtureResponse::new(200, vec![], engine_visible.clone())
        } else if request.target.ends_with("/releases/latest") {
            FixtureResponse::json(200, &latest_visible).header("etag", "\"fixture-etag\"")
        } else {
            FixtureResponse::new(404, vec![], vec![])
        }
    });
    let client = routed_client(&server, INSTALLED_VERSION);
    let installed = Version::new(0, 51, 0);
    let engine_status = install_status(&app.install_root, &app.executable);

    // Discovery: run_check -> persisted state -> independent availability.
    let mut state = UpdateState::default();
    let outcome = run_check(&client, &state, &installed, 1000);
    state.apply_check(&outcome, &installed, &engine_status);
    let latest = state.latest.clone().expect("fixture latest release was not stored");
    assert_eq!(latest.version, TARGET_VERSION);
    assert_eq!(latest.tag, format!("v{TARGET_VERSION}"));
    assert_eq!(latest.manifest.as_ref(), Some(&manifest));
    let availability = compute_availability(Some(&latest), &installed, &engine_status);
    match &availability.app {
        AppAvailability::Available {
            version,
            release_url,
            package,
        } => {
            assert_eq!(version, TARGET_VERSION);
            assert_eq!(release_url, &update::canonical_release_url(TARGET_VERSION));
            assert_eq!(package.asset, app_name);
            assert_eq!(package.bytes, app.archive_bytes.len() as u64);
            assert_eq!(package.sha256, sha256(&app.archive_bytes));
            assert_eq!(
                package.data_migrations,
                vec![DataMigration {
                    id: "settings-v2".into(),
                    summary: APP_MIGRATION.into()
                }]
            );
        }
        other => panic!("expected available app update, got {other:?}"),
    }
    match &availability.engine {
        EngineAvailability::Available { target, .. } => {
            assert_eq!(target.engine_id, engine_identity.engine_id);
            assert_eq!(target.version, ENGINE_VERSION);
            assert_eq!(target.asset, engine_name);
            assert_eq!(target.bytes, engine_bytes.len() as u64);
            assert_eq!(target.sha256, sha256(&engine_bytes));
            assert_eq!(
                target.data_migrations,
                vec![DataMigration {
                    id: "engine-cache-v2".into(),
                    summary: ENGINE_MIGRATION.into()
                }]
            );
        }
        other => panic!("expected available engine update, got {other:?}"),
    }
    let banners = state.banners(&availability);
    assert!(banners.app && banners.engine);
    let pending_notice = state
        .take_pending_notifications(&availability)
        .expect("new release should notify once");
    assert_eq!(pending_notice.app_version.as_deref(), Some(TARGET_VERSION));
    assert_eq!(pending_notice.engine_version.as_deref(), Some(ENGINE_VERSION));

    // Engine update: local fixture download through the real extractor and rustc fixture engine probe.
    let engine_context = EngineUpdateContext {
        app_data: app.app_data.clone(),
        installed_app_version: installed.clone(),
        platform: platform().into(),
        manifest: manifest.clone(),
        model: None,
    };
    let mut engine_progress = Vec::new();
    let staged_engine = stage_engine_update(
        &client,
        &engine_context,
        &mut |event| engine_progress.push(event),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(staged_engine.identity, engine_identity);
    assert!(staged_engine.root.starts_with(app.app_data.join("engines")));
    assert_eq!(engine_progress.last(), Some(&UpdateProgress::Ready));
    assert!(staged_engine.root.join(&engine_identity.files[0].path).is_file());

    // Application update: prepare stages a sibling payload, activate records the helper
    // command and writes pending migrations before the helper runs.
    let storage = Arc::new(FakeStorage::ok());
    let spawner = Arc::new(FakeSpawner::default());
    let backend = PortableBackend::with(storage.clone(), spawner.clone());
    let installation = detect_installation(&app.executable, platform());
    assert_eq!(installation.kind, update::InstallationKind::Portable);
    let app_context = AppUpdateContext {
        app_data: app.app_data.clone(),
        current_exe: app.executable.clone(),
        launch_args: vec![
            "--fixture-arg".into(),
            "value with spaces".into(),
        ],
        parent_pid: 4242,
        installed_version: installed.clone(),
        target_version: Version::new(0, 52, 0),
        platform: platform().into(),
        release_url: update::canonical_release_url(TARGET_VERSION),
        manifest: manifest.clone(),
    };
    let mut app_progress = Vec::new();
    let prepared = backend
        .prepare(
            &app_context,
            &installation,
            &client,
            &mut |event| app_progress.push(event),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(prepared.backend(), "portable");
    assert_eq!(prepared.from_version(), INSTALLED_VERSION);
    assert_eq!(prepared.to_version(), TARGET_VERSION);
    assert_eq!(app_progress.last(), Some(&AppUpdateProgress::Ready));
    let staging = staging_dirs(app.install_root.parent().unwrap());
    assert_eq!(staging.len(), 1);
    assert_old_install_unchanged(&app);

    backend.activate(&prepared, &app_context).unwrap();
    let pending = pending_migrations_path(&app.app_data);
    let pending_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&pending).unwrap()).unwrap();
    assert_eq!(pending_json["schema"], 1);
    assert_eq!(pending_json["from_version"], INSTALLED_VERSION);
    assert_eq!(pending_json["to_version"], TARGET_VERSION);
    assert_eq!(
        pending_json["app"],
        serde_json::json!([{"id": "settings-v2", "summary": APP_MIGRATION}])
    );
    assert_eq!(pending_json["engine"], serde_json::json!([]));

    let calls = spawner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "activate should record one helper command");
    let (program, args, cwd) = &calls[0];
    assert!(cwd.is_none());
    assert!(program.starts_with(app.app_data.join("updates").join("runner")));
    assert_ne!(program, &installation.helper.clone().unwrap());
    let helper_source = installation.helper.as_ref().unwrap();
    assert_eq!(fs::read(program).unwrap(), fs::read(helper_source).unwrap());
    assert_eq!(arg_value(args, "--install-root"), Some(app.install_root.to_str().unwrap()));
    assert_eq!(arg_value(args, "--executable-rel"), Some(app_layout().0));
    assert_eq!(arg_value(args, "--from-version"), Some(INSTALLED_VERSION));
    assert_eq!(arg_value(args, "--to-version"), Some(TARGET_VERSION));
    let staged_root = PathBuf::from(arg_value(args, "--staged-root").unwrap());
    assert!(staged_root.is_dir());
    assert!(staged_root.starts_with(app.install_root.parent().unwrap()));
    assert_eq!(arg_value(args, "--result"), Some(app.app_data.join("updates").join("result.json").to_str().unwrap()));
    let handshake = PathBuf::from(arg_value(args, "--handshake").unwrap());
    assert!(handshake.starts_with(app.app_data.join("updates")));
    assert_eq!(
        launch_args(args),
        vec!["--fixture-arg".to_string(), "value with spaces".to_string()]
    );
    assert_old_install_unchanged(&app);

    // Dropping the prepared app removes its staging payload; dropping the staged engine
    // removes its staging directory; no download directory or partial staging remains.
    drop(prepared);
    assert!(staging_dirs(app.install_root.parent().unwrap()).is_empty());
    drop(staged_engine);
    let engine_staging = fs::read_dir(app.app_data.join("engines"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with(".staging-"))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(engine_staging.is_empty(), "engine staging left behind: {engine_staging:?}");
    assert_old_install_unchanged(&app);

    // All HTTP traffic reached the local fixture server with the declared User-Agent;
    // the loopback transport cannot contact a live release URL.
    let requests = server.requests();
    assert!(!requests.is_empty());
    for request in &requests {
        let host = request.header("host").unwrap_or_default();
        assert!(host.starts_with("127.0.0.1:"), "unexpected request host {host}");
        assert_eq!(
            request.header("user-agent"),
            Some(format!("Utterlane-Desktop/{INSTALLED_VERSION}").as_str())
        );
        assert!(request.target.starts_with('/'));
    }
    for asset in [&manifest_name, &app_name, &engine_name] {
        assert!(
            requests.iter().any(|request| request.target.ends_with(asset.as_str())),
            "fixture asset was not requested: {asset}"
        );
    }
}

#[test]
fn cancelled_fixture_flow_leaves_no_staging_or_pending_migrations() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let (engine_identity, engine_executable) = compile_engine(&base);
    let engine_bytes = build_engine_archive(&base, &engine_identity, &engine_executable);
    let engine_name = update::engine_asset_name(
        &engine_identity.engine_id,
        platform(),
        archive_format(),
    );
    let app = app_fixture(&base);
    let app_name = update::app_asset_name(TARGET_VERSION, platform(), archive_format());
    let manifest = fixture_manifest(
        &app_name,
        &app.archive_bytes,
        &engine_identity,
        &engine_name,
        &engine_bytes,
    );
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    let manifest_name = update::update_manifest_asset_name(TARGET_VERSION);
    let latest_body = serde_json::json!({
        "draft": false,
        "prerelease": false,
        "tag_name": format!("v{TARGET_VERSION}"),
        "html_url": update::canonical_release_url(TARGET_VERSION),
        "assets": [{
            "name": manifest_name,
            "size": manifest_bytes.len(),
            "digest": format!("sha256:{}", sha256(&manifest_bytes)),
            "browser_download_url": format!("https://github.com/Utterlane/Utterlane-Desktop/releases/download/v{TARGET_VERSION}/{manifest_name}")
        }]
    })
    .to_string();
    let manifest_for_server = manifest_name.clone();
    let app_for_server = app_name.clone();
    let engine_for_server = engine_name.clone();
    let manifest_visible = manifest_bytes.clone();
    let app_visible = app.archive_bytes.clone();
    let engine_visible = engine_bytes.clone();
    let latest_visible = latest_body;
    let server = FixtureServer::new(move |request| {
        if request.target.ends_with(&manifest_for_server) {
            FixtureResponse::new(200, vec![], manifest_visible.clone())
        } else if request.target.ends_with(&app_for_server) {
            FixtureResponse::new(200, vec![], app_visible.clone())
        } else if request.target.ends_with(&engine_for_server) {
            FixtureResponse::new(200, vec![], engine_visible.clone())
        } else if request.target.ends_with("/releases/latest") {
            FixtureResponse::json(200, &latest_visible)
        } else {
            FixtureResponse::new(404, vec![], vec![])
        }
    });
    let client = routed_client(&server, INSTALLED_VERSION);
    let token = CancelToken::new();
    token.cancel();
    let engine_context = EngineUpdateContext {
        app_data: app.app_data.clone(),
        installed_app_version: Version::new(0, 51, 0),
        platform: platform().into(),
        manifest: manifest.clone(),
        model: None,
    };
    let err = stage_engine_update(&client, &engine_context, &mut |_| {}, &token).unwrap_err();
    assert!(matches!(err, UpdateError::Cancelled), "{err:?}");
    assert!(!app.app_data.join("updates").exists());
    assert!(!app.app_data.join("engines").exists());

    let storage = Arc::new(FakeStorage::ok());
    let spawner = Arc::new(FakeSpawner::default());
    let backend = PortableBackend::with(storage, spawner.clone());
    let installation = detect_installation(&app.executable, platform());
    let app_context = AppUpdateContext {
        app_data: app.app_data.clone(),
        current_exe: app.executable.clone(),
        launch_args: vec!["--fixture".into()],
        parent_pid: 4243,
        installed_version: Version::new(0, 51, 0),
        target_version: Version::new(0, 52, 0),
        platform: platform().into(),
        release_url: update::canonical_release_url(TARGET_VERSION),
        manifest: manifest.clone(),
    };
    let err = backend
        .prepare(
            &app_context,
            &installation,
            &client,
            &mut |_| {},
            &token,
        )
        .unwrap_err();
    assert!(matches!(err, UpdateError::Cancelled), "{err:?}");
    assert!(staging_dirs(app.install_root.parent().unwrap()).is_empty());
    assert_old_install_unchanged(&app);
    assert!(spawner.calls.lock().unwrap().is_empty());
    assert!(!pending_migrations_path(&app.app_data).exists());
    assert!(!app.app_data.join("updates").exists());
    assert!(!app.app_data.join("engines").exists());
    let requests = server.requests();
    assert!(requests.iter().all(|request| request.target.starts_with('/')));
}
