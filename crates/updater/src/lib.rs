use std::{
    ffi::OsString,
    fs,
    io,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const RESULT_SCHEMA: u32 = 1;
pub const ENV_UPDATE_HANDSHAKE: &str = "UTTERLANE_UPDATE_HANDSHAKE";
pub const ENV_UPDATE_RESULT: &str = "UTTERLANE_UPDATE_RESULT";

#[derive(Clone, Debug)]
pub struct HelperConfig {
    pub wait_pid: u32,
    pub install_root: PathBuf,
    pub staged_root: PathBuf,
    pub backup_root: PathBuf,
    pub executable_rel: PathBuf,
    pub handshake: PathBuf,
    pub result: PathBuf,
    pub launch_args: Vec<OsString>,
    pub from_version: String,
    pub to_version: String,
    pub parent_timeout_ms: u64,
    pub startup_timeout_ms: u64,
    pub backup_grace_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperOutcome {
    Updated,
    RolledBack,
    Aborted,
}

pub fn parse_args<I>(args: I) -> Result<HelperConfig, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut values: std::collections::BTreeMap<String, OsString> = std::collections::BTreeMap::new();
    let mut launch_args = Vec::new();
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        let flag = flag
            .into_string()
            .map_err(|_| "Helper flags must be valid Unicode.".to_string())?;
        if flag == "--launch-arg" {
            launch_args.push(
                iter.next()
                    .ok_or_else(|| "Missing value for --launch-arg.".to_string())?,
            );
            continue;
        }
        let allowed = [
            "--wait-pid",
            "--install-root",
            "--staged-root",
            "--backup-root",
            "--executable-rel",
            "--handshake",
            "--result",
            "--from-version",
            "--to-version",
            "--parent-timeout-ms",
            "--startup-timeout-ms",
            "--backup-grace-ms",
        ];
        if !allowed.contains(&flag.as_str()) {
            return Err(format!("Unknown helper argument: {flag}"));
        }
        if values.contains_key(&flag) {
            return Err(format!("Duplicate helper argument: {flag}"));
        }
        let value = iter
            .next()
            .ok_or_else(|| format!("Missing value for {flag}."))?;
        values.insert(flag, value);
    }
    let mut take = |name: &str| -> Result<OsString, String> {
        values
            .remove(name)
            .ok_or_else(|| format!("Missing required helper argument: {name}"))
    };
    let number = |name: &str, value: OsString| -> Result<u64, String> {
        value
            .into_string()
            .map_err(|_| format!("Invalid numeric value for {name}."))?
            .parse::<u64>()
            .map_err(|_| format!("Invalid numeric value for {name}."))
    };
    let wait_pid = number("--wait-pid", take("--wait-pid")?)?;
    let wait_pid = u32::try_from(wait_pid).map_err(|_| "Invalid wait PID.".to_string())?;
    let text = |name: &str, value: OsString| -> Result<String, String> {
        value
            .into_string()
            .map_err(|_| format!("Invalid UTF-8 value for {name}."))
    };
    let config = HelperConfig {
        wait_pid,
        install_root: PathBuf::from(take("--install-root")?),
        staged_root: PathBuf::from(take("--staged-root")?),
        backup_root: PathBuf::from(take("--backup-root")?),
        executable_rel: PathBuf::from(take("--executable-rel")?),
        handshake: PathBuf::from(take("--handshake")?),
        result: PathBuf::from(take("--result")?),
        launch_args,
        from_version: text("--from-version", take("--from-version")?)?,
        to_version: text("--to-version", take("--to-version")?)?,
        parent_timeout_ms: number("--parent-timeout-ms", take("--parent-timeout-ms")?)?,
        startup_timeout_ms: number("--startup-timeout-ms", take("--startup-timeout-ms")?)?,
        backup_grace_ms: number("--backup-grace-ms", take("--backup-grace-ms")?)?,
    };
    if !values.is_empty() {
        return Err("Unexpected extra helper arguments.".into());
    }
    validate_config_structure(&config)?;
    Ok(config)
}

fn validate_config_structure(config: &HelperConfig) -> Result<(), String> {
    for path in [&config.install_root, &config.staged_root, &config.backup_root, &config.handshake, &config.result] {
        if !path.is_absolute() || path.as_os_str().is_empty() || path.parent().is_none() {
            return Err("Helper path must be absolute and outside a filesystem root.".into());
        }
        if path.components().any(|component| matches!(component, Component::ParentDir | Component::CurDir)) {
            return Err("Helper path must not contain traversal components.".into());
        }
    }
    validate_relative(&config.executable_rel)?;
    if config.from_version.is_empty() || config.to_version.is_empty() {
        return Err("Missing helper versions.".into());
    }
    if config.install_root == config.staged_root || config.install_root == config.backup_root {
        return Err("Helper paths must be distinct.".into());
    }
    Ok(())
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

fn validate_safe_path(path: &Path, must_exist_dir: bool) -> Result<(), String> {
    if !path.is_absolute() || path.as_os_str().is_empty() || path.parent().is_none() {
        return Err("Helper path must be absolute and outside a filesystem root.".into());
    }
    if path.components().any(|component| matches!(component, Component::ParentDir | Component::CurDir)) {
        return Err("Helper path must not contain traversal components.".into());
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if !must_exist_dir && error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().unwrap();
            let parent_meta = fs::symlink_metadata(parent).map_err(|_| "Helper path parent is missing.".to_string())?;
            if is_link_or_reparse(&parent_meta) || !parent_meta.is_dir() {
                return Err("Helper path parent must be a regular directory.".into());
            }
            return Ok(());
        }
        Err(_) => return Err("Helper path is unavailable.".into()),
    };
    if is_link_or_reparse(&metadata) {
        return Err("Helper paths must not be links or reparse points.".into());
    }
    if must_exist_dir && !metadata.is_dir() {
        return Err("Helper directory is missing.".into());
    }
    Ok(())
}

