use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use utterlane_desktop::migration::{
    APP_MIGRATIONS, Migration, MigrationError, MigrationNotice, MigrationWorkspace,
    commit_engine_migrations, confirm_migration_commit, migration_commit_marker_for_test,
    migration_failure_path, pending_migrations_path, read_migration_failure,
    rollback_engine_migration_batch, run_engine_migrations, run_pending_app_migrations,
    run_pending_app_migrations_awaiting_handshake, settle_unconfirmed_migration_commit,
    timestamp_now,
};

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn write_result_fixture(root: &Path, outcome: &str) {
    let updates = root.join("updates");
    fs::create_dir_all(&updates).unwrap();
    let record = serde_json::json!({
        "schema": 1,
        "outcome": outcome,
        "reason": "handshake_timeout",
        "from_version": "0.50.0",
        "to_version": "0.51.0",
    });
    fs::write(updates.join("result.json"), serde_json::to_vec(&record).unwrap()).unwrap();
}

fn write_pending(root: &Path, app: serde_json::Value) {
    write_pending_range(root, "0.50.0", "0.51.0", app);
}

fn write_pending_range(root: &Path, from_version: &str, to_version: &str, app: serde_json::Value) {
    let updates = root.join("updates");
    fs::create_dir_all(&updates).unwrap();
    let pending = serde_json::json!({
        "schema": 1,
        "from_version": from_version,
        "to_version": to_version,
        "app": app,
        "engine": [],
    });
    fs::write(
        pending_migrations_path(root),
        serde_json::to_vec_pretty(&pending).unwrap(),
    )
    .unwrap();
}

fn migration(
    id: &'static str,
    introduced_in: &'static str,
    affected: fn(&Path) -> Vec<PathBuf>,
    apply: fn(&MigrationWorkspace) -> Result<(), String>,
) -> Migration {
    Migration {
        id,
        introduced_in,
        affected,
        apply,
    }
}

fn affected_settings(_root: &Path) -> Vec<PathBuf> {
    vec![PathBuf::from("settings.json")]
}

fn apply_settings_v2(workspace: &MigrationWorkspace) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+new").as_bytes())
}

fn apply_failure(_workspace: &MigrationWorkspace) -> Result<(), String> {
    Err("boom".into())
}

fn notice(id: &str, summary: &str) -> MigrationNotice {
    MigrationNotice {
        id: id.into(),
        summary: summary.into(),
    }
}

fn apply_settings_m1(workspace: &MigrationWorkspace) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+m1").as_bytes())
}

fn apply_settings_m2(workspace: &MigrationWorkspace) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+m2").as_bytes())
}

fn apply_settings_app(workspace: &MigrationWorkspace) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+app").as_bytes())
}

#[test]
fn declared_migration_backs_up_publishes_keeps_backup_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    fs::create_dir(root.join("models")).unwrap();
    fs::write(root.join("models/custom.gguf"), b"user-model").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];
    let report = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry)
        .unwrap();
    assert_eq!(report.completed, ["settings-v2"]);
    let backup = report.backup_dir.unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(backup.join("backup.json")).unwrap()).unwrap();
    let entries = manifest["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["path"], "settings.json");
    assert_eq!(entries[0]["kind"], "file");
    assert_eq!(entries[0]["bytes"], 12);
    assert_eq!(entries[0]["sha256"], sha256(b"old-settings"));
    assert_eq!(
        fs::read(backup.join("data/settings.json")).unwrap(),
        b"old-settings"
    );
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
    assert_eq!(fs::read(root.join("models/custom.gguf")).unwrap(), b"user-model");
    assert!(backup.exists(), "backup remains after success");
    assert!(!pending_migrations_path(root).exists());
    assert_eq!(
        run_pending_app_migrations(root, "0.51.0", "20261222T120001Z", &registry)
            .unwrap()
            .completed
            .len(),
        0
    );
    assert!(APP_MIGRATIONS.is_empty());
    assert!(timestamp_now().len() >= 16);
}

#[test]
fn unknown_and_undeclared_migrations_fail_before_changing_data() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "unknown", "summary": "Not implemented"}]),
    );
    let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &[]);
    assert!(matches!(result, Err(MigrationError::UnknownMigration(_))));
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");

    write_pending(root, serde_json::json!([]));
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];
    let result =
        run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
    assert!(matches!(result, Err(MigrationError::UndeclaredMigration(_))));
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");

    write_pending(
        root,
        serde_json::json!([
            {"id": "duplicate", "summary": "One"},
            {"id": "duplicate", "summary": "Two"}
        ]),
    );
    assert!(matches!(
        run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &[]),
        Err(MigrationError::Invalid(_))
    ));
}

