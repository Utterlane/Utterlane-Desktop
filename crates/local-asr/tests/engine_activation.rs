use local_asr::engine::{
    ActiveEnginePointer, EngineFile, EngineIdentity, EngineSource, ManagedEngines,
    begin_engine_switch, derive_engine_id, probe_engine_executable, resolve_engine,
};
use local_asr::{AsrError, Cancellation, CpuFeatures, CrispAsr};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};

static GATE_TEST: Mutex<()> = Mutex::new(());

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn engine_exe_name() -> String {
    format!("crispasr{}", std::env::consts::EXE_SUFFIX)
}

fn write_engine(root: &Path, revision: char, version: &str) -> EngineIdentity {
    let crispasr = std::iter::repeat_n(revision, 40).collect::<String>();
    let ggml = std::iter::repeat_n('f', 40).collect::<String>();
    let id = derive_engine_id(&crispasr, &ggml).unwrap();
    fs::create_dir_all(root.join("crispasr")).unwrap();
    let data = format!("engine-{revision}").into_bytes();
    let rel = format!("crispasr/{}", engine_exe_name());
    fs::write(root.join(&rel), &data).unwrap();
    let identity = EngineIdentity {
        schema: 1,
        engine_id: id,
        version: version.to_string(),
        crispasr_revision: crispasr,
        ggml_revision: ggml,
        platform: local_asr::engine::current_platform().into(),
        min_app_version: "0.51.0".into(),
        files: vec![EngineFile {
            path: rel,
            bytes: data.len() as u64,
            sha256: sha256(&data),
            mode: None,
        }],
    };
    fs::write(
        root.join("engine.json"),
        serde_json::to_vec_pretty(&identity).unwrap(),
    )
    .unwrap();
    identity
}

fn staged_engine(store: &ManagedEngines, revision: char) -> (PathBuf, EngineIdentity) {
    let root = store.root().join(format!(".staging-{revision}"));
    fs::create_dir_all(&root).unwrap();
    let identity = write_engine(&root, revision, "CrispASR 1.0");
    (root, identity)
}

#[test]
fn install_swaps_pointer_atomically_retains_previous_and_cleans_only_unreferenced_engines() {
    let dir = tempfile::tempdir().unwrap();
    let engines = dir.path().join("engines");
    fs::create_dir(&engines).unwrap();
    let store = ManagedEngines::at(&engines);
    let (a_root, a_identity) = staged_engine(&store, 'a');
    let p1 = store.install(&a_root, &a_identity).unwrap();
    assert_eq!(p1.previous_directory, None);
    assert_eq!(p1.engine_id, a_identity.engine_id);
    assert_eq!(p1.directory, a_identity.engine_id);
    assert!(engines.join(&a_identity.engine_id).is_dir());
    assert!(engines.join("active.json").is_file());
    assert_eq!(store.active().unwrap().identity, a_identity);
    let p1_digest = p1.manifest_digest.clone();

    let (b_root, b_identity) = staged_engine(&store, 'b');
    let p2 = store.install(&b_root, &b_identity).unwrap();
    assert_eq!(p2.previous_directory.as_deref(), Some(a_identity.engine_id.as_str()));
    assert_eq!(p1_digest.len(), 64);
    assert!(engines.join(&a_identity.engine_id).join("engine.json").is_file());

    let (c_root, c_identity) = staged_engine(&store, 'c');
    let _p3 = store.install(&c_root, &c_identity).unwrap();
    // A verified but unreferenced managed directory is removed by cleanup.
    let old_rev = "d".repeat(40);
    let old_ggml = "f".repeat(40);
    let old_id = derive_engine_id(&old_rev, &old_ggml).unwrap();
    let old_dir = engines.join(&old_id);
    fs::create_dir(&old_dir).unwrap();
    let old_identity = write_engine(&old_dir, 'd', "CrispASR 0.9");
    assert_eq!(old_identity.engine_id, old_id);
    // Unknown/staging directories are preserved.
    fs::create_dir(engines.join("staging-unknown")).unwrap();
    let mut referenced = BTreeSet::new();
    referenced.insert(engines.join(&a_identity.engine_id).join("crispasr").join(engine_exe_name()));
    store.cleanup_unreferenced(&referenced).unwrap();
    assert!(engines.join(&a_identity.engine_id).is_dir());
    assert!(engines.join(&b_identity.engine_id).is_dir());
    assert!(engines.join(&c_identity.engine_id).is_dir());
    assert!(engines.join("staging-unknown").is_dir());
    assert!(!engines.join(&old_identity.engine_id).exists());

    // Use bundled engine clears only the pointer.
    store.use_bundled().unwrap();
    assert!(!engines.join("active.json").exists());
    assert!(engines.join(&c_identity.engine_id).is_dir());
    assert!(store.active().is_none());
    let resolved = resolve_engine(
        &engines.join("missing-host"),
        None,
        Some(&engines),
        CpuFeatures::default(),
    );
    assert!(resolved.is_none());
}