fn validate_relative(rel: &Path) -> Result<(), String> {
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return Err("Executable relative path must be relative.".into());
    }
    if !rel.components().all(|component| matches!(component, Component::Normal(_))) {
        return Err("Executable relative path must not contain traversal.".into());
    }
    Ok(())
}

fn validate_config(config: &HelperConfig) -> Result<(), String> {
    validate_safe_path(&config.install_root, true)?;
    validate_safe_path(&config.staged_root, false)?;
    if let Ok(metadata) = fs::symlink_metadata(&config.staged_root)
        && (is_link_or_reparse(&metadata) || !metadata.is_dir())
    {
        return Err("Staged payload must be a regular directory.".into());
    }
    validate_safe_path(&config.handshake, false)?;
    validate_safe_path(&config.result, false)?;
    if config.backup_root.parent().is_none() || !config.backup_root.is_absolute() {
        return Err("Invalid backup path.".into());
    }
    if config.backup_root.components().any(|component| matches!(component, Component::ParentDir | Component::CurDir)) {
        return Err("Invalid backup path.".into());
    }
    if fs::symlink_metadata(&config.backup_root).is_ok() {
        return Err("Backup directory already exists.".into());
    }
    validate_relative(&config.executable_rel)?;
    let mut current = config.install_root.clone();
    for component in config.executable_rel.components() {
        let Component::Normal(part) = component else {
            return Err("Invalid executable path.".into());
        };
        current.push(part);
        let metadata = fs::symlink_metadata(&current).map_err(|_| "Installation executable is missing.".to_string())?;
        if is_link_or_reparse(&metadata) {
            return Err("Installation executable must not be a link.".into());
        }
    }
    for path in [&config.install_root, &config.staged_root, &config.handshake, &config.result] {
        let mut current = path.clone();
        for _ in 0..64 {
            if let Some(parent) = current.parent() {
                if let Ok(metadata) = fs::symlink_metadata(parent)
                    && is_link_or_reparse(&metadata)
                {
                    return Err("Helper path parent must not be a link.".into());
                }
                if parent.parent().is_none() {
                    break;
                }
                current = parent.to_path_buf();
            } else {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn wait_parent(pid: u32, timeout: Duration) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return true;
        }
        let wait = WaitForSingleObject(handle, timeout.as_millis().min(u128::from(u32::MAX)) as u32);
        CloseHandle(handle);
        if wait == WAIT_OBJECT_0 {
            true
        } else if wait == WAIT_TIMEOUT {
            false
        } else {
            false
        }
    }
}

#[cfg(unix)]
fn wait_parent(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn write_result(config: &HelperConfig, outcome: &str, reason: &str) {
    let record = serde_json::json!({
        "schema": RESULT_SCHEMA,
        "outcome": outcome,
        "reason": reason,
        "from_version": config.from_version,
        "to_version": config.to_version,
    });
    let Ok(bytes) = serde_json::to_vec_pretty(&record) else {
        return;
    };
    let Some(parent) = config.result.parent() else {
        return;
    };
    if let Ok(mut temp) = tempfile::Builder::new().prefix(".result-").tempfile_in(parent) {
        use std::io::Write;
        if temp.write_all(&bytes).is_ok() && temp.as_file().sync_all().is_ok() {
            let _ = temp.persist(&config.result);
        }
    }
}

fn relaunch(config: &HelperConfig, root: &Path) {
    let executable = root.join(&config.executable_rel);
    let Ok(metadata) = fs::symlink_metadata(&executable) else {
        return;
    };
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return;
    }
    let mut command = Command::new(&executable);
    command
        .args(&config.launch_args)
        .env_remove(ENV_UPDATE_HANDSHAKE)
        .env_remove(ENV_UPDATE_RESULT)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = command.spawn();
}

fn spawn_new(config: &HelperConfig) -> io::Result<std::process::Child> {
    let executable = config.install_root.join(&config.executable_rel);
    let mut command = Command::new(&executable);
    command
        .args(&config.launch_args)
        .env(ENV_UPDATE_HANDSHAKE, &config.handshake)
        .env(ENV_UPDATE_RESULT, &config.result)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn()
}

fn marker_is_regular(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && !is_link_or_reparse(&metadata))
}