#[test]
fn apply_failure_keeps_original_bytes_records_failure_and_retry_is_possible() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "fails", "summary": "Failing migration"}]),
    );
    let registry = [migration("fails", "0.51.0", affected_settings, apply_failure)];
    let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
    assert!(matches!(result, Err(MigrationError::Apply { .. })));
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    let failure = read_migration_failure(root).unwrap();
    assert_eq!(failure.schema, 1);
    assert_eq!(failure.migration_id.as_deref(), Some("fails"));
    assert!(!failure.message.contains(root.to_string_lossy().as_ref()));
    assert!(migration_failure_path(root).is_file());
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "failed");
    let backups: Vec<_> = fs::read_dir(root.join("backups")).unwrap().collect();
    assert_eq!(backups.len(), 1);
    assert!(pending_migrations_path(root).is_file());
}

#[test]
fn interrupted_running_journal_restores_backup_and_requires_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"partially-migrated").unwrap();
    let backup = root.join("backups/20261222T120000Z-0.50.0");
    fs::create_dir_all(backup.join("data")).unwrap();
    fs::write(backup.join("data/settings.json"), b"old-settings").unwrap();
    fs::write(
        backup.join("backup.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "from_version": "0.50.0",
            "to_version": "0.51.0",
            "entries": [{
                "path": "settings.json", "kind": "file",
                "bytes": 12, "sha256": sha256(b"old-settings")
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::create_dir_all(root.join("migrations")).unwrap();
    fs::write(
        root.join("migrations/journal.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "entries": [{
                "id": "settings-v2", "introduced_in": "0.51.0",
                "from_version": "0.50.0", "to_version": "0.51.0",
                "status": "running",
                "backup_dir": "backups/20261222T120000Z-0.50.0",
                "created": []
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];
    let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
    assert!(matches!(result, Err(MigrationError::InterruptedRestored(_))), "{result:?}");
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    let failure = read_migration_failure(root).unwrap();
    assert!(failure.message.contains("restored"));
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "failed");
    assert!(backup.join("backup.json").is_file());
}

#[test]
fn publish_failure_restores_files_and_removes_created_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("blocked"), b"original-blocker").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "blocked", "summary": "Blocked publish"}]),
    );
    fn affected_blocked(_root: &Path) -> Vec<PathBuf> {
        vec![PathBuf::from("blocked/settings.json")]
    }
    fn apply_blocked(workspace: &MigrationWorkspace) -> Result<(), String> {
        workspace.write(Path::new("blocked/settings.json"), b"new-value")
    }
    let registry = [migration("blocked", "0.51.0", affected_blocked, apply_blocked)];
    let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
    assert!(matches!(result, Err(MigrationError::Apply { .. })));
    assert_eq!(fs::read(root.join("blocked")).unwrap(), b"original-blocker");
    assert!(!root.join("blocked/settings.json").exists());
    let failure = read_migration_failure(root).unwrap();
    assert_eq!(failure.migration_id.as_deref(), Some("blocked"));
}

#[test]
fn affected_paths_must_be_safe_and_backup_names_never_collide() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    fn bad_traversal(_root: &Path) -> Vec<PathBuf> {
        vec![PathBuf::from("../escape")]
    }
    fn bad_reserved(_root: &Path) -> Vec<PathBuf> {
        vec![PathBuf::from("backups/settings.json")]
    }
    fn apply_noop(_workspace: &MigrationWorkspace) -> Result<(), String> {
        Ok(())
    }
    for (id, affected) in [("traversal", bad_traversal as fn(&Path) -> Vec<PathBuf>), ("reserved", bad_reserved)] {
        write_pending(root, serde_json::json!([{"id": id, "summary": "Unsafe"}]));
        let registry = [migration(id, "0.51.0", affected, apply_noop)];
        let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
        assert!(result.is_err(), "{id}");
    }
    // Two migrations in one run share the timestamp but receive unique backup directories.
    write_pending(
        root,
        serde_json::json!([
            {"id": "first", "summary": "First"},
            {"id": "second", "summary": "Second"}
        ]),
    );
    let registry = [
        migration("first", "0.51.0", affected_settings, apply_settings_v2),
        migration("second", "0.51.0", affected_settings, apply_settings_v2),
    ];
    let report = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry).unwrap();
    assert_eq!(report.completed, ["first", "second"]);
    let names: Vec<_> = fs::read_dir(root.join("backups"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.contains(&"20261222T120000Z-0.50.0".to_string()));
    assert!(names.iter().any(|name| name.contains("-2")));
}