#[test]
fn install_rejects_different_existing_target_and_redirected_staged_roots() {
    let dir = tempfile::tempdir().unwrap();
    let engines = dir.path().join("engines");
    fs::create_dir(&engines).unwrap();
    let store = ManagedEngines::at(&engines);
    let (a_root, a_identity) = staged_engine(&store, 'a');
    store.install(&a_root, &a_identity).unwrap();
    // Same identity is reusable without changing the active pointer unexpectedly.
    let (b_root, b_identity) = staged_engine(&store, 'b');
    let reused_root = engines.join(&b_identity.engine_id);
    fs::create_dir(&reused_root).unwrap();
    let mut different = b_identity.clone();
    different.version = "CrispASR 2.0".into();
    fs::write(
        reused_root.join("engine.json"),
        serde_json::to_vec_pretty(&different).unwrap(),
    )
    .unwrap();
    assert!(
        store
            .install(&b_root, &b_identity)
            .is_err()
    );
    // Staging outside the engines root is rejected.
    let outside = tempfile::tempdir().unwrap();
    let outside_identity = write_engine(outside.path(), 'c', "CrispASR 3.0");
    assert!(store.install(outside.path(), &outside_identity).is_err());
    assert!(store.active().unwrap().identity.engine_id == a_identity.engine_id);
}

#[test]
fn install_accepts_single_verified_staging_tree_and_rejects_escaped_or_deeper_staging_paths() {
    let dir = tempfile::tempdir().unwrap();
    let engines = dir.path().join("engines");
    fs::create_dir(&engines).unwrap();
    let store = ManagedEngines::at(&engines);

    let container = engines.join(".staging-verified");
    let nested = container.join("Utterlane-CrispASR-fixture");
    fs::create_dir_all(&nested).unwrap();
    let identity = write_engine(&nested, 'e', "CrispASR 2.0");
    let pointer = store.install(&nested, &identity).unwrap();
    assert_eq!(pointer.engine_id, identity.engine_id);
    assert!(engines.join(&identity.engine_id).is_dir());
    assert!(container.is_dir(), "caller-owned staging container remains for its TempDir cleanup");
    assert!(store.active_pointer().is_ok());

    // A non-staging top-level container is rejected.
    let other = engines.join("other").join("engine");
    fs::create_dir_all(&other).unwrap();
    let other_identity = write_engine(&other, 'f', "CrispASR 2.1");
    assert!(store.install(&other, &other_identity).is_err());

    // More than one container level is rejected even with a matching identity.
    let deep = engines.join(".staging-deep").join("one").join("engine");
    fs::create_dir_all(&deep).unwrap();
    let deep_identity = write_engine(&deep, '1', "CrispASR 2.2");
    assert!(store.install(&deep, &deep_identity).is_err());

    // A symlinked staging alias that resolves outside a `.staging-*` name is rejected.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real_container = engines.join(".real-container");
        let linked_root = real_container.join("engine");
        fs::create_dir_all(&linked_root).unwrap();
        let linked_identity = write_engine(&linked_root, '2', "CrispASR 2.3");
        symlink(&real_container, engines.join(".staging-link")).unwrap();
        let via_link = engines.join(".staging-link").join("engine");
        assert!(store.install(&via_link, &linked_identity).is_err());
    }
    assert_eq!(store.active().unwrap().identity.engine_id, identity.engine_id);
}

