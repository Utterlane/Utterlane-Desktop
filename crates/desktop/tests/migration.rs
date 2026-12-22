use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use utterlane_desktop::migration::{
    APP_MIGRATIONS, Migration, MigrationError, MigrationNotice, MigrationWorkspace,
    migration_failure_path, pending_migrations_path, read_migration_failure,
    run_engine_migrations, run_pending_app_migrations, timestamp_now,
};

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn write_pending(root: &Path, app: serde_json::Value) {
    let updates = root.join("updates");
    fs::create_dir_all(&updates).unwrap();
    let pending = serde_json::json!({
        "schema": 1,
        "from_version": "0.50.0",
        "to_version": "0.51.0",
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
fn interrupted_running_journal_restores_backup_and_returns_recovery() {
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
    assert!(matches!(result, Err(MigrationError::Recovery(_))));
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