#[test]
fn old_app_waits_corrupt_pending_surfaces_and_engine_declarations_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];
    let report = run_pending_app_migrations(root, "0.50.0", "20261222T120000Z", &registry).unwrap();
    assert!(report.completed.is_empty());
    assert!(pending_migrations_path(root).is_file());
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");

    fs::write(pending_migrations_path(root), b"not-json").unwrap();
    assert!(matches!(
        run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry),
        Err(MigrationError::Invalid(_))
    ));

    // Engine declarations follow the same declared-vs-registered rule.
    let notice = [MigrationNotice {
        id: "settings-v2".into(),
        summary: "Update settings layout".into(),
    }];
    let target_registry = [migration(
        "settings-v2",
        "0.52.0",
        affected_settings,
        apply_settings_v2,
    )];
    assert!(matches!(
        run_engine_migrations(
            root,
            "0.52.0",
            &[MigrationNotice {
                id: "unknown".into(),
                summary: "Unknown".into()
            }],
            "20261222T120000Z",
            &[],
        ),
        Err(MigrationError::UnknownMigration(_))
    ));
    assert!(matches!(
        run_engine_migrations(
            root,
            "0.52.0",
            &[],
            "20261222T120000Z",
            &target_registry,
        ),
        Err(MigrationError::UndeclaredMigration(_))
    ));
    assert!(
        run_engine_migrations(root, "0.52.0", &[], "20261222T120000Z", &[])
            .unwrap()
            .completed
            .is_empty()
    );
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    let report = run_engine_migrations(
        root,
        "0.52.0",
        &notice,
        "20261222T120000Z",
        &target_registry,
    )
    .unwrap();
    assert_eq!(report.completed, ["settings-v2"]);
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
}

static RETRY_ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);
static RETRY_SABOTAGE: AtomicBool = AtomicBool::new(true);

fn affected_first_batch(_root: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("settings.json"),
        PathBuf::from("notes/new.txt"),
    ]
}

fn apply_first_batch(workspace: &MigrationWorkspace) -> Result<(), String> {
    workspace.write(Path::new("settings.json"), b"first-settings")?;
    workspace.write(Path::new("notes/new.txt"), b"created-note")
}

fn affected_next(_root: &Path) -> Vec<PathBuf> {
    vec![PathBuf::from("models/model.bin")]
}

fn apply_second_failure(_workspace: &MigrationWorkspace) -> Result<(), String> {
    Err("second migration failed".into())
}

#[test]
fn batch_failure_restores_all_completed_migrations_and_created_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    fs::create_dir(root.join("models")).unwrap();
    fs::write(root.join("models/model.bin"), b"old-model").unwrap();
    write_pending(
        root,
        serde_json::json!([
            {"id": "first", "summary": "First migration"},
            {"id": "second", "summary": "Second migration"}
        ]),
    );
    let registry = [
        migration("first", "0.51.0", affected_first_batch, apply_first_batch),
        migration("second", "0.51.0", affected_next, apply_second_failure),
    ];
    let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
    assert!(matches!(result, Err(MigrationError::Apply { ref id, .. }) if id == "second"));
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    assert_eq!(fs::read(root.join("models/model.bin")).unwrap(), b"old-model");
    assert!(!root.join("notes/new.txt").exists());
    assert!(pending_migrations_path(root).is_file());
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry["status"] == "failed"));
    assert!(entries.iter().all(|entry| entry["restore_pending"] != true));
    let backup_dirs: Vec<_> = fs::read_dir(root.join("backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(backup_dirs.len(), 2);
    assert!(backup_dirs.iter().all(|dir| dir.join("backup.json").is_file()));
}

fn affected_settings_append(ws: &MigrationWorkspace, suffix: &str) -> Result<(), String> {
    let old = ws.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    ws.write(Path::new("settings.json"), format!("{text}{suffix}").as_bytes())
}

fn apply_m51(workspace: &MigrationWorkspace) -> Result<(), String> {
    affected_settings_append(workspace, "+51")
}

fn apply_m52(workspace: &MigrationWorkspace) -> Result<(), String> {
    affected_settings_append(workspace, "+52")
}

#[test]
fn intermediate_version_migrations_apply_in_version_order_only_when_declared() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending_range(
        root,
        "0.50.0",
        "0.52.0",
        serde_json::json!([
            {"id": "m52", "summary": "Target migration"},
            {"id": "m51", "summary": "Intermediate migration"}
        ]),
    );
    let registry = [
        migration("m52", "0.52.0", affected_settings, apply_m52),
        migration("m51", "0.51.0", affected_settings, apply_m51),
    ];
    let report = run_pending_app_migrations(root, "0.52.0", "20261222T120000Z", &registry)
        .unwrap();
    assert_eq!(report.completed, ["m51", "m52"]);
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+51+52"
    );
    assert!(!pending_migrations_path(root).exists());

    // An intermediate registered migration missing from target metadata is refused.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending_range(
        root,
        "0.50.0",
        "0.52.0",
        serde_json::json!([{"id": "m52", "summary": "Target migration"}]),
    );
    let result = run_pending_app_migrations(root, "0.52.0", "20261222T120000Z", &registry);
    assert!(matches!(result, Err(MigrationError::UndeclaredMigration(_))));
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
}

fn manifest_entry(path: &str, kind: &str, bytes: u64, sha: String) -> serde_json::Value {
    serde_json::json!({
        "path": path,
        "kind": kind,
        "bytes": bytes,
        "sha256": sha,
    })
}

