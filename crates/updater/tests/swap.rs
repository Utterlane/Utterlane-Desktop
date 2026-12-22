use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};
use utterlane_updater::{HelperConfig, HelperOutcome, run};

fn compile(root: &Path, name: &str, source: &str) -> PathBuf {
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
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    exe
}

fn exe_name() -> String {
    format!("utterlane{}", std::env::consts::EXE_SUFFIX)
}

fn fixture(root: &Path, new_source: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf, HelperConfig, std::process::Child) {
    let parent = compile(root, "parent", "fn main(){ std::thread::sleep(std::time::Duration::from_millis(150)); }");
    let old = compile(
        root,
        "old-app",
        r#"
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let _ = std::fs::write(std::path::Path::new(&dir).join("old-launched.txt"), b"old");
}
"#,
    );
    let new = compile(root, "new-app", new_source);
    let install = root.join("install");
    let staged = root.join("staged");
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&staged).unwrap();
    let exe = exe_name();
    fs::copy(&old, install.join(&exe)).unwrap();
    fs::copy(&new, staged.join(&exe)).unwrap();
    let marker_dir = root.join("markers");
    fs::create_dir_all(&marker_dir).unwrap();
    let parent_child = Command::new(&parent).spawn().unwrap();
    let result = root.join("result.json");
    let config = HelperConfig {
        wait_pid: parent_child.id(),
        install_root: install.clone(),
        staged_root: staged.clone(),
        backup_root: root.join("backup"),
        executable_rel: PathBuf::from(&exe),
        handshake: root.join("handshake.marker"),
        result: result.clone(),
        launch_args: vec![marker_dir.clone().into_os_string()],
        from_version: "0.50.0".into(),
        to_version: "0.52.0".into(),
        parent_timeout_ms: 3000,
        startup_timeout_ms: 1500,
        backup_grace_ms: 50,
    };
    (install, staged, root.join("backup"), result, marker_dir, config, parent_child)
}

#[test]
fn real_swap_relaunches_new_app_and_cleans_backup_after_handshake() {
    let dir = tempfile::tempdir().unwrap();
    let new_source = r#"
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let _ = std::fs::write(std::path::Path::new(&dir).join("new-launched.txt"), b"new");
    if let Some(handshake) = std::env::var_os("UTTERLANE_UPDATE_HANDSHAKE") {
        let _ = std::fs::write(handshake, b"ready");
    }
}
"#;
    let (install, staged, backup, result, markers, config, mut parent) =
        fixture(dir.path(), new_source);
    let outcome = run(&config);
    let _ = parent.wait();
    assert_eq!(outcome, HelperOutcome::Updated);
    assert!(!staged.exists());
    assert!(!backup.exists(), "backup removed after handshake grace");
    assert!(install.join(exe_name()).is_file());
    assert_eq!(fs::read(install.join(exe_name())).unwrap(), fs::read(dir.path().join(format!("new-app{}", std::env::consts::EXE_SUFFIX))).unwrap());
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    assert_eq!(record["outcome"], "updated");
    assert_eq!(record["reason"], "success");
    for _ in 0..50 {
        if markers.join("new-launched.txt").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(markers.join("new-launched.txt").exists());
}

#[test]
fn startup_failure_rolls_back_restores_old_install_and_relaunches_old_app() {
    let dir = tempfile::tempdir().unwrap();
    let old_bytes = fs::read(compile(dir.path(), "old-copy", "fn main(){}")).unwrap();
    let new_source = r#"
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let _ = std::fs::write(std::path::Path::new(&dir).join("new-launched.txt"), b"new");
    std::process::exit(3);
}
"#;
    let (install, staged, backup, result, markers, config, mut parent) =
        fixture(dir.path(), new_source);
    let old_exe_bytes = fs::read(install.join(exe_name())).unwrap();
    let outcome = run(&config);
    let _ = parent.wait();
    assert_eq!(outcome, HelperOutcome::RolledBack);
    assert!(backup.missing_ref() || !backup.exists());
    assert_eq!(fs::read(install.join(exe_name())).unwrap(), old_exe_bytes);
    assert!(staged.join(exe_name()).is_file(), "new payload returned to staged root");
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    assert_eq!(record["outcome"], "rolled_back");
    assert_eq!(record["reason"], "startup_exited");
    for _ in 0..50 {
        if markers.join("old-launched.txt").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(markers.join("old-launched.txt").exists());
    let _ = old_bytes;
}

trait MissingRef {
    fn missing_ref(&self) -> bool;
}
impl MissingRef for PathBuf {
    fn missing_ref(&self) -> bool {
        !self.exists()
    }
}

#[test]
fn parent_timeout_and_missing_payload_leave_install_safe() {
    let dir = tempfile::tempdir().unwrap();
    let long_parent = compile(dir.path(), "long-parent", "fn main(){ std::thread::sleep(std::time::Duration::from_millis(800)); }");
    let mut config = {
        let (_, _, _, _, _, config, _) = fixture(dir.path(), "fn main(){}");
        config
    };
    let mut child = Command::new(&long_parent).spawn().unwrap();
    config.wait_pid = child.id();
    config.parent_timeout_ms = 50;
    let install_before = fs::read(config.install_root.join(&config.executable_rel)).unwrap();
    let outcome = run(&config);
    let _ = child.wait();
    assert_eq!(outcome, HelperOutcome::Aborted);
    assert!(!config.result.exists(), "parent timeout leaves no result record");
    assert_eq!(fs::read(config.install_root.join(&config.executable_rel)).unwrap(), install_before);

    // Missing staged payload after parent exit: old install untouched and old app relaunched.
    let dir = tempfile::tempdir().unwrap();
    let quick_parent = compile(dir.path(), "quick-parent", "fn main(){}");
    let (install, staged, _backup, result, markers, mut config, _) =
        fixture(dir.path(), "fn main(){}");
    fs::remove_dir_all(&staged).unwrap();
    let mut child = Command::new(&quick_parent).spawn().unwrap();
    config.wait_pid = child.id();
    let old_bytes = fs::read(install.join(exe_name())).unwrap();
    let outcome = run(&config);
    let _ = child.wait();
    assert_eq!(outcome, HelperOutcome::RolledBack);
    assert_eq!(fs::read(install.join(exe_name())).unwrap(), old_bytes);
    let record: serde_json::Value = serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    assert_eq!(record["reason"], "missing_payload");
    for _ in 0..50 {
        if markers.join("old-launched.txt").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(markers.join("old-launched.txt").exists());
}
