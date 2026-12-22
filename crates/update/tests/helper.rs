mod support;

use std::{
    ffi::OsString,
    fs,
    path::Path,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
};
use update::{
    HelperLaunchSpec, ProcessSpawner, UpdateResultOutcome, UpdateResultReason, UpdateResultRecord,
    backup_root_for, handshake_path, launch_helper, result_record_path, take_result_record,
};

#[derive(Default)]
struct RecordingSpawner {
    calls: Mutex<Vec<(std::path::PathBuf, Vec<OsString>, Option<std::path::PathBuf>)>>,
    fail: AtomicBool,
}

impl ProcessSpawner for RecordingSpawner {
    fn spawn_detached(&self, program: &Path, args: &[OsString], cwd: Option<&Path>) -> std::io::Result<()> {
        if self.fail.load(Ordering::Acquire) {
            return Err(std::io::Error::other("fixture spawn failure"));
        }
        self.calls.lock().unwrap().push((program.to_path_buf(), args.to_vec(), cwd.map(Path::to_path_buf)));
        Ok(())
    }
}

fn example_spec(root: &Path) -> HelperLaunchSpec {
    let install = root.join("install");
    let staged = root.join("staged");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&staged).unwrap();
    let helper = root.join(if cfg!(windows) { "utterlane-updater.exe" } else { "utterlane-updater" });
    fs::write(&helper, b"helper-bytes").unwrap();
    HelperLaunchSpec {
        helper,
        wait_pid: 4242,
        install_root: install.clone(),
        staged_root: staged,
        backup_root: backup_root_for(&install, "nonce123"),
        executable_rel: std::path::PathBuf::from(if cfg!(windows) { "utterlane.exe" } else { "utterlane" }),
        handshake: handshake_path(root, "nonce123"),
        result: result_record_path(root),
        launch_args: vec!["--flag with spaces".into(), "--leading-dash".into()],
        from_version: "0.50.0".into(),
        to_version: "0.52.0".into(),
        parent_timeout: std::time::Duration::from_secs(30),
        startup_timeout: std::time::Duration::from_secs(30),
        backup_grace: std::time::Duration::from_secs(60),
    }
}

#[test]
fn launch_spec_and_updater_parse_share_exact_args_and_runner_is_outside_install() {
    let root = tempfile::tempdir().unwrap();
    let spec = example_spec(root.path());
    let args = spec.args();
    let parsed = utterlane_updater::parse_args(args.clone()).unwrap();
    assert_eq!(parsed.install_root, spec.install_root);
    assert_eq!(parsed.staged_root, spec.staged_root);
    assert_eq!(parsed.launch_args, spec.launch_args);
    assert_eq!(parsed.wait_pid, 4242);
    let spawner = Arc::new(RecordingSpawner::default());
    launch_helper(&spec, root.path(), spawner.as_ref()).unwrap();
    let calls = spawner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let (program, recorded_args, _) = &calls[0];
    assert!(program.starts_with(root.path().join("updates/runner")));
    assert!(!program.starts_with(&spec.install_root));
    assert!(!program.starts_with(&spec.staged_root));
    assert_eq!(recorded_args, &args);
    let parsed = utterlane_updater::parse_args(recorded_args.clone()).unwrap();
    assert_eq!(parsed.launch_args, spec.launch_args);
    assert_eq!(parsed.handshake, spec.handshake);
    assert_eq!(spec.backup_root.parent(), spec.install_root.parent());
    assert!(spec.backup_root != spec.install_root);
    assert!(spec.handshake.starts_with(root.path()));
    assert_eq!(handshake_path(root.path(), "nonce123"), spec.handshake);

    // Spawn failure removes only its new runner directory.
    let failing = RecordingSpawner::default();
    failing.fail.store(true, Ordering::Release);
    let error = launch_helper(&spec, root.path(), &failing).unwrap_err();
    assert!(matches!(error, update::UpdateError::Helper(_)));
    let runner = root.path().join("updates/runner");
    let entries: Vec<_> = fs::read_dir(runner).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(entries.len(), 1, "failed launch removes its own runner directory");
}

#[test]
fn result_record_roundtrips_notices_and_is_taken_once() {
    let root = tempfile::tempdir().unwrap();
    let updated = UpdateResultRecord {
        schema: 1,
        outcome: UpdateResultOutcome::Updated,
        reason: UpdateResultReason::Success,
        from_version: "0.50.0".into(),
        to_version: "0.52.0".into(),
    };
    assert_eq!(updated.notice_text().as_deref(), Some("Utterlane Desktop 0.52.0 is installed."));
    let rolled = UpdateResultRecord {
        schema: 1,
        outcome: UpdateResultOutcome::RolledBack,
        reason: UpdateResultReason::HandshakeTimeout,
        from_version: "0.50.0".into(),
        to_version: "0.52.0".into(),
    };
    assert_eq!(rolled.notice_text().as_deref(), Some("Update failed. Previous version 0.50.0 was restored."));
    let path = result_record_path(root.path());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec_pretty(&rolled).unwrap()).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["outcome"], "rolled_back");
    assert_eq!(json["reason"], "handshake_timeout");
    assert_eq!(json["schema"], 1);
    assert_eq!(take_result_record(root.path()), Some(rolled));
    assert_eq!(take_result_record(root.path()), None);
    fs::write(&path, b"corrupt").unwrap();
    assert_eq!(take_result_record(root.path()), None);
    assert!(!path.exists());
    assert_eq!(take_result_record(root.path()), None);
}
