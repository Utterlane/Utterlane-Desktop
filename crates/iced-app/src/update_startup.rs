//! Update startup preflight: pending data migrations, rollback result notices and the startup handshake.

use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};
use update::{
    ENV_UPDATE_HANDSHAKE, UpdateResultOutcome, UpdateResultRecord, result_record_path,
    take_result_record,
};
use utterlane_desktop::migration::{
    APP_MIGRATIONS, Migration, MigrationError, MigrationFailure, confirm_migration_commit,
    read_migration_failure, run_pending_app_migrations, run_pending_app_migrations_awaiting_handshake,
    settle_unconfirmed_migration_commit,
};

pub struct PreparedStartup {
    pub handshake: Option<PathBuf>,
    pub migration_failure: Option<MigrationFailure>,
    pub notice: Option<String>,
}

/// Runs pending migrations before any preferences or data are served. A rollback notice is taken once.
pub fn prepare_startup(
    root: &Path,
    current_version: &str,
    timestamp: &str,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<PreparedStartup, MigrationError> {
    prepare_startup_with_registry(root, current_version, timestamp, env, APP_MIGRATIONS)
}

pub(crate) fn prepare_startup_with_registry(
    root: &Path,
    current_version: &str,
    timestamp: &str,
    env: impl Fn(&str) -> Option<OsString>,
    registry: &[Migration],
) -> Result<PreparedStartup, MigrationError> {
    settle_unconfirmed_migration_commit(root)?;
    let handshake = env(ENV_UPDATE_HANDSHAKE)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    if let Some(handshake) = handshake {
        run_pending_app_migrations_awaiting_handshake(
            root,
            current_version,
            timestamp,
            registry,
            &handshake,
        )?;
        // The restarted application reads a rollback record only after writing its handshake.
        // The migration commit marker keeps the applied data tied to that handshake.
        return Ok(PreparedStartup {
            handshake: Some(handshake),
            migration_failure: None,
            notice: None,
        });
    }
    run_pending_app_migrations(root, current_version, timestamp, registry)?;
    let Some(record) = take_result_record(root) else {
        return Ok(PreparedStartup {
            handshake: None,
            migration_failure: None,
            notice: None,
        });
    };
    let migration_failure = match record.outcome {
        UpdateResultOutcome::RolledBack | UpdateResultOutcome::Aborted => {
            read_migration_failure(root)
        }
        UpdateResultOutcome::Updated => None,
    };
    let notice = result_notice(&record, migration_failure.as_ref());
    Ok(PreparedStartup {
        handshake: None,
        migration_failure,
        notice,
    })
}

pub fn confirm_startup_commit(root: &Path, handshake: &Path) -> io::Result<()> {
    confirm_migration_commit(root, handshake).map_err(io::Error::other)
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

/// Writes a private handshake marker atomically inside the existing application updates directory.
pub fn write_handshake(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty()
        || !path.is_absolute()
        || path.file_name().is_none()
        || path.components().any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid update handshake path.",
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "The handshake path has no parent.")
    })?;
    if parent.parent().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Refusing to write the handshake at a filesystem root.",
        ));
    }
    let metadata = fs::symlink_metadata(parent)?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The handshake parent must be a regular directory.",
        ));
    }
    if let Ok(existing) = fs::symlink_metadata(path)
        && (is_link_or_reparse(&existing) || !existing.is_file())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The handshake target is not a regular file.",
        ));
    }
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(b"ready\n")?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn path_free_text(message: &str) -> String {
    message
        .split_whitespace()
        .filter(|token| {
            !token.contains('/')
                && !token.contains('\\')
                && !(token.len() >= 2 && token.as_bytes()[1] == b':')
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn bounded(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('.');
    out
}

pub fn result_notice(
    record: &UpdateResultRecord,
    migration_failure: Option<&MigrationFailure>,
) -> Option<String> {
    let mut notice = record.notice_text()?;
    if let Some(failure) = migration_failure {
        let mut detail = path_free_text(&failure.message);
        if detail.is_empty() {
            detail = "A data migration failed; the original data was restored.".into();
        }
        if !detail.ends_with('.') {
            detail.push('.');
        }
        notice.push(' ');
        notice.push_str(&detail);
    }
    Some(bounded(&notice, 320))
}

pub fn raw_launch_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    args.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use utterlane_desktop::migration::{MigrationFailure, pending_migrations_path};

    fn write_result_fixture(root: &Path, record: &UpdateResultRecord) {
        let path = result_record_path(root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(record).unwrap()).unwrap();
    }

    fn record(outcome: UpdateResultOutcome) -> UpdateResultRecord {
        UpdateResultRecord {
            schema: 1,
            outcome,
            reason: update::UpdateResultReason::HandshakeTimeout,
            from_version: "0.50.0".into(),
            to_version: "0.51.0".into(),
        }
    }

    #[test]
    fn startup_runs_pending_migrations_before_reading_data_and_takes_rollback_notice_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let result = UpdateResultRecord {
            schema: 1,
            outcome: UpdateResultOutcome::RolledBack,
            reason: update::UpdateResultReason::HandshakeTimeout,
            from_version: "0.50.0".into(),
            to_version: "0.51.0".into(),
        };
        write_result_fixture(root, &result);
        let started = prepare_startup(root, "0.50.0", "20261222T120000Z", |_| None).unwrap();
        assert_eq!(
            started.notice.as_deref(),
            Some("Update failed. Previous version 0.50.0 was restored.")
        );
        assert!(
            prepare_startup(root, "0.50.0", "20261222T120000Z", |_| None)
                .unwrap()
                .notice
                .is_none()
        );

        // A pending handshake leaves the result for the post-handshake watch.
        write_result_fixture(
            root,
            &UpdateResultRecord {
                outcome: UpdateResultOutcome::Updated,
                ..result
            },
        );
        let handshake = root.join("updates/handshake.marker");
        let started = prepare_startup(root, "0.50.0", "20261222T120000Z", |key| {
            (key == ENV_UPDATE_HANDSHAKE).then(|| handshake.clone().into())
        })
        .unwrap();
        assert_eq!(started.handshake.as_deref(), Some(handshake.as_path()));
        assert!(started.notice.is_none());
        assert!(result_record_path(root).is_file(), "result stays for post-handshake read");
        write_handshake(&handshake).unwrap();
        assert!(handshake.is_file());
    }

    #[test]
    fn migration_failure_returns_error_without_touching_data_or_writing_handshake() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let updates = root.join("updates");
        fs::create_dir_all(&updates).unwrap();
        fs::write(root.join("settings.json"), b"old-settings").unwrap();
        let pending = serde_json::json!({
            "schema": 1,
            "from_version": "0.50.0",
            "to_version": "0.51.0",
            "app": [{"id": "unknown", "summary": "Not implemented"}],
            "engine": []
        });
        fs::write(pending_migrations_path(root), serde_json::to_vec(&pending).unwrap()).unwrap();
        let handshake = root.join("updates/should-not-exist.marker");
        let result = prepare_startup(root, "0.51.0", "20261222T120000Z", |key| {
            (key == ENV_UPDATE_HANDSHAKE).then(|| handshake.clone().into())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
        assert!(!handshake.exists());
        assert!(pending_migrations_path(root).exists());
    }

    #[test]
    fn result_notice_variants_are_bounded_and_never_include_paths() {
        let updated = record(UpdateResultOutcome::Updated);
        assert_eq!(
            result_notice(&updated, None).as_deref(),
            Some("Utterlane Desktop 0.51.0 is installed.")
        );
        let rolled = record(UpdateResultOutcome::RolledBack);
        assert_eq!(
            result_notice(&rolled, None).as_deref(),
            Some("Update failed. Previous version 0.50.0 was restored.")
        );
        let aborted = record(UpdateResultOutcome::Aborted);
        assert_eq!(
            result_notice(&aborted, None).as_deref(),
            Some("The update could not complete. The previous installation was preserved.")
        );
        let failure = MigrationFailure {
            schema: 1,
            from_version: "0.50.0".into(),
            to_version: "0.51.0".into(),
            migration_id: Some("settings-v2".into()),
            message: format!(
                "Migration failed opening C:\\Users\\Private\\settings.json and /home/private/x; original data was restored. {}",
                "x".repeat(400)
            ),
        };
        let notice = result_notice(&rolled, Some(&failure)).unwrap();
        assert!(notice.contains("Update failed. Previous version 0.50.0 was restored."));
        assert!(!notice.contains("Private") && !notice.contains("settings.json"));
        assert!(notice.chars().count() <= 320, "bounded notice: {notice}");
        assert!(notice.ends_with('.'));
    }

    #[test]
    fn write_handshake_rejects_invalid_paths_and_missing_or_linked_parents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(write_handshake(Path::new("")).is_err());
        assert!(write_handshake(Path::new("handshake.marker")).is_err());
        assert!(write_handshake(Path::new("/")).is_err());
        #[cfg(windows)]
        assert!(write_handshake(Path::new("C:\\")).is_err());
        assert!(write_handshake(&root.join("missing/handshake.marker")).is_err());
        assert!(write_handshake(&root.join("updates/../escape.marker")).is_err());
        let updates = root.join("updates");
        fs::create_dir(&updates).unwrap();
        let target = updates.join("handshake.marker");
        fs::create_dir(&target).unwrap();
        assert!(write_handshake(&target).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let linked = root.join("linked");
            symlink(&updates, &linked).unwrap();
            assert!(write_handshake(&linked.join("handshake.marker")).is_err());
        }
    }

    #[test]
    fn raw_launch_args_preserve_unicode_and_spaces() {
        let args: Vec<OsString> = ["--data-dir", "C:\\Dossier privé\\données", "--startup"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(raw_launch_args(args.clone()), args);
    }

    #[test]
    fn migration_commit_waits_for_handshake_and_rolls_back_before_old_app_serves() {
        use utterlane_desktop::migration::{
            Migration, MigrationWorkspace, migration_commit_marker_for_test,
        };

        fn affected_settings(_root: &Path) -> Vec<PathBuf> {
            vec![PathBuf::from("settings.json")]
        }

        fn apply_settings(workspace: &MigrationWorkspace) -> Result<(), String> {
            let old = workspace.read(Path::new("settings.json"))?;
            let text = String::from_utf8_lossy(&old);
            workspace.write(
                Path::new("settings.json"),
                format!("{text}+migrated").as_bytes(),
            )
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("settings.json"), b"old-settings").unwrap();
        fs::create_dir_all(root.join("updates")).unwrap();
        let pending = serde_json::json!({
            "schema": 1,
            "from_version": "0.50.0",
            "to_version": "0.52.0",
            "app": [{"id": "settings-v2", "summary": "Update settings layout"}],
            "engine": []
        });
        fs::write(
            pending_migrations_path(root),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        let registry = [Migration {
            id: "settings-v2",
            introduced_in: "0.51.0",
            affected: affected_settings,
            apply: apply_settings,
        }];
        let handshake = root.join("updates/handshake-update.marker");
        let prepared = prepare_startup_with_registry(
            root,
            "0.52.0",
            "20261222T120000Z",
            |key| (key == ENV_UPDATE_HANDSHAKE).then(|| handshake.clone().into()),
            &registry,
        )
        .unwrap();
        assert_eq!(prepared.handshake.as_deref(), Some(handshake.as_path()));
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings+migrated"
        );
        assert!(migration_commit_marker_for_test(root).is_file());
        assert!(!pending_migrations_path(root).exists());

        // The new process failed before writing the handshake; the old app restores data first.
        let result = UpdateResultRecord {
            schema: 1,
            outcome: UpdateResultOutcome::RolledBack,
            reason: update::UpdateResultReason::StartupExited,
            from_version: "0.50.0".into(),
            to_version: "0.52.0".into(),
        };
        write_result_fixture(root, &result);
        let old = prepare_startup_with_registry(
            root,
            "0.50.0",
            "20261222T120001Z",
            |_| None,
            &registry,
        )
        .unwrap();
        assert!(old.handshake.is_none());
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
        assert!(!migration_commit_marker_for_test(root).exists());
        let notice = old.notice.unwrap();
        assert!(notice.contains("Update failed. Previous version 0.50.0 was restored."));
        assert!(notice.contains("original data was restored"));
    }

    #[test]
    fn rolled_back_result_rejects_stale_handshake_and_restores_before_notice() {
        use utterlane_desktop::migration::{Migration, MigrationWorkspace};

        fn affected_settings(_root: &Path) -> Vec<PathBuf> {
            vec![PathBuf::from("settings.json")]
        }

        fn apply_settings(workspace: &MigrationWorkspace) -> Result<(), String> {
            let old = workspace.read(Path::new("settings.json"))?;
            let text = String::from_utf8_lossy(&old);
            workspace.write(
                Path::new("settings.json"),
                format!("{text}+migrated").as_bytes(),
            )
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("settings.json"), b"old-settings").unwrap();
        fs::create_dir_all(root.join("updates")).unwrap();
        let pending = serde_json::json!({
            "schema": 1,
            "from_version": "0.50.0",
            "to_version": "0.51.0",
            "app": [{"id": "settings-v2", "summary": "Update settings layout"}],
            "engine": []
        });
        fs::write(
            pending_migrations_path(root),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        let registry = [Migration {
            id: "settings-v2",
            introduced_in: "0.51.0",
            affected: affected_settings,
            apply: apply_settings,
        }];
        let handshake = root.join("updates/handshake-stale.marker");
        prepare_startup_with_registry(
            root,
            "0.51.0",
            "20261222T120000Z",
            |key| (key == ENV_UPDATE_HANDSHAKE).then(|| handshake.clone().into()),
            &registry,
        )
        .unwrap();
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings+migrated"
        );
        // A stale handshake exists, but the helper's record proves rollback won.
        fs::write(&handshake, b"ready\n").unwrap();
        write_result_fixture(root, &record(UpdateResultOutcome::RolledBack));
        let old = prepare_startup_with_registry(
            root,
            "0.50.0",
            "20261222T120001Z",
            |_| None,
            &registry,
        )
        .unwrap();
        assert!(old.handshake.is_none());
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings"
        );
        let notice = old.notice.unwrap();
        assert!(notice.contains("Update failed. Previous version 0.50.0 was restored."));
        assert!(notice.contains("original data was restored"), "{notice}");
        assert!(!result_record_path(root).exists());
    }

    #[test]
    fn migration_failure_prevents_boot_service_and_returns_exit_task() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let updates = root.join("updates");
        fs::create_dir_all(&updates).unwrap();
        let pending = serde_json::json!({
            "schema": 1,
            "from_version": "0.50.0",
            "to_version": utterlane_desktop::PRODUCT_VERSION,
            "app": [{"id": "unknown", "summary": "Not implemented"}],
            "engine": []
        });
        fs::write(pending_migrations_path(root), serde_json::to_vec(&pending).unwrap()).unwrap();
        let (app, task) = crate::app::App::boot_with_args(
            &crate::launch::Options {
                root: Some(root.to_path_buf()),
                tray: false,
                shortcuts: false,
                startup: false,
                help: false,
            },
            Vec::new(),
        );
        assert!(!app.has_runtime(), "service must not start after migration failure");
        assert!(!app.workspace.notice.is_empty());
        assert!(task.units() > 0, "fatal preflight returns an exit task");
    }
}