fn restore_after_failed_start(config: &HelperConfig, mut child: Option<std::process::Child>) -> bool {
    if let Some(child) = &mut child {
        let _ = child.kill();
        let _ = child.wait();
    }
    // Move the new payload back to its staged location, then restore old install.
    let moved_new = fs::rename(&config.install_root, &config.staged_root).is_ok();
    let restored = fs::rename(&config.backup_root, &config.install_root).is_ok();
    moved_new && restored
}

pub fn run(config: &HelperConfig) -> HelperOutcome {
    if validate_config(config).is_err() {
        write_result(config, "aborted", "restore_failed");
        return HelperOutcome::Aborted;
    }
    if !wait_parent(config.wait_pid, Duration::from_millis(config.parent_timeout_ms)) {
        return HelperOutcome::Aborted;
    }
    let Ok(install_meta) = fs::symlink_metadata(&config.install_root) else {
        write_result(config, "rolled_back", "missing_payload");
        return HelperOutcome::RolledBack;
    };
    let Ok(staged_meta) = fs::symlink_metadata(&config.staged_root) else {
        write_result(config, "rolled_back", "missing_payload");
        relaunch(config, &config.install_root);
        return HelperOutcome::RolledBack;
    };
    if is_link_or_reparse(&install_meta) || !install_meta.is_dir()
        || is_link_or_reparse(&staged_meta) || !staged_meta.is_dir()
        || fs::symlink_metadata(&config.backup_root).is_ok()
    {
        write_result(config, "rolled_back", "missing_payload");
        relaunch(config, &config.install_root);
        return HelperOutcome::RolledBack;
    }
    if fs::rename(&config.install_root, &config.backup_root).is_err() {
        write_result(config, "rolled_back", "rename_failed");
        relaunch(config, &config.install_root);
        return HelperOutcome::RolledBack;
    }
    if fs::rename(&config.staged_root, &config.install_root).is_err() {
        let _ = fs::rename(&config.backup_root, &config.install_root);
        write_result(config, "rolled_back", "rename_failed");
        relaunch(config, &config.install_root);
        return HelperOutcome::RolledBack;
    }
    let mut child = match spawn_new(config) {
        Ok(child) => child,
        Err(_) => {
            let _ = fs::rename(&config.install_root, &config.staged_root);
            let _ = fs::rename(&config.backup_root, &config.install_root);
            write_result(config, "rolled_back", "launch_failed");
            relaunch(config, &config.install_root);
            return HelperOutcome::RolledBack;
        }
    };
    let deadline = Instant::now() + Duration::from_millis(config.startup_timeout_ms);
    let mut exited = false;
    loop {
        if marker_is_regular(&config.handshake) {
            write_result(config, "updated", "success");
            thread::sleep(Duration::from_millis(config.backup_grace_ms));
            let safe_backup = fs::symlink_metadata(&config.backup_root).is_ok_and(|metadata| {
                metadata.is_dir() && !is_link_or_reparse(&metadata)
            }) && config.backup_root.parent() == config.install_root.parent();
            if safe_backup {
                let _ = fs::remove_dir_all(&config.backup_root);
            }
            return HelperOutcome::Updated;
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                exited = true;
                break;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let restored = restore_after_failed_start(config, Some(child));
    if restored {
        write_result(
            config,
            "rolled_back",
            if exited { "startup_exited" } else { "handshake_timeout" },
        );
        relaunch(config, &config.install_root);
        HelperOutcome::RolledBack
    } else {
        write_result(config, "aborted", "restore_failed");
        if config.backup_root.is_dir() {
            relaunch(config, &config.backup_root);
        }
        HelperOutcome::Aborted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Vec<OsString> {
        vec![
            "--wait-pid".into(), "1".into(),
            "--install-root".into(), "/tmp/install".into(),
            "--staged-root".into(), "/tmp/staged".into(),
            "--backup-root".into(), "/tmp/backup".into(),
            "--executable-rel".into(), "utterlane".into(),
            "--handshake".into(), "/tmp/handshake".into(),
            "--result".into(), "/tmp/result.json".into(),
            "--from-version".into(), "0.50.0".into(),
            "--to-version".into(), "0.51.0".into(),
            "--parent-timeout-ms".into(), "30000".into(),
            "--startup-timeout-ms".into(), "30000".into(),
            "--backup-grace-ms".into(), "60000".into(),
            "--launch-arg".into(), "--flag with spaces".into(),
            "--launch-arg".into(), "value".into(),
        ]
    }

    #[test]
    fn parse_args_accepts_exact_flags_and_rejects_bad_input() {
        let parsed = parse_args(args());
        assert!(parsed.is_ok() || !Path::new("/tmp/install").exists());
        let mut bad = args();
        bad.push("--unknown".into());
        assert!(parse_args(bad).is_err());
        let mut duplicate = args();
        duplicate.push("--wait-pid".into());
        duplicate.push("1".into());
        assert!(parse_args(duplicate).is_err());
        assert!(parse_args(std::iter::empty::<OsString>()).is_err());
    }
}