fn setup_running_with_backup(
    root: &Path,
    manifest_entries: serde_json::Value,
    data: &[u8],
) {
    fs::write(root.join("settings.json"), b"partially-migrated").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let backup = root.join("backups/20261222T120000Z-0.50.0");
    fs::create_dir_all(backup.join("data")).unwrap();
    fs::write(backup.join("data/settings.json"), data).unwrap();
    fs::write(
        backup.join("backup.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "from_version": "0.50.0",
            "to_version": "0.51.0",
            "entries": manifest_entries,
        }))
        .unwrap(),
    )
    .unwrap();
    fs::create_dir_all(root.join("migrations")).unwrap();
    fs::write(
        root.join("migrations/journal.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "entries": [{
                "id": "settings-v2", "introduced_in": "0.51.0",
                "from_version": "0.50.0", "to_version": "0.51.0",
                "status": "running",
                "backup_dir": "backups/20261222T120000Z-0.50.0",
                "created": []
            }]
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn tampered_truncated_and_unsafe_backups_fail_before_overwriting_originals() {
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];
    let cases: Vec<(&str, serde_json::Value, Vec<u8>)> = vec![
        (
            "declared-size-too-large",
            serde_json::json!([manifest_entry("settings.json", "file", 13, sha256(b"old-settings"))]),
            b"old-settings".to_vec(),
        ),
        (
            "truncated-bytes",
            serde_json::json!([manifest_entry("settings.json", "file", 12, sha256(b"old-settings"))]),
            b"old-setti".to_vec(),
        ),
        (
            "tampered",
            serde_json::json!([manifest_entry("settings.json", "file", 12, sha256(b"old-settings"))]),
            b"xld-settings".to_vec(),
        ),
        (
            "duplicate-path",
            serde_json::json!([
                manifest_entry("settings.json", "file", 12, sha256(b"old-settings")),
                manifest_entry("settings.json", "file", 12, sha256(b"old-settings"))
            ]),
            b"old-settings".to_vec(),
        ),
        (
            "unsafe-path",
            serde_json::json!([manifest_entry("../escape", "file", 12, sha256(b"old-settings"))]),
            b"old-settings".to_vec(),
        ),
        (
            "unknown-kind",
            serde_json::json!([manifest_entry("settings.json", "symlink", 12, sha256(b"old-settings"))]),
            b"old-settings".to_vec(),
        ),
    ];
    for (label, entries, data) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        setup_running_with_backup(root, entries, &data);
        let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
        assert!(matches!(result, Err(MigrationError::Recovery(_))), "{label}: {result:?}");
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"partially-migrated", "{label}");
        assert!(pending_migrations_path(root).is_file(), "{label}");
        let journal: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
        assert_eq!(journal["entries"][0]["status"], "failed", "{label}");
        assert_eq!(journal["entries"][0]["restore_pending"], true, "{label}");
    }
}

fn retry_affected_first(_root: &Path) -> Vec<PathBuf> {
    vec![PathBuf::from("settings.json")]
}

fn retry_apply_first(workspace: &MigrationWorkspace) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+first").as_bytes())
}

fn retry_affected_second(_root: &Path) -> Vec<PathBuf> {
    vec![PathBuf::from("models/model.bin")]
}

fn retry_apply_second(_workspace: &MigrationWorkspace) -> Result<(), String> {
    if RETRY_SABOTAGE.load(Ordering::SeqCst) {
        let root = RETRY_ROOT
            .lock()
            .unwrap()
            .clone()
            .expect("retry test root");
        let destination = root.join("settings.json");
        let _ = fs::remove_file(&destination);
        fs::create_dir(&destination).map_err(|error| error.to_string())?;
        return Err("second migration failed during restore simulation".into());
    }
    Ok(())
}

#[test]
fn failed_restore_is_recorded_and_retried_before_any_new_backup() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    fs::create_dir(root.join("models")).unwrap();
    fs::write(root.join("models/model.bin"), b"old-model").unwrap();
    *RETRY_ROOT.lock().unwrap() = Some(root.to_path_buf());
    RETRY_SABOTAGE.store(true, Ordering::SeqCst);
    write_pending(
        root,
        serde_json::json!([
            {"id": "first", "summary": "First migration"},
            {"id": "second", "summary": "Second migration"}
        ]),
    );
    let registry = [
        migration("first", "0.51.0", retry_affected_first, retry_apply_first),
        migration("second", "0.51.0", retry_affected_second, retry_apply_second),
    ];
    let result = run_pending_app_migrations(root, "0.51.0", "20261222T120000Z", &registry);
    assert!(matches!(result, Err(MigrationError::Recovery(_))), "{result:?}");
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["restore_pending"], true);
    assert_ne!(journal["entries"][1]["restore_pending"], true);
    assert!(root.join("settings.json").is_dir(), "simulated restore obstacle");
    assert!(pending_migrations_path(root).is_file());

    // Repair the simulated obstacle with the partially-migrated bytes and retry.
    fs::remove_dir(root.join("settings.json")).unwrap();
    fs::write(root.join("settings.json"), b"partially-migrated-first").unwrap();
    RETRY_SABOTAGE.store(false, Ordering::SeqCst);
    let report = run_pending_app_migrations(root, "0.51.0", "20261222T120001Z", &registry)
        .unwrap();
    assert_eq!(report.completed, ["first", "second"]);
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+first"
    );
    assert!(!pending_migrations_path(root).exists());
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_ne!(journal["entries"][0]["restore_pending"], true);
    for backup in fs::read_dir(root.join("backups")).unwrap() {
        let backup = backup.unwrap().path();
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(backup.join("backup.json")).unwrap()).unwrap();
        let has_settings = manifest["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "settings.json");
        if has_settings {
            assert_eq!(
                fs::read(backup.join("data/settings.json")).unwrap(),
                b"old-settings",
                "new backups must capture restored original bytes, not partial data"
            );
        }
    }
    *RETRY_ROOT.lock().unwrap() = None;
}

