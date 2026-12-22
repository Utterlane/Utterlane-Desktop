use local_asr::engine::{
    derive_engine_id, manifest_digest, normalize_version, read_identity, validate_identity,
    validate_inventory_path, verify_inventory, EngineError, EngineFile, EngineIdentity,
};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    identity: EngineIdentity,
}

fn valid_identity() -> EngineIdentity {
    EngineIdentity {
        schema: 1,
        engine_id: derive_engine_id(&"a".repeat(40), &"b".repeat(40)).unwrap(),
        version: "CrispASR 1.2.3".into(),
        crispasr_revision: "a".repeat(40),
        ggml_revision: "b".repeat(40),
        platform: local_asr::engine::current_platform().into(),
        min_app_version: "0.50.0".into(),
        files: vec![EngineFile {
            path: "crispasr/engine.bin".into(),
            bytes: 12,
            sha256: sha256(b"engine bytes"),
            mode: None,
        }],
    }
}

fn temp_engine(identity: EngineIdentity) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::create_dir_all(root.join("crispasr")).unwrap();
    fs::write(root.join("crispasr/engine.bin"), b"engine bytes").unwrap();
    fs::write(
        root.join("engine.json"),
        serde_json::to_vec(&identity).unwrap(),
    )
    .unwrap();
    Fixture {
        _dir: dir,
        root,
        identity,
    }
}

#[test]
fn engine_identity_roundtrips_and_verifies_inventory() {
    let fixture = temp_engine(valid_identity());
    let id = read_identity(&fixture.root).unwrap();
    assert_eq!(id, fixture.identity);
    assert_eq!(
        manifest_digest(&fixture.root).unwrap(),
        sha256(&fs::read(fixture.root.join("engine.json")).unwrap())
    );
    verify_inventory(&fixture.root, &id).unwrap();
    assert_eq!(
        local_asr::engine::derive_engine_id(&"a".repeat(40), &"b".repeat(40)).unwrap(),
        format!(
            "crispasr-{}-ggml-{}",
            &"a".repeat(40)[..12],
            &"b".repeat(40)[..12]
        )
    );
    assert_eq!(normalize_version("  CrispASR  1.2.3 ").unwrap(), "CrispASR 1.2.3");
    assert!(normalize_version("a\tb").is_err());
    assert_eq!(
        local_asr::engine::current_platform(),
        if cfg!(windows) {
            "windows-x64"
        } else if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
            "macos-arm64"
        } else if cfg!(target_os = "macos") {
            "macos-x64"
        } else {
            "linux-x64"
        }
    );
}

#[test]
fn engine_identity_rejects_bad_schema_paths_weights_and_modified_files() {
    assert!(derive_engine_id("short", &"b".repeat(40)).is_err());
    assert!(derive_engine_id(&"z".repeat(40), &"b".repeat(40)).is_err());
    assert!(normalize_version("a\nb").is_err());
    assert!(normalize_version("   ").is_err());
    assert!(normalize_version(&"x".repeat(129)).is_err());
    for path in [
        "/abs",
        "../x",
        "crispasr/../x",
        "crispasr/C:/x",
        "crispasr/a.gguf",
        "crispasr/A.GGUF",
        "other/a",
        "crispasr",
        "crispasr//a",
        "crispasr\\a",
        "crispasr/./a",
    ] {
        assert!(validate_inventory_path(path).is_err(), "{path}");
    }
    let fixture = temp_engine(valid_identity());
    let mut bad = valid_identity();
    bad.schema = 2;
    assert!(matches!(
        validate_identity(&bad),
        Err(EngineError::Invalid(_))
    ));
    assert!(matches!(
        validate_identity(&valid_identity()),
        Ok(())
    ));
    let mut bad_engine_id = valid_identity();
    bad_engine_id.engine_id = "crispasr-000000000000-ggml-000000000000".into();
    assert!(matches!(
        validate_identity(&bad_engine_id),
        Err(EngineError::Invalid(_))
    ));
    let mut bad_platform = valid_identity();
    bad_platform.platform = "other-platform".into();
    assert!(validate_identity(&bad_platform).is_err());
    let mut bad_path = valid_identity();
    bad_path.files[0].path = "../escape".into();
    assert!(validate_identity(&bad_path).is_err());
    let mut duplicate = valid_identity();
    duplicate.files.push(duplicate.files[0].clone());
    assert!(validate_identity(&duplicate).is_err());
    let mut case_duplicate = valid_identity();
    case_duplicate.files.push(EngineFile {
        path: "CrispASR/ENGINE.BIN".into(),
        ..case_duplicate.files[0].clone()
    });
    assert!(validate_identity(&case_duplicate).is_err());
    let mut bad_hash = valid_identity();
    bad_hash.files[0].sha256 = "A".repeat(64);
    assert!(validate_identity(&bad_hash).is_err());
    let mut bad_mode = valid_identity();
    bad_mode.files[0].mode = Some(0o10000);
    assert!(validate_identity(&bad_mode).is_err());
    let mut zero_bytes = valid_identity();
    zero_bytes.files[0].bytes = 0;
    assert!(validate_identity(&zero_bytes).is_err());

    fs::write(fixture.root.join("crispasr/engine.bin"), b"changed").unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    let _ = fixture.identity;
}

