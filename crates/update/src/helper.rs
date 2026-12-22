use crate::portable::{
    PortablePrepared, ProcessSpawner, StorageProbe, SystemStorageProbe, pending_migrations_path,
    write_pending_migrations,
};
use crate::{
    AppUpdateContext, CancelToken, ReleaseClient, UpdateError, validate_data_migrations,
};
use std::{
    ffi::OsString,
    fs,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const ENV_UPDATE_HANDSHAKE: &str = "UTTERLANE_UPDATE_HANDSHAKE";
pub const ENV_UPDATE_RESULT: &str = "UTTERLANE_UPDATE_RESULT";

pub fn result_record_path(app_data: &Path) -> PathBuf {
    app_data.join("updates/result.json")
}

pub fn handshake_path(app_data: &Path, nonce: &str) -> PathBuf {
    app_data.join("updates").join(format!("handshake-{nonce}.marker"))
}

pub fn backup_root_for(install_root: &Path, nonce: &str) -> PathBuf {
    install_root
        .parent()
        .unwrap_or(Path::new(""))
        .join(format!(".utterlane-backup-{nonce}"))
}

#[derive(Clone, Debug)]
pub struct HelperLaunchSpec {
    pub helper: PathBuf,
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
    pub parent_timeout: Duration,
    pub startup_timeout: Duration,
    pub backup_grace: Duration,
}

impl HelperLaunchSpec {
    pub fn args(&self) -> Vec<OsString> {
        let mut args = vec![
            "--wait-pid".into(),
            self.wait_pid.to_string().into(),
            "--install-root".into(),
            self.install_root.clone().into_os_string(),
            "--staged-root".into(),
            self.staged_root.clone().into_os_string(),
            "--backup-root".into(),
            self.backup_root.clone().into_os_string(),
            "--executable-rel".into(),
            self.executable_rel.clone().into_os_string(),
            "--handshake".into(),
            self.handshake.clone().into_os_string(),
            "--result".into(),
            self.result.clone().into_os_string(),
            "--from-version".into(),
            self.from_version.clone().into(),
            "--to-version".into(),
            self.to_version.clone().into(),
            "--parent-timeout-ms".into(),
            self.parent_timeout.as_millis().to_string().into(),
            "--startup-timeout-ms".into(),
            self.startup_timeout.as_millis().to_string().into(),
            "--backup-grace-ms".into(),
            self.backup_grace.as_millis().to_string().into(),
        ];
        for arg in &self.launch_args {
            args.push("--launch-arg".into());
            args.push(arg.clone());
        }
        args
    }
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

fn ensure_dir_chain(base: &Path, relative: &[&str]) -> io::Result<PathBuf> {
    let mut current = base.to_path_buf();
    for name in relative {
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                    return Err(io::Error::other("Runner directory is not regular."));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(current)
}

pub fn launch_helper(
    spec: &HelperLaunchSpec,
    app_data: &Path,
    spawner: &dyn ProcessSpawner,
) -> Result<(), UpdateError> {
    let helper_meta = fs::symlink_metadata(&spec.helper)
        .map_err(|_| UpdateError::Helper("The update helper is missing.".into()))?;
    if is_link_or_reparse(&helper_meta) || !helper_meta.is_file() {
        return Err(UpdateError::Helper("The update helper is not regular.".into()));
    }
    if app_data.as_os_str().is_empty() || app_data.parent().is_none() {
        return Err(UpdateError::Helper("Invalid application data path.".into()));
    }
    let updates = ensure_dir_chain(app_data, &["updates"])
        .map_err(|_| UpdateError::Helper("The update runner directory is unavailable.".into()))?;
    let runner_base = ensure_dir_chain(&updates, &["runner"])
        .map_err(|_| UpdateError::Helper("The update runner directory is unavailable.".into()))?;
    let nonce = format!(
        "{:x}{:x}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos() as u64)
            ^ NONCE.fetch_add(1, Ordering::Relaxed)
    );
    let runner_dir = runner_base.join(&nonce);
    fs::create_dir(&runner_dir)
        .map_err(|_| UpdateError::Helper("The update runner directory could not be created.".into()))?;
    let helper_name = spec
        .helper
        .file_name()
        .ok_or_else(|| UpdateError::Helper("The update helper has no filename.".into()))?;
    let program = runner_dir.join(helper_name);
    let copy_result = (|| -> io::Result<()> {
        let mut input = fs::File::open(&spec.helper)?;
        let mut output = fs::OpenOptions::new().write(true).create_new(true).open(&program)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&program, fs::Permissions::from_mode(0o755));
        }
        Ok(())
    })();
    if copy_result.is_err() {
        let _ = fs::remove_dir_all(&runner_dir);
        return Err(UpdateError::Helper("The update helper could not be copied.".into()));
    }
    let args = spec.args();
    if spawner.spawn_detached(&program, &args, None).is_err() {
        let _ = fs::remove_dir_all(&runner_dir);
        return Err(UpdateError::Helper("The update helper could not be started.".into()));
    }
    Ok(())
}

static NONCE: AtomicU64 = AtomicU64::new(1);

pub(crate) fn launch_portable_activate(
    prepared: &crate::PreparedAppUpdate,
    context: &AppUpdateContext,
    spawner: &dyn ProcessSpawner,
) -> Result<(), UpdateError> {
    if prepared.backend() != "portable" {
        return Err(UpdateError::Helper("Unknown application update backend.".into()));
    }
    let Some(payload) = prepared.payload_ref::<PortablePrepared>() else {
        return Err(UpdateError::Helper("Portable update payload is missing.".into()));
    };
    if context.installed_version.to_string() != prepared.from_version()
        || context.target_version.to_string() != prepared.to_version()
    {
        return Err(UpdateError::Helper("Prepared update versions do not match the confirmation.".into()));
    }
    validate_data_migrations(&payload.package.data_migrations)?;
    let from = context.installed_version.to_string();
    let to = context.target_version.to_string();
    write_pending_migrations(
        &context.app_data,
        &from,
        &to,
        &payload.package.data_migrations,
        &[],
    )?;
    let nonce = format!(
        "{:x}{:x}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos() as u64)
            ^ NONCE.fetch_add(1, Ordering::Relaxed)
    );
    let helper = payload
        .installation
        .helper
        .clone()
        .ok_or_else(|| UpdateError::Helper("The update helper is missing.".into()))?;
    let install_root = payload
        .installation
        .install_root
        .clone()
        .ok_or_else(|| UpdateError::Helper("The installation folder is missing.".into()))?;
    let executable_rel = payload
        .installation
        .executable_rel
        .clone()
        .ok_or_else(|| UpdateError::Helper("The installation executable is missing.".into()))?;
    let backup_root = backup_root_for(&install_root, &nonce);
    let handshake = handshake_path(&context.app_data, &nonce);
    let result = result_record_path(&context.app_data);
    let spec = HelperLaunchSpec {
        helper,
        wait_pid: context.parent_pid,
        install_root,
        staged_root: payload.payload_root.clone(),
        backup_root,
        executable_rel,
        handshake,
        result,
        launch_args: context.launch_args.clone(),
        from_version: from,
        to_version: to,
        parent_timeout: Duration::from_secs(30),
        startup_timeout: Duration::from_secs(30),
        backup_grace: Duration::from_secs(60),
    };
    if let Err(error) = launch_helper(&spec, &context.app_data, spawner) {
        // Only the newly written pending declaration is removed on launch failure.
        let pending = pending_migrations_path(&context.app_data);
        if let Ok(metadata) = fs::symlink_metadata(&pending)
            && metadata.is_file()
            && !is_link_or_reparse(&metadata)
        {
            let _ = fs::remove_file(&pending);
        }
        return Err(error);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateResultOutcome {
    Updated,
    RolledBack,
    Aborted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateResultReason {
    Success,
    ParentStillRunning,
    MissingPayload,
    RenameFailed,
    LaunchFailed,
    HandshakeTimeout,
    StartupExited,
    RestoreFailed,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateResultRecord {
    pub schema: u32,
    pub outcome: UpdateResultOutcome,
    pub reason: UpdateResultReason,
    pub from_version: String,
    pub to_version: String,
}

impl UpdateResultRecord {
    pub fn notice_text(&self) -> Option<String> {
        match self.outcome {
            UpdateResultOutcome::Updated => Some(format!(
                "Utterlane Desktop {} is installed.",
                self.to_version
            )),
            UpdateResultOutcome::RolledBack => Some(format!(
                "Update failed. Previous version {} was restored.",
                self.from_version
            )),
            UpdateResultOutcome::Aborted => {
                Some("The update could not complete. The previous installation was preserved.".into())
            }
        }
    }
}

pub fn take_result_record(app_data: &Path) -> Option<UpdateResultRecord> {
    let path = result_record_path(app_data);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() || metadata.len() > 64 * 1024 {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    let parsed = serde_json::from_slice::<UpdateResultRecord>(&bytes).ok();
    let _ = fs::remove_file(&path);
    parsed.filter(|record| record.schema == 1)
}

pub(crate) fn _storage_marker(_: &SystemStorageProbe, _: &dyn StorageProbe) {}