#[test]
fn engine_activation_rollback_restores_migration_data() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    let notice = [MigrationNotice {
        id: "settings-v2".into(),
        summary: "Update settings layout".into(),
    }];
    let registry = [migration(
        "settings-v2",
        "0.52.0",
        affected_settings,
        apply_settings_v2,
    )];
    run_engine_migrations(root, "0.52.0", &notice, "20261222T120000Z", &registry).unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
    rollback_engine_migration_batch(root, "0.52.0", "20261222T120000Z").unwrap();
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "failed");
    assert_ne!(journal["entries"][0]["restore_pending"], true);
}

#[test]
fn migration_commit_marker_restores_unconfirmed_update_and_clears_after_handshake() {
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let handshake = root.join("updates/handshake-test.marker");
    run_pending_app_migrations_awaiting_handshake(
        root,
        "0.51.0",
        "20261222T120000Z",
        &registry,
        &handshake,
    )
    .unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
    assert!(migration_commit_marker_for_test(root).is_file());
    assert!(!pending_migrations_path(root).exists());
    assert!(!handshake.exists());
    settle_unconfirmed_migration_commit(root).unwrap();
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    assert!(!migration_commit_marker_for_test(root).exists());
    assert!(read_migration_failure(root).unwrap().message.contains("restored"));

    // A written handshake confirms migrations and only clears the marker.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let handshake = root.join("updates/handshake-test.marker");
    run_pending_app_migrations_awaiting_handshake(
        root,
        "0.51.0",
        "20261222T120000Z",
        &registry,
        &handshake,
    )
    .unwrap();
    fs::write(&handshake, b"ready\n").unwrap();
    settle_unconfirmed_migration_commit(root).unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
    assert!(!migration_commit_marker_for_test(root).exists());

    // Direct confirmation after handshake removes the pending commit marker.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let handshake = root.join("updates/handshake-test.marker");
    run_pending_app_migrations_awaiting_handshake(
        root,
        "0.51.0",
        "20261222T120000Z",
        &registry,
        &handshake,
    )
    .unwrap();
    confirm_migration_commit(root, &handshake).unwrap();
    assert!(!migration_commit_marker_for_test(root).exists());
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
}

#[test]
fn rolled_back_result_rejects_stale_handshake_and_restores_original_data() {
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    write_pending(
        root,
        serde_json::json!([{"id": "settings-v2", "summary": "Update settings layout"}]),
    );
    let handshake = root.join("updates/handshake-stale.marker");
    run_pending_app_migrations_awaiting_handshake(
        root,
        "0.51.0",
        "20261222T120000Z",
        &registry,
        &handshake,
    )
    .unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
    // A stale marker can remain on disk, but the updater's rollback result proves
    // that the new installation never completed startup.
    fs::write(&handshake, b"ready\n").unwrap();
    write_result_fixture(root, "rolled_back");
    settle_unconfirmed_migration_commit(root).unwrap();
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    assert!(!migration_commit_marker_for_test(root).exists());
    assert!(
        read_migration_failure(root)
            .unwrap()
            .message
            .contains("restored"),
        "the unconfirmed rollback records the restored data"
    );
}

fn apply_settings_second(workspace: &MigrationWorkspace) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+second").as_bytes())
}

#[test]
fn engine_retry_adopts_completed_entry_and_restores_it_when_retry_fails() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    let first = migration(
        "settings-v2",
        "0.52.0",
        affected_settings,
        apply_settings_v2,
    );
    let notice = |id: &str, summary: &str| MigrationNotice {
        id: id.into(),
        summary: summary.into(),
    };
    run_engine_migrations(
        root,
        "0.52.0",
        &[notice("settings-v2", "Update settings layout")],
        "20261222T100000Z",
        &[first],
    )
    .unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new"
    );
    let first = migration(
        "settings-v2",
        "0.52.0",
        affected_settings,
        apply_settings_v2,
    );
    let second = migration(
        "second",
        "0.52.0",
        affected_settings,
        apply_failure,
    );
    let result = run_engine_migrations(
        root,
        "0.52.0",
        &[
            notice("settings-v2", "Update settings layout"),
            notice("second", "Second migration"),
        ],
        "20261222T100001Z",
        &[first, second],
    );
    assert!(matches!(result, Err(MigrationError::Apply { ref id, .. }) if id == "second"), "{result:?}");
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings",
        "the completed entry from the earlier attempt belongs to this rollback set"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry["status"] == "failed"));
    assert!(entries.iter().all(|entry| entry["restore_pending"] != true));
}