#[test]
fn inventory_rejects_extra_files_directories_and_malformed_json() {
    let fixture = temp_engine(valid_identity());
    fs::write(fixture.root.join("crispasr/extra.bin"), b"extra").unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    fs::remove_file(fixture.root.join("crispasr/extra.bin")).unwrap();
    fs::create_dir(fixture.root.join("crispasr/extra-dir")).unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    fs::remove_dir(fixture.root.join("crispasr/extra-dir")).unwrap();
    fs::create_dir(fixture.root.join("extra-top")).unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    fs::remove_dir(fixture.root.join("extra-top")).unwrap();
    fs::write(fixture.root.join("crispasr/extra.gguf"), b"x").unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    fs::remove_file(fixture.root.join("crispasr/extra.gguf")).unwrap();
    verify_inventory(&fixture.root, &valid_identity()).unwrap();

    let mut with_unknown = serde_json::to_value(valid_identity()).unwrap();
    with_unknown["unknown"] = serde_json::Value::Bool(true);
    fs::write(
        fixture.root.join("engine.json"),
        serde_json::to_vec(&with_unknown).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        read_identity(&fixture.root),
        Err(EngineError::Invalid(_))
    ));
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    fs::write(fixture.root.join("engine.json"), b"not-json").unwrap();
    assert!(read_identity(&fixture.root).is_err());
    fs::remove_file(fixture.root.join("engine.json")).unwrap();
    assert!(read_identity(&fixture.root).is_err());
}

#[cfg(unix)]
#[test]
fn inventory_rejects_symlinks_and_mode_mismatch() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("engine");
    fs::create_dir_all(root.join("crispasr")).unwrap();
    fs::write(root.join("crispasr/engine.bin"), b"engine bytes").unwrap();
    fs::set_permissions(
        root.join("crispasr/engine.bin"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let mut identity = valid_identity();
    identity.files[0].mode = Some(0o755);
    fs::write(
        root.join("engine.json"),
        serde_json::to_vec(&identity).unwrap(),
    )
    .unwrap();
    verify_inventory(&root, &identity).unwrap();
    let mut wrong_mode = identity.clone();
    wrong_mode.files[0].mode = Some(0o644);
    assert!(verify_inventory(&root, &wrong_mode).is_err());

    fs::remove_file(root.join("engine.json")).unwrap();
    fs::write(dir.path().join("real-engine.json"), serde_json::to_vec(&identity).unwrap()).unwrap();
    symlink(dir.path().join("real-engine.json"), root.join("engine.json")).unwrap();
    assert!(read_identity(&root).is_err());

    let link_dir = dir.path().join("linked-engine");
    symlink(&root, &link_dir).unwrap();
    assert!(read_identity(&link_dir).is_err());

    fs::remove_file(root.join("engine.json")).unwrap();
    fs::write(root.join("engine.json"), serde_json::to_vec(&identity).unwrap()).unwrap();
    fs::rename(root.join("crispasr/engine.bin"), dir.path().join("real.bin")).unwrap();
    symlink(dir.path().join("real.bin"), root.join("crispasr/engine.bin")).unwrap();
    assert!(verify_inventory(&root, &identity).is_err());
    let _ = UnixListener::bind(dir.path().join("unused.sock")).unwrap();
}

#[test]
fn engine_id_root_rejects_escape_forms_and_links() {
    let dir = tempfile::tempdir().unwrap();
    let engines = dir.path().join("engines");
    fs::create_dir(&engines).unwrap();
    let root = local_asr::engine::engine_id_root(&engines, "engine-a").unwrap();
    assert_eq!(root, engines.join("engine-a"));
    for bad in ["", ".", "..", "../escape", "a/b", "a\\b", "C:evil", "nul\0"] {
        assert!(
            local_asr::engine::engine_id_root(&engines, bad).is_err(),
            "{bad:?}"
        );
    }
    assert!(local_asr::engine::engine_id_root(dir.path(), "missing-parent").is_ok());
    fs::create_dir(engines.join("linked-target")).unwrap();
    let target = engines.join("linked-target");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&target, engines.join("linked-engine")).unwrap();
        assert!(local_asr::engine::engine_id_root(&engines, "linked-engine").is_err());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::symlink_dir;
        if symlink_dir(&target, engines.join("linked-engine")).is_ok() {
            assert!(local_asr::engine::engine_id_root(&engines, "linked-engine").is_err());
        }
    }
    let file = engines.join("not-dir");
    fs::write(&file, b"x").unwrap();
    assert!(local_asr::engine::engine_id_root(&engines, "not-dir").is_err());
}
