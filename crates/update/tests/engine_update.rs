mod support;

use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::Command,
};
use support::{FixtureResponse, FixtureServer, routed_client};
use update::{
    ArchiveFormat, BackendFallback, CancelToken, DataMigration, EngineFile, EngineIdentity,
    EngineRelease, EngineUpdateContext, Extractor, UpdateError, UpdateManifest, UpdateProgress,
    stage_engine_update,
};

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sha(byte: char) -> String {
    std::iter::repeat_n(byte, 64).collect()
}

fn engine_exe_name() -> String {
    format!("crispasr{}", std::env::consts::EXE_SUFFIX)
}

fn compile_fixture_engine(root: &Path, version_output: &str) -> Vec<u8> {
    let output_literal = format!("{version_output:?}");
    let source = format!(
        r#"
fn main() {{
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--version") {{
        print!("{{}}", {output_literal});
        return;
    }}
    if let Some(position) = args.iter().position(|arg| arg == "--model") {{
        let model = args.get(position + 1).map(String::as_str).unwrap_or("");
        eprintln!("backend: parakeet");
        eprintln!("status: cached/local");
        eprintln!("path: {{model}}");
        return;
    }}
    std::process::exit(2);
}}
"#
    );
    let source_path = root.join("fixture-engine.rs");
    fs::write(&source_path, source).unwrap();
    let executable = root.join(format!("fixture-engine{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new("rustc")
        .args(["--edition=2024", "-C", "debuginfo=0"])
        .arg(&source_path)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture compilation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read(executable).unwrap()
}

struct EngineFixture {
    identity: EngineIdentity,
    archive_name: String,
    archive_bytes: Vec<u8>,
    manifest: UpdateManifest,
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
    let mut encoder =
        flate2::write::GzEncoder::new(fs::File::create(path).unwrap(), flate2::Compression::default());
    encoder.write_all(&tar_bytes).unwrap();
    encoder.finish().unwrap();
}

fn build_fixture(
    root: &Path,
    version: &str,
    archive_identity_version: &str,
    probe_version_line: &str,
    extra_entry: Option<(&str, Vec<u8>)>,
    _manifest_version_override: Option<&str>,
) -> EngineFixture {
    let platform = local_asr::engine::current_platform();
    let crispasr_revision = "c".repeat(40);
    let ggml_revision = "d".repeat(40);
    let engine_id = local_asr::engine::derive_engine_id(&crispasr_revision, &ggml_revision).unwrap();
    let exe_rel = format!("crispasr/{}", engine_exe_name());
    let exe_bytes = compile_fixture_engine(root, probe_version_line);
    let identity = EngineIdentity {
        schema: 1,
        engine_id: engine_id.clone(),
        version: archive_identity_version.to_string(),
        crispasr_revision: crispasr_revision.clone(),
        ggml_revision: ggml_revision.clone(),
        platform: platform.to_string(),
        min_app_version: "0.51.0".into(),
        files: vec![EngineFile {
            path: exe_rel.clone(),
            bytes: exe_bytes.len() as u64,
            sha256: sha256(&exe_bytes),
            mode: if platform == "windows-x64" { None } else { Some(0o755) },
        }],
    };
    let identity_bytes = serde_json::to_vec_pretty(&identity).unwrap();
    let format = if platform == "windows-x64" {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    };
    let asset = update::engine_asset_name(&engine_id, platform, format);
    let archive_root = format!("Utterlane-CrispASR-{engine_id}-{platform}");
    let mut entries = vec![
        (
            "engine.json".to_string(),
            identity_bytes,
            if platform == "windows-x64" { None } else { Some(0o644) },
        ),
        (
            exe_rel,
            exe_bytes,
            if platform == "windows-x64" { None } else { Some(0o755) },
        ),
    ];
    if let Some((name, data)) = extra_entry {
        entries.push((name.to_string(), data, None));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let archive_path = root.join("fixture-engine-archive");
    match format {
        ArchiveFormat::Zip => write_zip(&archive_path, &archive_root, &entries),
        ArchiveFormat::TarGz => write_tar_gz(&archive_path, &archive_root, &entries),
    }
    let archive_bytes = fs::read(&archive_path).unwrap();
    let asset_bytes = archive_bytes.len() as u64;
    let asset_sha = sha256(&archive_bytes);
    let manifest_version = "0.52.0";
    let mut manifest = UpdateManifest {
        schema: 1,
        version: manifest_version.to_string(),
        tag: format!("v{manifest_version}"),
        release_url: update::canonical_release_url(manifest_version),
        platforms: Default::default(),
        engines: Default::default(),
    };
    for platform_name in update::PLATFORMS {
        let platform_format = if platform_name == "windows-x64" {
            ArchiveFormat::Zip
        } else {
            ArchiveFormat::TarGz
        };
        manifest.platforms.insert(
            platform_name.to_string(),
            update::AppRelease {
                asset: update::app_asset_name(manifest_version, platform_name, platform_format),
                bytes: 100,
                sha256: sha('1'),
                format: platform_format,
                installer: None,
                data_migrations: vec![],
            },
        );
        manifest.engines.insert(
            platform_name.to_string(),
            EngineRelease {
                engine_id: engine_id.clone(),
                version: version.to_string(),
                crispasr_revision: crispasr_revision.clone(),
                ggml_revision: ggml_revision.clone(),
                asset: update::engine_asset_name(&engine_id, platform_name, platform_format),
                bytes: if platform_name == platform { asset_bytes } else { 10 },
                sha256: if platform_name == platform {
                    asset_sha.clone()
                } else {
                    sha('2')
                },
                format: platform_format,
                min_app_version: "0.51.0".into(),
                data_migrations: vec![DataMigration {
                    id: "settings-v2".into(),
                    summary: "Update settings layout".into(),
                }],
            },
        );
    }
    EngineFixture {
        identity,
        archive_name: asset,
        archive_bytes,
        manifest,
    }
}

fn context(root: &Path, fixture: &EngineFixture) -> EngineUpdateContext {
    EngineUpdateContext {
        app_data: root.to_path_buf(),
        installed_app_version: semver::Version::new(0, 51, 0),
        platform: local_asr::engine::current_platform().into(),
        manifest: fixture.manifest.clone(),
        model: None,
    }
}

fn archive_server(fixture: &EngineFixture) -> FixtureServer {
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

fn assert_clean(root: &Path, had_engines: bool) {
    assert!(!root.join("updates").exists(), "download directory left behind");
    if had_engines {
        let entries: Vec<_> = fs::read_dir(root.join("engines"))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            entries.iter().all(|name| !name.starts_with(".staging-")),
            "staging left behind: {entries:?}"
        );
    }
}

fn existing_engine_store(root: &Path) -> (PathBuf, Vec<u8>) {
    let engines = root.join("engines");
    fs::create_dir_all(&engines).unwrap();
    let active = engines.join("active.json");
    let bytes = b"existing-pointer".to_vec();
    fs::write(&active, &bytes).unwrap();
    fs::write(engines.join("sentinel.txt"), b"sentinel").unwrap();
    (active, bytes)
}

#[test]
fn engine_stage_accepts_canonical_identity_from_build_info_probe() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let build_info = "=== build info ===\r\n  version       : 0.8.61\r\n  git sha       : c6f65f11\r\n  git date      : 2026-12-19T08:27:47+02:00\r\n  git subject   : cohere_v2-_parallelize_native_batches_for_one_CPU_recording_with_-p_.no.710.\r\n  build date    : 2026-12-21T01:03:48Z\r\n  build type    : Release\r\n  compiler      : msvc 1952\r\n  os            : windows\r\n  arch          : x86_64\r\n  ggml backends : cpu\r\n\r\n";
    let fixture = build_fixture(
        root,
        "CrispASR 0.8.61",
        "CrispASR 0.8.61",
        build_info,
        None,
        None,
    );
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let staged = stage_engine_update(
        &client,
        &context(root, &fixture),
        &mut |_| {},
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(staged.identity.version, "CrispASR 0.8.61");
    drop(staged);
    assert_clean(root, true);
}

#[test]
fn engine_stage_rejects_malformed_build_info_probe_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let truncated = "=== build info ===\r\n  version       : 0.8.61\r\n";
    let fixture = build_fixture(
        root,
        "CrispASR 0.8.61",
        "CrispASR 0.8.61",
        truncated,
        None,
        None,
    );
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let error = stage_engine_update(
        &client,
        &context(root, &fixture),
        &mut |_| {},
        &CancelToken::new(),
    )
    .unwrap_err();
    assert!(matches!(error, UpdateError::Verification(_)), "{error:?}");
    assert_clean(root, true);
}

#[test]
fn engine_stage_downloads_verifies_extracts_probes_and_cleans_partial_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 1.2.3", None, None);
    let (active, active_bytes) = existing_engine_store(root);
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let model = root.join("configured.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let mut context = context(root, &fixture);
    context.model = Some(model.clone());
    let mut progress = Vec::new();
    let staged = stage_engine_update(
        &client,
        &context,
        &mut |event| progress.push(event),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(staged.identity, fixture.identity);
    assert!(staged.root.starts_with(root.join("engines")));
    assert_eq!(fs::read(&active).unwrap(), active_bytes);
    assert!(root.join("engines/sentinel.txt").is_file());
    assert!(!root.join("engines/active.json").is_symlink());
    assert!(!root.join("engines/active.json").metadata().unwrap().is_dir());
    assert_eq!(fs::read(&active).unwrap(), b"existing-pointer");
    let parent = staged.root.parent().unwrap().to_path_buf();
    assert!(
        parent
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".staging-")
    );
    // Sequence markers occur in order and download progress is monotonic.
    let kinds: Vec<_> = progress
        .iter()
        .map(|event| match event {
            UpdateProgress::Downloading { .. } => 0,
            UpdateProgress::Verifying => 1,
            UpdateProgress::Extracting => 2,
            UpdateProgress::VerifyingPayload => 3,
            UpdateProgress::Probing => 4,
            UpdateProgress::Ready => 5,
        })
        .collect();
    for kind in 0..=5 {
        assert!(kinds.contains(&kind), "missing progress stage {kind}");
    }
    assert!(kinds.windows(2).all(|pair| pair[0] <= pair[1]));
    let downloads: Vec<_> = progress
        .iter()
        .filter_map(|event| match event {
            UpdateProgress::Downloading { bytes, total } => Some((*bytes, *total)),
            _ => None,
        })
        .collect();
    assert!(downloads.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    assert_eq!(downloads.last().unwrap().0, fixture.archive_bytes.len() as u64);
    drop(staged);
    assert!(!parent.exists(), "dropping staged engine removes its staging parent");
    assert!(!root.join("updates").exists());
    assert_eq!(fs::read(&active).unwrap(), b"existing-pointer");
}

#[test]
fn engine_stage_rejects_ineligible_and_invalid_entries_before_download() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 1.2.3", None, None);
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");

    // Minimum app version newer than installed.
    let mut too_new = context(root, &fixture);
    too_new
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .min_app_version = "0.60.0".into();
    assert!(matches!(
        stage_engine_update(&client, &too_new, &mut |_| {}, &CancelToken::new()),
        Err(UpdateError::Ineligible(_))
    ));

    // Wrong host platform.
    let mut wrong_platform = context(root, &fixture);
    wrong_platform.platform = if cfg!(windows) { "linux-x64".into() } else { "windows-x64".into() };
    assert!(stage_engine_update(&client, &wrong_platform, &mut |_| {}, &CancelToken::new()).is_err());

    // Missing engine entry.
    let mut missing = context(root, &fixture);
    missing
        .manifest
        .engines
        .remove(local_asr::engine::current_platform());
    assert!(stage_engine_update(&client, &missing, &mut |_| {}, &CancelToken::new()).is_err());

    // Wrong declared format.
    let mut wrong_format = context(root, &fixture);
    let entry = wrong_format
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap();
    entry.format = if entry.format == ArchiveFormat::Zip {
        ArchiveFormat::TarGz
    } else {
        ArchiveFormat::Zip
    };
    assert!(stage_engine_update(&client, &wrong_format, &mut |_| {}, &CancelToken::new()).is_err());

    // Wrong derived engine identity.
    let mut wrong_id = context(root, &fixture);
    wrong_id
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .engine_id = "crispasr-000000000000-ggml-000000000000".into();
    assert!(stage_engine_update(&client, &wrong_id, &mut |_| {}, &CancelToken::new()).is_err());

    // Invalid migration declaration.
    let mut bad_migration = context(root, &fixture);
    bad_migration
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .data_migrations = vec![DataMigration {
        id: "Bad Id".into(),
        summary: "bad".into(),
    }];
    assert!(stage_engine_update(&client, &bad_migration, &mut |_| {}, &CancelToken::new()).is_err());

    assert!(server.requests().is_empty(), "validation must not download");
    assert_clean(root, false);
    let _ = BackendFallback::UnsupportedLayout;
}

#[test]
fn engine_stage_cleans_up_on_hash_size_archive_identity_probe_and_cancel_failures() {
    // Wrong archive hash.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 1.2.3", None, None);
    let (active, active_bytes) = existing_engine_store(root);
    fixture
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .sha256 = sha('0');
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let error = stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new())
        .unwrap_err();
    assert!(matches!(error, UpdateError::Verification(_)));
    assert!(!error.user_message().contains(root.to_string_lossy().as_ref()));
    assert_eq!(fs::read(&active).unwrap(), active_bytes);
    assert_clean(root, true);

    // Wrong declared size.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 1.2.3", None, None);
    fixture
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .bytes += 10;
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    assert!(stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new()).is_err());
    assert_clean(root, false);

    // `.gguf` inside archive refused.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixture = build_fixture(
        root,
        "CrispASR 1.2.3",
        "CrispASR 1.2.3",
        "CrispASR 1.2.3",
        Some(("crispasr/model.gguf", b"GGUF".to_vec())),
        None,
    );
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    assert!(matches!(
        stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new()),
        Err(UpdateError::Archive(_))
    ));
    assert_clean(root, false);

    // Archive identity differs from manifest.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 9.9.9", "CrispASR 1.2.3", None, None);
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let identity_error = stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new())
        .expect_err("archive identity mismatch must fail");
    assert!(matches!(identity_error, UpdateError::Verification(_)), "{identity_error:?}");
    assert_clean(root, false);

    // Probe reports a different normalized version.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 0.0.1", None, None);
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    assert!(matches!(
        stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new()),
        Err(UpdateError::Verification(_))
    ));
    assert_clean(root, false);

    // Cancellation before and during download removes its own directories.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 1.2.3", None, None);
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let mut cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &cancel),
        Err(UpdateError::Cancelled)
    ));
    assert!(server.requests().is_empty());
    assert_clean(root, false);

    let cancel = CancelToken::new();
    let cancel_signal = cancel.clone();
    let error = stage_engine_update(
        &client,
        &context(root, &fixture),
        &mut |event| {
            if let UpdateProgress::Downloading { bytes, .. } = event
                && bytes > 0
            {
                cancel_signal.cancel();
            }
        },
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(error, UpdateError::Cancelled));
    assert_clean(root, false);

    // A malformed archive that still matches the manifest hash is rejected during extraction.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 1.2.3", None, None);
    fixture.archive_bytes = b"not an archive".to_vec();
    fixture
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .bytes = fixture.archive_bytes.len() as u64;
    fixture
        .manifest
        .engines
        .get_mut(local_asr::engine::current_platform())
        .unwrap()
        .sha256 = sha256(&fixture.archive_bytes);
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    assert!(matches!(
        stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new()),
        Err(UpdateError::Archive(_))
    ));
    assert_clean(root, false);
}

#[test]
fn engine_stage_inspects_baseline_engine_root_and_keeps_active_pointer_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let fixture = build_fixture(root, "CrispASR 1.2.3", "CrispASR 1.2.3", "CrispASR 1.2.3", None, None);
    let server = archive_server(&fixture);
    let client = routed_client(&server, "0.51.0");
    let staged = stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new()).unwrap();
    assert!(staged.root.join("engine.json").is_file());
    assert!(staged.root.join("crispasr").join(engine_exe_name()).is_file());
    // A second staging creates a distinct private staging directory.
    let second = stage_engine_update(&client, &context(root, &fixture), &mut |_| {}, &CancelToken::new()).unwrap();
    assert_ne!(staged.root.parent(), second.root.parent());
    assert!(!root.join("engines/active.json").exists());
    drop(staged);
    drop(second);
    assert!(!root.join("engines/active.json").exists());
}