#[test]
fn engine_successful_retry_rolls_back_completed_entries_from_all_attempts_together() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"old-settings").unwrap();
    let notice = |id: &str, summary: &str| MigrationNotice {
        id: id.into(),
        summary: summary.into(),
    };
    run_engine_migrations(
        root,
        "0.52.0",
        &[notice("settings-v2", "Update settings layout")],
        "20261222T100000Z",
        &[migration(
            "settings-v2",
            "0.52.0",
            affected_settings,
            apply_settings_v2,
        )],
    )
    .unwrap();
    let first = migration(
        "settings-v2",
        "0.52.0",
        affected_settings,
        apply_settings_v2,
    );
    let second = migration(
        "second",
        "0.52.0",
        affected_settings,
        apply_settings_second,
    );
    let report = run_engine_migrations(
        root,
        "0.52.0",
        &[
            notice("settings-v2", "Update settings layout"),
            notice("second", "Second migration"),
        ],
        "20261222T100001Z",
        &[first, second],
    )
    .unwrap();
    assert_eq!(report.completed, ["settings-v2", "second"]);
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings+new+second"
    );
    rollback_engine_migration_batch(root, "0.52.0", "20261222T100001Z").unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"old-settings",
        "activation failure rolls back both the adopted and the new migration"
    );
}

#[test]
fn old_app_restores_interrupted_batch_without_recovery_error() {
    let registry = [migration(
        "settings-v2",
        "0.51.0",
        affected_settings,
        apply_settings_v2,
    )];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup_running_with_backup(
        root,
        serde_json::json!([manifest_entry(
            "settings.json",
            "file",
            12,
            sha256(b"old-settings")
        )]),
        b"old-settings",
    );
    let result = run_pending_app_migrations(root, "0.50.0", "20261222T120001Z", &registry);
    assert!(result.is_ok(), "{result:?}");
    assert!(result.unwrap().completed.is_empty());
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    assert!(pending_migrations_path(root).is_file());
    assert!(read_migration_failure(root).unwrap().message.contains("restored"));
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "failed");
    assert_ne!(journal["entries"][0]["restore_pending"], true);

    // The new version still needs its retry and must not silently treat the restore as success.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup_running_with_backup(
        root,
        serde_json::json!([manifest_entry(
            "settings.json",
            "file",
            12,
            sha256(b"old-settings")
        )]),
        b"old-settings",
    );
    let result = run_pending_app_migrations(root, "0.51.0", "20261222T120001Z", &registry);
    assert!(matches!(result, Err(MigrationError::InterruptedRestored(_))), "{result:?}");
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");

    // A failed restore keeps the recovery error even for the old version.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup_running_with_backup(
        root,
        serde_json::json!([manifest_entry(
            "settings.json",
            "file",
            12,
            sha256(b"old-settings")
        )]),
        b"tampered-data",
    );
    let result = run_pending_app_migrations(root, "0.50.0", "20261222T120001Z", &registry);
    assert!(matches!(result, Err(MigrationError::Recovery(_))), "{result:?}");
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"partially-migrated");
}

#[test]
fn committed_engine_migration_is_not_readopted_or_rolled_back_after_reinstall() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"base").unwrap();
    let first = migration(
        "settings-m1",
        "0.52.0",
        affected_settings,
        apply_settings_m1,
    );
    run_engine_migrations(
        root,
        "0.52.0",
        &[notice("settings-m1", "First engine migration")],
        "20261222T100000Z",
        &[first],
    )
    .unwrap();
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"base+m1");
    commit_engine_migrations(root, "0.52.0", "20261222T100001Z").unwrap();
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "committed");
    assert_eq!(journal["entries"][0]["kind"], "engine");

    // A committed engine migration is retired and cannot be rolled back.
    rollback_engine_migration_batch(root, "0.52.0", "20261222T100001Z").unwrap();
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"base+m1");
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "committed");

    // User changes made after the successful migration must survive a later
    // failed migration for the same target.
    fs::write(root.join("settings.json"), b"base+m1+user-edit").unwrap();
    let first_retry = migration(
        "settings-m1",
        "0.52.0",
        affected_settings,
        apply_settings_m1,
    );
    let second = migration(
        "settings-m2",
        "0.52.0",
        affected_settings,
        apply_failure,
    );
    let result = run_engine_migrations(
        root,
        "0.52.0",
        &[
            notice("settings-m1", "First engine migration"),
            notice("settings-m2", "Second engine migration"),
        ],
        "20261222T100002Z",
        &[first_retry, second],
    );
    assert!(matches!(result, Err(MigrationError::Apply { ref id, .. }) if id == "settings-m2"), "{result:?}");
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"base+m1+user-edit",
        "the committed migration's old backup must not overwrite newer user data"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["status"], "committed");
    assert_eq!(entries[1]["status"], "failed");
}