#[test]
fn engine_switch_blocks_new_use_and_activate_publishes_after_releasing_gate() {
    let _guard = GATE_TEST.lock().unwrap_or_else(|error| error.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let engines = dir.path().join("engines");
    fs::create_dir(&engines).unwrap();
    let store = ManagedEngines::at(&engines);
    let (staged_root, identity) = staged_engine(&store, 'a');
    let mut guard = begin_engine_switch().unwrap();
    assert!(matches!(
        begin_engine_switch(),
        Err(local_asr::engine::EngineError::Busy(_))
    ));
    let dummy = dir.path().join("dummy");
    fs::write(&dummy, b"not an engine").unwrap();
    let model = dir.path().join("model.gguf");
    fs::write(&model, b"GGUF").unwrap();
    assert!(matches!(
        CrispAsr::new_with_cancellation(&dummy, &model, Cancellation::default()),
        Err(AsrError::Busy(_))
    ));
    let blocked = local_asr::speaker_stream::SpeakerStream::open(
        &dummy,
        &model,
        Cancellation::default(),
    )
    .err()
    .unwrap();
    assert!(blocked.to_string().contains("being updated"), "{blocked}");
    let busy_probe = probe_engine_executable(&dummy, None, &Cancellation::default()).unwrap_err();
    assert!(matches!(busy_probe, AsrError::Busy(_)));
    // With no resident worker, stopping is a no-op and activation publishes the pointer.
    guard.stop_resident().unwrap();
    let pointer = guard.activate(&store, &staged_root, &identity).unwrap();
    assert_eq!(pointer.engine_id, identity.engine_id);
    drop(guard);
    assert!(store.active_pointer().is_ok());
    assert!(engines.join(&identity.engine_id).is_dir());
    // New use is no longer blocked by the switch gate.
    let after = local_asr::speaker_stream::SpeakerStream::open(
        &dummy,
        &model,
        Cancellation::default(),
    )
    .err()
    .unwrap();
    assert!(!after.to_string().contains("being updated"), "{after}");
}

fn compile_fixture(root: &Path, name: &str, source: &str) -> PathBuf {
    let source_path = root.join(format!("{name}.rs"));
    fs::write(&source_path, source).unwrap();
    let exe = root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new("rustc")
        .args(["--edition=2024", "-C", "debuginfo=0"])
        .arg(&source_path)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "rustc failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    exe
}

#[test]
fn probe_engine_executable_checks_version_dry_run_failures_and_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let good_source = r#"
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--version") {
        println!("  CrispASR   1.2.3  ");
        return;
    }
    if args.iter().any(|arg| arg == "--dry-run-resolve") {
        let model = args.last().unwrap();
        eprintln!("backend: parakeet");
        eprintln!("status: cached/local");
        eprintln!("path: {model}");
        return;
    }
    std::process::exit(2);
}
"#;
    let good = compile_fixture(dir.path(), "good-engine", good_source);
    let version = probe_engine_executable(&good, None, &Cancellation::default()).unwrap();
    assert_eq!(version, "CrispASR 1.2.3");
    let build_info = compile_fixture(
        dir.path(),
        "build-info-engine",
        r#"
fn main() {
    print!("=== build info ===\r\n  version       : 0.8.61\r\n  git sha       : c6f65f11\r\n  git date      : 2026-12-19T08:27:47+02:00\r\n  git subject   : cohere_v2-_parallelize_native_batches_for_one_CPU_recording_with_-p_.no.710.\r\n  build date    : 2026-12-21T01:03:48Z\r\n  build type    : Release\r\n  compiler      : msvc 1952\r\n  os            : windows\r\n  arch          : x86_64\r\n  ggml backends : cpu\r\n\r\n");
}
"#,
    );
    assert_eq!(
        probe_engine_executable(&build_info, None, &Cancellation::default()).unwrap(),
        "CrispASR 0.8.61"
    );
    let truncated = compile_fixture(
        dir.path(),
        "truncated-build-info-engine",
        r#"
fn main() {
    print!("=== build info ===\r\n  version       : 0.8.61\r\n");
}
"#,
    );
    assert!(matches!(
        probe_engine_executable(&truncated, None, &Cancellation::default()),
        Err(AsrError::InvalidOutput(_))
    ));
    let model = dir.path().join("model.gguf");
    fs::write(&model, b"GGUF").unwrap();
    assert_eq!(
        probe_engine_executable(&good, Some(&model), &Cancellation::default()).unwrap(),
        "CrispASR 1.2.3"
    );
    // A missing model does not invoke the compatibility probe.
    assert_eq!(
        probe_engine_executable(
            &good,
            Some(&dir.path().join("missing.gguf")),
            &Cancellation::default()
        )
        .unwrap(),
        "CrispASR 1.2.3"
    );

    let failing = compile_fixture(
        dir.path(),
        "failing-engine",
        "fn main() { eprintln!(\"broken engine\"); std::process::exit(3); }",
    );
    assert!(matches!(
        probe_engine_executable(&failing, None, &Cancellation::default()),
        Err(AsrError::Engine { .. })
    ));
    let garbage = compile_fixture(
        dir.path(),
        "garbage-engine",
        "fn main() { print!(\"a\\tb\"); }",
    );
    assert!(matches!(
        probe_engine_executable(&garbage, None, &Cancellation::default()),
        Err(AsrError::InvalidOutput(_))
    ));
    let empty = compile_fixture(dir.path(), "empty-engine", "fn main() {}");
    assert!(matches!(
        probe_engine_executable(&empty, None, &Cancellation::default()),
        Err(AsrError::InvalidOutput(_))
    ));
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(probe_engine_executable(&good, None, &cancel).is_err());
    let _ = AsrError::Busy("busy");
    let _ = ActiveEnginePointer {
        schema: 1,
        engine_id: String::new(),
        directory: String::new(),
        manifest_digest: String::new(),
        previous_directory: None,
    };
    let _ = EngineSource::Bundled;
}