#[test]
fn engine_activation_rollback_ignores_committed_migration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"base").unwrap();
    run_engine_migrations(
        root,
        "0.52.0",
        &[notice("settings-m1", "First engine migration")],
        "20261222T100000Z",
        &[migration(
            "settings-m1",
            "0.52.0",
            affected_settings,
            apply_settings_m1,
        )],
    )
    .unwrap();
    commit_engine_migrations(root, "0.52.0", "20261222T100001Z").unwrap();
    fs::write(root.join("settings.json"), b"base+m1+user-edit").unwrap();
    run_engine_migrations(
        root,
        "0.52.0",
        &[
            notice("settings-m1", "First engine migration"),
            notice("settings-m2", "Second engine migration"),
        ],
        "20261222T100002Z",
        &[
            migration(
                "settings-m1",
                "0.52.0",
                affected_settings,
                apply_settings_m1,
            ),
            migration(
                "settings-m2",
                "0.52.0",
                affected_settings,
                apply_settings_m2,
            ),
        ],
    )
    .unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"base+m1+user-edit+m2"
    );
    rollback_engine_migration_batch(root, "0.52.0", "20261222T100002Z").unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"base+m1+user-edit",
        "activation rollback restores only the uncommitted new migration"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries[0]["status"], "committed");
    assert_eq!(entries[1]["status"], "failed");
}

#[test]
fn engine_rollback_scopes_kind_from_and_to_versions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"base").unwrap();
    write_pending_range(
        root,
        "0.50.0",
        "0.52.0",
        serde_json::json!([{"id": "app-migration", "summary": "Application migration"}]),
    );
    let app_registry = [migration(
        "app-migration",
        "0.52.0",
        affected_settings,
        apply_settings_app,
    )];
    run_pending_app_migrations(root, "0.52.0", "20261222T100000Z", &app_registry).unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"base+app"
    );
    run_engine_migrations(
        root,
        "0.52.0",
        &[notice("engine-migration", "Engine migration")],
        "20261222T100001Z",
        &[migration(
            "engine-migration",
            "0.52.0",
            affected_settings,
            apply_settings_m1,
        )],
    )
    .unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"base+app+m1"
    );

    // Add an unrelated engine entry sharing to_version but with another from_version.
    let foreign = root.join("backups/20261222T100002Z-0.51.0");
    fs::create_dir_all(foreign.join("data")).unwrap();
    fs::write(foreign.join("data/settings.json"), b"foreign-data").unwrap();
    fs::write(
        foreign.join("backup.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "from_version": "0.51.0",
            "to_version": "0.52.0",
            "entries": [{
                "path": "settings.json", "kind": "file",
                "bytes": 12, "sha256": sha256(b"foreign-data")
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let journal_path = root.join("migrations/journal.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    journal["entries"].as_array_mut().unwrap().push(serde_json::json!({
        "kind": "engine",
        "id": "foreign",
        "introduced_in": "0.52.0",
        "from_version": "0.51.0",
        "to_version": "0.52.0",
        "status": "completed",
        "backup_dir": "backups/20261222T100002Z-0.51.0",
        "created": [],
        "batch": "20261222T100002Z"
    }));
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal).unwrap()).unwrap();

    rollback_engine_migration_batch(root, "0.52.0", "20261222T100001Z").unwrap();
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"base+app",
        "only the matching uncommitted engine entry is rolled back"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["kind"], "app");
    assert_eq!(entries[0]["status"], "completed");
    assert_eq!(entries[1]["kind"], "engine");
    assert_eq!(entries[1]["status"], "failed");
    assert_eq!(entries[2]["from_version"], "0.51.0");
    assert_eq!(entries[2]["status"], "completed");
}

#[test]
fn engine_retry_scopes_interrupted_restore_to_uncommitted_entries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"base").unwrap();
    run_engine_migrations(
        root,
        "0.52.0",
        &[notice("settings-m1", "First engine migration")],
        "20261222T100000Z",
        &[migration(
            "settings-m1",
            "0.52.0",
            affected_settings,
            apply_settings_m1,
        )],
    )
    .unwrap();
    commit_engine_migrations(root, "0.52.0", "20261222T100001Z").unwrap();
    let original = b"base+m1+user-edit";
    fs::write(root.join("settings.json"), original).unwrap();

    let backup = root.join("backups/20261222T100002Z-0.52.0");
    fs::create_dir_all(backup.join("data")).unwrap();
    fs::write(backup.join("data/settings.json"), original).unwrap();
    fs::write(
        backup.join("backup.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "from_version": "0.52.0",
            "to_version": "0.52.0",
            "entries": [{
                "path": "settings.json", "kind": "file",
                "bytes": original.len(), "sha256": sha256(original)
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let journal_path = root.join("migrations/journal.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    journal["entries"].as_array_mut().unwrap().push(serde_json::json!({
        "kind": "engine",
        "id": "settings-m2",
        "introduced_in": "0.52.0",
        "from_version": "0.52.0",
        "to_version": "0.52.0",
        "status": "running",
        "backup_dir": "backups/20261222T100002Z-0.52.0",
        "created": [],
        "batch": "20261222T100002Z"
    }));
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal).unwrap()).unwrap();

    let result = run_engine_migrations(
        root,
        "0.52.0",
        &[
            notice("settings-m1", "First engine migration"),
            notice("settings-m2", "Second engine migration"),
        ],
        "20261222T100003Z",
        &[
            migration(
                "settings-m1",
                "0.52.0",
                affected_settings,
                apply_settings_m1,
            ),
            migration(
                "settings-m2",
                "0.52.0",
                affected_settings,
                apply_settings_m2,
            ),
        ],
    );
    assert!(
        matches!(result, Err(MigrationError::InterruptedRestored(_))),
        "{result:?}"
    );
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        original,
        "only the interrupted second migration is restored; the committed first backup is retired"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["status"], "committed");
    assert_eq!(entries[1]["status"], "failed");
}

#[test]
fn engine_run_scopes_adoption_by_kind_and_from_version() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"base").unwrap();
    fs::create_dir_all(root.join("migrations")).unwrap();
    let journal_path = root.join("migrations/journal.json");
    let journal = serde_json::json!({
        "schema": 1,
        "entries": [
            {
                "kind": "app",
                "id": "settings-m1",
                "introduced_in": "0.52.0",
                "from_version": "0.52.0",
                "to_version": "0.52.0",
                "status": "completed",
                "created": []
            },
            {
                "kind": "engine",
                "id": "settings-m1",
                "introduced_in": "0.52.0",
                "from_version": "0.51.0",
                "to_version": "0.52.0",
                "status": "completed",
                "created": []
            }
        ]
    });
    fs::write(&journal_path, serde_json::to_vec_pretty(&journal).unwrap()).unwrap();
    let report = run_engine_migrations(
        root,
        "0.52.0",
        &[notice("settings-m1", "Engine migration")],
        "20261222T100000Z",
        &[migration(
            "settings-m1",
            "0.52.0",
            affected_settings,
            apply_settings_m1,
        )],
    )
    .unwrap();
    assert_eq!(report.completed, ["settings-m1"]);
    assert_eq!(
        fs::read(root.join("settings.json")).unwrap(),
        b"base+m1",
        "app and foreign-from completed entries must not retire an engine migration"
    );
    commit_engine_migrations(root, "0.52.0", "20261222T100001Z").unwrap();
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["kind"], "app");
    assert_eq!(entries[0]["status"], "completed");
    assert_eq!(entries[1]["from_version"], "0.51.0");
    assert_eq!(entries[1]["status"], "completed");
    assert_eq!(entries[2]["kind"], "engine");
    assert_eq!(entries[2]["from_version"], "0.52.0");
    assert_eq!(entries[2]["status"], "committed");
}

#[test]
fn engine_interrupted_migration_restores_data_and_requires_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"partially-migrated").unwrap();
    let backup = root.join("backups/20261222T120000Z-0.52.0");
    fs::create_dir_all(backup.join("data")).unwrap();
    fs::write(backup.join("data/settings.json"), b"old-settings").unwrap();
    fs::write(
        backup.join("backup.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "from_version": "0.52.0",
            "to_version": "0.52.0",
            "entries": [{
                "path": "settings.json", "kind": "file",
                "bytes": 12, "sha256": sha256(b"old-settings")
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::create_dir_all(root.join("migrations")).unwrap();
    fs::write(
        root.join("migrations/journal.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": 1,
            "entries": [{
                "kind": "engine",
                "id": "settings-v2",
                "introduced_in": "0.52.0",
                "from_version": "0.52.0",
                "to_version": "0.52.0",
                "status": "running",
                "backup_dir": "backups/20261222T120000Z-0.52.0",
                "created": [],
                "batch": "20261222T120000Z"
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let registry = [migration(
        "settings-v2",
        "0.52.0",
        affected_settings,
        apply_settings_v2,
    )];
    let result = run_engine_migrations(
        root,
        "0.52.0",
        &[notice("settings-v2", "Update settings layout")],
        "20261222T120001Z",
        &registry,
    );
    assert!(matches!(result, Err(MigrationError::InterruptedRestored(_))), "{result:?}");
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
    let failure = read_migration_failure(root).unwrap();
    assert!(failure.message.contains("restored"), "{failure:?}");
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "failed");
    assert_ne!(journal["entries"][0]["restore_pending"], true);
}
