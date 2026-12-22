//! Declared, backed-up, transactional user-data migrations.
//!
//! A migration is only applied when the target release manifest declares it.
//! The coordinator snapshots every affected path into a durable backup first,
//! records a journal entry, works on a private copy and publishes atomically.
//! Backups are never deleted automatically.

use sha2::{Digest, Sha256};
use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationNotice {
    pub id: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingMigrations {
    pub schema: u32,
    pub from_version: String,
    pub to_version: String,
    #[serde(default)]
    pub app: Vec<MigrationNotice>,
    #[serde(default)]
    pub engine: Vec<MigrationNotice>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationFailure {
    pub schema: u32,
    pub from_version: String,
    pub to_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_id: Option<String>,
    pub message: String,
}

pub struct Migration {
    pub id: &'static str,
    pub introduced_in: &'static str,
    pub affected: fn(&Path) -> Vec<PathBuf>,
    pub apply: fn(&MigrationWorkspace) -> Result<(), String>,
}

pub const APP_MIGRATIONS: &[Migration] = &[];
pub const ENGINE_MIGRATIONS: &[Migration] = &[];

pub struct MigrationWorkspace {
    root: PathBuf,
    _temp: tempfile::TempDir,
}

impl MigrationWorkspace {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, relative: &Path) -> Result<PathBuf, String> {
        safe_relative(relative)
            .map(|relative| self.root.join(relative))
            .map_err(|error| error.to_string())
    }

    pub fn read(&self, relative: &Path) -> Result<Vec<u8>, String> {
        fs::read(self.path(relative)?).map_err(|error| error.to_string())
    }

    pub fn write(&self, relative: &Path, bytes: &[u8]) -> Result<(), String> {
        let path = self.path(relative)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(path, bytes).map_err(|error| error.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MigrationReport {
    pub completed: Vec<String>,
    pub backup_dir: Option<PathBuf>,
}

#[derive(Debug)]
pub enum MigrationError {
    Io(io::Error),
    Invalid(String),
    UnknownMigration(String),
    UndeclaredMigration(String),
    Apply { id: String, message: String },
    Recovery(String),
    InterruptedRestored(String),
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "migration storage: {error}"),
            Self::Invalid(message)
            | Self::UnknownMigration(message)
            | Self::UndeclaredMigration(message)
            | Self::Recovery(message)
            | Self::InterruptedRestored(message) => f.write_str(message),
            Self::Apply { id, message } => write!(f, "migration {id} failed: {message}"),
        }
    }
}

impl std::error::Error for MigrationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for MigrationError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn pending_migrations_path(root: &Path) -> PathBuf {
    root.join("updates/pending-migrations.json")
}

pub fn migration_failure_path(root: &Path) -> PathBuf {
    root.join("updates/migration-failure.json")
}

pub fn timestamp_now() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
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

fn real_root(root: &Path) -> Result<(), MigrationError> {
    if root.as_os_str().is_empty() || root.parent().is_none() {
        return Err(MigrationError::Invalid(
            "Refusing to migrate under a filesystem root.".into(),
        ));
    }
    let metadata = fs::symlink_metadata(root)?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(MigrationError::Invalid(
            "Application data root must be a regular directory.".into(),
        ));
    }
    Ok(())
}

fn safe_component(value: &str, label: &str) -> Result<(), MigrationError> {
    if value.is_empty()
        || value.len() > 128
        || value == "."
        || value == ".."
        || value.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '\0')
        })
    {
        return Err(MigrationError::Invalid(format!("Invalid {label}.")));
    }
    Ok(())
}

fn safe_version(value: &str) -> Result<(), MigrationError> {
    if value.is_empty()
        || value.len() > 128
        || value.trim() != value
        || value == "."
        || value == ".."
        || value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':' | '\0'))
    {
        return Err(MigrationError::Invalid("Invalid migration version.".into()));
    }
    Ok(())
}

fn safe_relative(path: &Path) -> Result<PathBuf, MigrationError> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(MigrationError::Invalid("Unsafe migration path.".into()));
    }
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if part.to_string_lossy().chars().any(|ch| ch.is_control() || matches!(ch, ':' | '\\')) {
                    return Err(MigrationError::Invalid("Unsafe migration path.".into()));
                }
                result.push(part);
            }
            _ => return Err(MigrationError::Invalid("Unsafe migration path.".into())),
        }
    }
    if result.as_os_str().is_empty() {
        return Err(MigrationError::Invalid("Unsafe migration path.".into()));
    }
    Ok(result)
}

fn validate_notice(notice: &MigrationNotice) -> Result<(), MigrationError> {
    let id = notice.id.as_bytes();
    let valid_id = !id.is_empty()
        && id.len() <= 64
        && matches!(id[0], b'a'..=b'z' | b'0'..=b'9')
        && id[1..].iter().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'.' | b'-' | b'_')
        });
    if !valid_id {
        return Err(MigrationError::Invalid(
            "Invalid migration declaration id.".into(),
        ));
    }
    if notice.summary.trim().is_empty()
        || notice.summary.trim() != notice.summary
        || notice.summary.chars().count() > 200
        || notice.summary.chars().any(char::is_control)
    {
        return Err(MigrationError::Invalid(
            "Invalid migration declaration summary.".into(),
        ));
    }
    Ok(())
}

fn validate_notices(notices: &[MigrationNotice], label: &str) -> Result<(), MigrationError> {
    let mut seen = std::collections::BTreeSet::new();
    for notice in notices {
        validate_notice(notice)?;
        if !seen.insert(notice.id.as_str()) {
            return Err(MigrationError::Invalid(format!(
                "Duplicate {label} migration declaration."
            )));
        }
    }
    Ok(())
}

fn validate_registry(registry: &[Migration]) -> Result<(), MigrationError> {
    let mut seen = std::collections::BTreeSet::new();
    for migration in registry {
        safe_component(migration.id, "migration id")?;
        safe_version(migration.introduced_in)?;
        if !seen.insert(migration.id) {
            return Err(MigrationError::Invalid(
                "Duplicate registered migration id.".into(),
            ));
        }
    }
    Ok(())
}

fn check_links_along(root: &Path, relative: &Path) -> Result<(), MigrationError> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(MigrationError::Invalid("Unsafe migration path.".into()));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) {
                    return Err(MigrationError::Invalid(
                        "Migration paths must not contain links.".into(),
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(MigrationError::Io(error)),
        }
    }
    Ok(())
}

fn ensure_dir(root: &Path, relative: &str) -> Result<PathBuf, MigrationError> {
    let rel = safe_relative(Path::new(relative))?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let Component::Normal(part) = component else {
            return Err(MigrationError::Invalid("Unsafe migration path.".into()));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                    return Err(MigrationError::Invalid(
                        "Migration path component is not a regular directory.".into(),
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
            }
            Err(error) => return Err(MigrationError::Io(error)),
        }
    }
    Ok(current)
}

fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), MigrationError> {
    let parent = path
        .parent()
        .ok_or_else(|| MigrationError::Invalid("Unwritable migration path.".into()))?;
    let file = tempfile::Builder::new()
        .prefix(".ut-migration-")
        .tempfile_in(parent)?;
    let mut file = file;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .map_err(|error| MigrationError::Io(error.error))?;
    sync_directory(parent);
    Ok(())
}

fn atomic_copy_file(source: &Path, destination: &Path) -> Result<(), MigrationError> {
    let parent = destination
        .parent()
        .ok_or_else(|| MigrationError::Invalid("Unwritable migration path.".into()))?;
    let mut input = File::open(source)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".ut-migration-")
        .tempfile_in(parent)?;
    io::copy(&mut input, &mut temp)?;
    temp.as_file().sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = temp.as_file().set_permissions(fs::Permissions::from_mode(0o644));
    }
    temp.persist(destination)
        .map_err(|error| MigrationError::Io(error.error))?;
    sync_directory(parent);
    Ok(())
}

fn read_regular_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, MigrationError> {
    let metadata = fs::symlink_metadata(path)?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(MigrationError::Invalid(
            "Migration input must be a regular file.".into(),
        ));
    }
    if metadata.len() > limit {
        return Err(MigrationError::Invalid("Migration input is too large.".into()));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(MigrationError::Invalid("Migration input is too large.".into()));
    }
    Ok(bytes)
}

fn read_pending(root: &Path) -> Result<Option<PendingMigrations>, MigrationError> {
    let relative = Path::new("updates/pending-migrations.json");
    check_links_along(root, relative)?;
    let path = pending_migrations_path(root);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_file() {
                return Err(MigrationError::Invalid(
                    "Pending migration declaration must be a regular file.".into(),
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(MigrationError::Io(error)),
    }
    let bytes = read_regular_bytes(&path, 1024 * 1024)?;
    let pending: PendingMigrations = serde_json::from_slice(&bytes)
        .map_err(|_| MigrationError::Invalid("Pending migration declaration is malformed.".into()))?;
    if pending.schema != 1 {
        return Err(MigrationError::Invalid(
            "Unsupported pending migration schema.".into(),
        ));
    }
    if pending.from_version.is_empty()
        || pending.to_version.is_empty()
        || pending.from_version.len() > 64
        || pending.to_version.len() > 64
    {
        return Err(MigrationError::Invalid(
            "Invalid pending migration versions.".into(),
        ));
    }
    validate_notices(&pending.app, "application")?;
    validate_notices(&pending.engine, "engine")?;
    Ok(Some(pending))
}

pub fn read_migration_failure(root: &Path) -> Option<MigrationFailure> {
    let path = migration_failure_path(root);
    let metadata = fs::symlink_metadata(&path).ok()?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() || metadata.len() > 64 * 1024 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice::<MigrationFailure>(&bytes)
        .ok()
        .filter(|failure| failure.schema == 1)
}

fn write_failure(root: &Path, failure: &MigrationFailure) -> Result<(), MigrationError> {
    let updates = ensure_dir(root, "updates")?;
    let bytes = serde_json::to_vec_pretty(failure)
        .map_err(|_| MigrationError::Invalid("Cannot serialize failure record.".into()))?;
    atomic_write(&updates.join("migration-failure.json"), &bytes)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct BackupEntry {
    path: String,
    kind: String,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct BackupManifest {
    schema: u32,
    #[serde(default)]
    from_version: String,
    #[serde(default)]
    to_version: String,
    entries: Vec<BackupEntry>,
}

fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn backup_data_path(backup_dir: &Path, relative: &Path) -> PathBuf {
    backup_dir.join("data").join(relative)
}

fn backup_path(
    root: &Path,
    backup_dir: &Path,
    relative: &Path,
    entries: &mut Vec<BackupEntry>,
) -> Result<(), MigrationError> {
    check_links_along(root, relative)?;
    let source = root.join(relative);
    let metadata = match fs::symlink_metadata(&source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            entries.push(BackupEntry {
                path: relative.to_string_lossy().replace('\\', "/"),
                kind: "missing".into(),
                bytes: 0,
                sha256: String::new(),
            });
            return Ok(());
        }
        Err(error) => return Err(MigrationError::Io(error)),
    };
    if is_link_or_reparse(&metadata) {
        return Err(MigrationError::Invalid(
            "Affected migration paths must not be links.".into(),
        ));
    }
    let path_str = relative.to_string_lossy().replace('\\', "/");
    if metadata.is_dir() {
        entries.push(BackupEntry {
            path: path_str,
            kind: "dir".into(),
            bytes: 0,
            sha256: String::new(),
        });
        let mut children: Vec<_> = fs::read_dir(&source)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<_, _>>()?;
        children.sort();
        for child in children {
            backup_path(root, backup_dir, &relative.join(child), entries)?;
        }
    } else if metadata.is_file() {
        let destination = backup_data_path(backup_dir, relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut source_file = File::open(&source)?;
        let mut destination_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let read = source_file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            total += read as u64;
            hasher.update(&buffer[..read]);
            destination_file.write_all(&buffer[..read])?;
        }
        destination_file.flush()?;
        destination_file.sync_all()?;
        entries.push(BackupEntry {
            path: path_str,
            kind: "file".into(),
            bytes: total,
            sha256: format!("{:x}", hasher.finalize()),
        });
    } else {
        return Err(MigrationError::Invalid(
            "Affected migration paths must be regular files or directories.".into(),
        ));
    }
    Ok(())
}

fn create_backup(
    root: &Path,
    backup_dir_name: &str,
    from_version: &str,
    to_version: &str,
    affected: &[PathBuf],
) -> Result<(PathBuf, BackupManifest), MigrationError> {
    let backups_root = ensure_dir(root, "backups")?;
    let mut name = backup_dir_name.to_string();
    let mut counter = 2u32;
    let backup_dir = loop {
        let candidate = backups_root.join(&name);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => {
                name = format!("{backup_dir_name}-{counter}");
                counter += 1;
                if counter > 100_000 {
                    return Err(MigrationError::Io(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "No unique backup directory name available.",
                    )));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&candidate)?;
                break candidate;
            }
            Err(error) => return Err(MigrationError::Io(error)),
        }
    };
    let mut entries = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for relative in affected {
        let relative = safe_relative(relative)?;
        let key = relative.to_string_lossy().replace('\\', "/");
        if !seen.insert(key) {
            return Err(MigrationError::Invalid(
                "Duplicate affected migration path.".into(),
            ));
        }
        backup_path(root, &backup_dir, &relative, &mut entries)?;
    }
    let manifest = BackupManifest {
        schema: 1,
        from_version: from_version.into(),
        to_version: to_version.into(),
        entries,
    };
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|_| MigrationError::Invalid("Cannot serialize backup manifest.".into()))?;
    atomic_write(&backup_dir.join("backup.json"), &bytes)?;
    Ok((backup_dir, manifest))
}

fn check_no_links_under(base: &Path, relative: &Path) -> Result<(), MigrationError> {
    let mut current = base.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(MigrationError::Recovery(
                "Unsafe migration backup path.".into(),
            ));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) {
                    return Err(MigrationError::Recovery(
                        "Migration backup path contains a link.".into(),
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(MigrationError::Recovery(
                    "Migration backup path is unreadable.".into(),
                ))
            }
        }
    }
    Ok(())
}

fn hash_regular_file(path: &Path, expected_bytes: u64) -> Result<String, MigrationError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| MigrationError::Recovery("Migration backup payload is missing.".into()))?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(MigrationError::Recovery(
            "Migration backup payload must be a regular file.".into(),
        ));
    }
    if metadata.len() != expected_bytes {
        return Err(MigrationError::Recovery(
            "Migration backup payload size does not match its manifest.".into(),
        ));
    }
    let mut file = File::open(path)
        .map_err(|_| MigrationError::Recovery("Migration backup payload is unreadable.".into()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| MigrationError::Recovery("Migration backup payload is unreadable.".into()))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > expected_bytes {
            return Err(MigrationError::Recovery(
                "Migration backup payload is larger than its manifest.".into(),
            ));
        }
        hasher.update(&buffer[..read]);
    }
    if total != expected_bytes {
        return Err(MigrationError::Recovery(
            "Migration backup payload size does not match its manifest.".into(),
        ));
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Parse and verify the complete backup manifest and every referenced payload
/// before a workspace is seeded or an original file is restored.
fn load_verified_backup(root: &Path, backup_dir: &Path) -> Result<BackupManifest, MigrationError> {
    real_root(root)?;
    let canonical_root = root
        .canonicalize()
        .map_err(|_| MigrationError::Recovery("Application data root is unavailable.".into()))?;
    let backups_root = root.join("backups");
    let backups_meta = fs::symlink_metadata(&backups_root)
        .map_err(|_| MigrationError::Recovery("Migration backups store is missing.".into()))?;
    if is_link_or_reparse(&backups_meta) || !backups_meta.is_dir() {
        return Err(MigrationError::Recovery(
            "Migration backups store is unsafe.".into(),
        ));
    }
    let canonical_backups = backups_root
        .canonicalize()
        .map_err(|_| MigrationError::Recovery("Migration backups store is unavailable.".into()))?;
    if canonical_backups.parent() != Some(canonical_root.as_path()) {
        return Err(MigrationError::Recovery(
            "Migration backups store escaped application data.".into(),
        ));
    }
    let metadata = fs::symlink_metadata(backup_dir)
        .map_err(|_| MigrationError::Recovery("Migration backup directory is missing.".into()))?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(MigrationError::Recovery(
            "Migration backup directory is missing or unsafe.".into(),
        ));
    }
    let canonical_backup = backup_dir.canonicalize().map_err(|_| {
        MigrationError::Recovery("Migration backup directory is unavailable.".into())
    })?;
    if canonical_backup == canonical_backups || !canonical_backup.starts_with(&canonical_backups) {
        return Err(MigrationError::Recovery(
            "Migration backup directory is outside the backups store.".into(),
        ));
    }
    let relative_backup = canonical_backup
        .strip_prefix(&canonical_backups)
        .map_err(|_| MigrationError::Recovery("Migration backup directory is outside the backups store.".into()))?;
    check_no_links_under(&canonical_backups, relative_backup)?;
    let manifest_path = canonical_backup.join("backup.json");
    let manifest_meta = fs::symlink_metadata(&manifest_path).map_err(|_| {
        MigrationError::Recovery("Migration backup manifest is missing.".into())
    })?;
    if is_link_or_reparse(&manifest_meta) || !manifest_meta.is_file() {
        return Err(MigrationError::Recovery(
            "Migration backup manifest must be a regular file.".into(),
        ));
    }
    let bytes = read_regular_bytes(&manifest_path, 8 * 1024 * 1024)
        .map_err(|_| MigrationError::Recovery("Migration backup manifest is unreadable.".into()))?;
    let manifest: BackupManifest = serde_json::from_slice(&bytes)
        .map_err(|_| MigrationError::Recovery("Migration backup manifest is malformed.".into()))?;
    if manifest.schema != 1 {
        return Err(MigrationError::Recovery(
            "Unsupported migration backup manifest.".into(),
        ));
    }
    if manifest.entries.is_empty() {
        return Err(MigrationError::Recovery(
            "Migration backup manifest is empty.".into(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in &manifest.entries {
        let relative = safe_relative(Path::new(&entry.path))
            .map_err(|_| MigrationError::Recovery("Unsafe migration backup path.".into()))?;
        let key = relative.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if !seen.insert(key) {
            return Err(MigrationError::Recovery(
                "Duplicate migration backup path.".into(),
            ));
        }
        let data_relative = Path::new("data").join(&relative);
        match entry.kind.as_str() {
            "file" => {
                if !valid_sha256_hex(&entry.sha256) {
                    return Err(MigrationError::Recovery(
                        "Invalid migration backup file digest.".into(),
                    ));
                }
                check_no_links_under(&canonical_backup, &data_relative)?;
                let source = canonical_backup.join(&data_relative);
                let canonical_source = source.canonicalize().map_err(|_| {
                    MigrationError::Recovery("Migration backup payload is missing.".into())
                })?;
                if canonical_source == canonical_backup
                    || !canonical_source.starts_with(&canonical_backup)
                {
                    return Err(MigrationError::Recovery(
                        "Migration backup payload escaped its backup directory.".into(),
                    ));
                }
                let digest = hash_regular_file(&canonical_source, entry.bytes)?;
                if digest != entry.sha256 {
                    return Err(MigrationError::Recovery(
                        "Migration backup payload hash does not match its manifest.".into(),
                    ));
                }
            }
            "dir" => {
                if entry.bytes != 0 || !entry.sha256.is_empty() {
                    return Err(MigrationError::Recovery(
                        "Invalid migration backup directory entry.".into(),
                    ));
                }
                check_no_links_under(&canonical_backup, &data_relative)?;
                let source = canonical_backup.join(&data_relative);
                match fs::symlink_metadata(&source) {
                    Ok(meta) if meta.is_dir() && !is_link_or_reparse(&meta) => {}
                    Ok(_) => {
                        return Err(MigrationError::Recovery(
                            "Migration backup directory entry is not a directory.".into(),
                        ))
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => {
                        return Err(MigrationError::Recovery(
                            "Migration backup directory entry is unreadable.".into(),
                        ))
                    }
                }
            }
            "missing" => {
                if entry.bytes != 0 || !entry.sha256.is_empty() {
                    return Err(MigrationError::Recovery(
                        "Invalid migration backup missing entry.".into(),
                    ));
                }
                check_no_links_under(&canonical_backup, &data_relative)?;
                let source = canonical_backup.join(&data_relative);
                match fs::symlink_metadata(&source) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    _ => {
                        return Err(MigrationError::Recovery(
                            "Migration backup has an unexpected payload for a missing entry.".into(),
                        ))
                    }
                }
            }
            _ => {
                return Err(MigrationError::Recovery(
                    "Unknown migration backup entry kind.".into(),
                ))
            }
        }
    }
    Ok(manifest)
}

fn restore_backup(
    root: &Path,
    backup_dir: &Path,
    manifest: &BackupManifest,
    created: &[String],
) -> Result<(), MigrationError> {
    let backup_dir = backup_dir.canonicalize().map_err(|_| {
        MigrationError::Recovery("Migration backup directory is missing.".into())
    })?;
    for relative in created {
        let relative = safe_relative(Path::new(relative))
            .map_err(|_| MigrationError::Recovery("Unsafe created-file record.".into()))?;
        check_links_along(root, &relative)
            .map_err(|_| MigrationError::Recovery("Created migration path is unsafe.".into()))?;
        let path = root.join(&relative);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() && !is_link_or_reparse(&metadata) => {
                let _ = fs::remove_file(&path);
                if let Some(parent) = path.parent() {
                    sync_directory(parent);
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(MigrationError::Io(error)),
        }
    }
    for entry in &manifest.entries {
        let relative = safe_relative(Path::new(&entry.path))
            .map_err(|_| MigrationError::Recovery("Unsafe migration backup path.".into()))?;
        check_links_along(root, &relative)
            .map_err(|_| MigrationError::Recovery("Migration restore path is unsafe.".into()))?;
        let destination = root.join(&relative);
        match entry.kind.as_str() {
            "missing" => {
                if let Ok(metadata) = fs::symlink_metadata(&destination)
                    && metadata.is_file()
                    && !is_link_or_reparse(&metadata)
                {
                    let _ = fs::remove_file(&destination);
                    if let Some(parent) = destination.parent() {
                        sync_directory(parent);
                    }
                }
            }
            "dir" => {
                fs::create_dir_all(&destination)
                    .map_err(|_| MigrationError::Recovery("Migration backup restore failed.".into()))?;
            }
            "file" => {
                if let Ok(metadata) = fs::symlink_metadata(&destination)
                    && (is_link_or_reparse(&metadata) || !metadata.is_file())
                {
                    return Err(MigrationError::Recovery(
                        "Migration restore destination is not a regular file.".into(),
                    ));
                }
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent).map_err(|_| {
                        MigrationError::Recovery("Migration backup restore failed.".into())
                    })?;
                }
                let source = backup_data_path(&backup_dir, &relative);
                atomic_copy_file(&source, &destination)
                    .map_err(|_| MigrationError::Recovery("Migration backup restore failed.".into()))?;
            }
            _ => {
                return Err(MigrationError::Recovery(
                    "Unknown migration backup entry kind.".into(),
                ));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum JournalKind {
    App,
    Engine,
}

impl Default for JournalKind {
    fn default() -> Self {
        Self::App
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum JournalStatus {
    Running,
    Completed,
    Committed,
    Failed,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct JournalEntry {
    #[serde(default)]
    kind: JournalKind,
    id: String,
    introduced_in: String,
    from_version: String,
    to_version: String,
    status: JournalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    created: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engine_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    restore_pending: bool,
}

fn engine_entry_matches(entry: &JournalEntry, from_version: &str, to_version: &str) -> bool {
    entry.kind == JournalKind::Engine
        && entry.from_version == from_version
        && entry.to_version == to_version
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Journal {
    #[serde(default = "journal_schema")]
    schema: u32,
    #[serde(default)]
    entries: Vec<JournalEntry>,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            schema: journal_schema(),
            entries: Vec::new(),
        }
    }
}

fn journal_schema() -> u32 {
    1
}

fn journal_path(root: &Path) -> PathBuf {
    root.join("migrations/journal.json")
}

fn load_journal(root: &Path) -> Result<Journal, MigrationError> {
    let relative = Path::new("migrations/journal.json");
    if let Err(MigrationError::Invalid(_)) = check_links_along(root, relative) {
        return Err(MigrationError::Recovery(
            "Migration journal path is unsafe.".into(),
        ));
    }
    let path = journal_path(root);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Journal::default()),
        Err(error) => return Err(MigrationError::Io(error)),
    };
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(MigrationError::Recovery(
            "Migration journal is not a regular file.".into(),
        ));
    }
    let bytes = read_regular_bytes(&path, 4 * 1024 * 1024)
        .map_err(|_| MigrationError::Recovery("Migration journal is unreadable.".into()))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| MigrationError::Recovery("Migration journal is malformed.".into()))?;
    if let Some(array) = value.as_array() {
        let entries: Vec<JournalEntry> = serde_json::from_value(serde_json::Value::Array(array.clone()))
            .map_err(|_| MigrationError::Recovery("Migration journal is malformed.".into()))?;
        return Ok(Journal { schema: 1, entries });
    }
    let journal: Journal = serde_json::from_value(value)
        .map_err(|_| MigrationError::Recovery("Migration journal is malformed.".into()))?;
    if journal.schema != 1 {
        return Err(MigrationError::Recovery(
            "Unsupported migration journal schema.".into(),
        ));
    }
    Ok(journal)
}

#[cfg(any(test, feature = "controller-test-fixtures"))]
thread_local! {
    static JOURNAL_SAVE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static JOURNAL_SAVE_FAIL_ON: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "controller-test-fixtures")]
pub fn set_journal_save_fault_for_test(fail_on: Option<usize>) {
    JOURNAL_SAVE_CALLS.with(|calls| calls.set(0));
    JOURNAL_SAVE_FAIL_ON.with(|fail| fail.set(fail_on));
}

fn save_journal(root: &Path, journal: &Journal) -> Result<(), MigrationError> {
    #[cfg(any(test, feature = "controller-test-fixtures"))]
    {
        let call = JOURNAL_SAVE_CALLS.with(|calls| {
            let next = calls.get() + 1;
            calls.set(next);
            next
        });
        if JOURNAL_SAVE_FAIL_ON.with(|fail| fail.get()) == Some(call) {
            return Err(MigrationError::Io(io::Error::other(
                "injected journal save failure",
            )));
        }
    }
    let dir = ensure_dir(root, "migrations")?;
    let bytes = serde_json::to_vec_pretty(journal)
        .map_err(|_| MigrationError::Invalid("Cannot serialize migration journal.".into()))?;
    atomic_write(&dir.join("journal.json"), &bytes)
}

fn backup_relative(root: &Path, backup_dir: &Path) -> String {
    backup_dir
        .strip_prefix(root)
        .unwrap_or(backup_dir)
        .to_string_lossy()
        .replace('\\', "/")
}

fn backup_absolute(root: &Path, stored: &str) -> PathBuf {
    let path = Path::new(stored);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn write_workspace_from_backup(
    workspace_root: &Path,
    backup_dir: &Path,
    manifest: &BackupManifest,
) -> Result<(), MigrationError> {
    let backup_dir = backup_dir.canonicalize().map_err(|_| {
        MigrationError::Recovery("Migration backup directory is missing.".into())
    })?;
    for entry in &manifest.entries {
        let relative = safe_relative(Path::new(&entry.path))?;
        let destination = workspace_root.join(&relative);
        match entry.kind.as_str() {
            "missing" => {}
            "dir" => {
                fs::create_dir_all(&destination).map_err(|_| {
                    MigrationError::Recovery("Migration backup workspace copy failed.".into())
                })?;
            }
            "file" => {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent).map_err(|_| {
                        MigrationError::Recovery("Migration backup workspace copy failed.".into())
                    })?;
                }
                let source = backup_data_path(&backup_dir, &relative);
                fs::copy(&source, &destination).map_err(|_| {
                    MigrationError::Recovery("Migration backup workspace copy failed.".into())
                })?;
            }
            _ => {
                return Err(MigrationError::Recovery(
                    "Unknown migration backup entry kind.".into(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_affected(root: &Path, affected: &[PathBuf]) -> Result<Vec<PathBuf>, MigrationError> {
    let mut result = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for relative in affected {
        let relative = safe_relative(relative)?;
        let first = relative
            .components()
            .next()
            .and_then(|component| match component {
                Component::Normal(part) => part.to_str(),
                _ => None,
            });
        if matches!(first, Some("backups" | "updates" | "engines" | "migrations")) {
            return Err(MigrationError::Invalid(
                "Affected migration paths cannot target reserved application directories.".into(),
            ));
        }
        check_links_along(root, &relative)?;
        let key = relative.to_string_lossy().replace('\\', "/");
        if !seen.insert(key) {
            return Err(MigrationError::Invalid(
                "Duplicate affected migration path.".into(),
            ));
        }
        result.push(relative);
    }
    Ok(result)
}

fn collect_workspace_files(
    root: &Path,
    directory: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), MigrationError> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if is_link_or_reparse(&metadata) {
            return Err(MigrationError::Invalid(
                "Migration output contains a link.".into(),
            ));
        }
        if metadata.is_dir() {
            collect_workspace_files(root, &path, out)?;
        } else if metadata.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(|_| MigrationError::Invalid("Migration output escaped its workspace.".into()))?;
            out.push(relative.to_path_buf());
        } else {
            return Err(MigrationError::Invalid(
                "Migration output contains a special file.".into(),
            ));
        }
    }
    Ok(())
}

fn restore_journal_entry(
    root: &Path,
    journal: &Journal,
    index: usize,
) -> Result<(), MigrationError> {
    let entry = journal.entries.get(index).ok_or_else(|| {
        MigrationError::Recovery("Migration journal entry is missing.".into())
    })?;
    let stored = entry.backup_dir.as_deref().ok_or_else(|| {
        MigrationError::Recovery("Interrupted migration has no backup record.".into())
    })?;
    let backup_dir = backup_absolute(root, stored);
    let manifest = load_verified_backup(root, &backup_dir)?;
    restore_backup(root, &backup_dir, &manifest, &entry.created)
}

/// Retry any restore left pending by an earlier failure before any new backup
/// or data mutation begins.
fn retry_pending_restores(root: &Path, journal: &mut Journal) -> Result<(), MigrationError> {
    let pending: Vec<usize> = journal
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.restore_pending.then_some(index))
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    let mut failed = false;
    for index in pending.into_iter().rev() {
        match restore_journal_entry(root, journal, index) {
            Ok(()) => {
                journal.entries[index].restore_pending = false;
                journal.entries[index].status = JournalStatus::Failed;
                if journal.entries[index].error.as_deref().is_none_or(|error| error.is_empty()) {
                    journal.entries[index].error =
                        Some("Previous migration restore completed on retry.".into());
                }
            }
            Err(_) => {
                journal.entries[index].restore_pending = true;
                journal.entries[index].status = JournalStatus::Failed;
                failed = true;
            }
        }
    }
    let saved = save_journal(root, journal).is_ok();
    if failed || !saved {
        return Err(MigrationError::Recovery(
            "A pending migration restore could not be completed; the original backup is preserved.".into(),
        ));
    }
    Ok(())
}

/// Mark a batch as pending restore before touching originals, then restore in
/// reverse order. Every journal persistence step is checked: restoration must
/// never claim completion while the durable journal still records a pending
/// restore that a later startup would replay over newer data.
fn rollback_entry_indices(
    root: &Path,
    journal: &mut Journal,
    indices: &[usize],
    message: &str,
) -> Result<(), MigrationError> {
    if indices.is_empty() {
        return Ok(());
    }
    for &index in indices {
        if let Some(entry) = journal.entries.get_mut(index) {
            entry.status = JournalStatus::Failed;
            entry.error = Some(message.into());
            entry.restore_pending = true;
        }
    }
    if save_journal(root, journal).is_err() {
        // Do not touch originals until the pending marker is durable; otherwise a
        // later startup cannot tell that restored data belongs to a rollback.
        return Err(MigrationError::Recovery(
            "Migration restore could not be recorded; the original backup is preserved.".into(),
        ));
    }
    let mut failed = false;
    let mut journal_persisted = true;
    for &index in indices.iter().rev() {
        match restore_journal_entry(root, journal, index) {
            Ok(()) => {
                journal.entries[index].restore_pending = false;
                if save_journal(root, journal).is_err() {
                    journal_persisted = false;
                }
            }
            Err(_) => {
                journal.entries[index].restore_pending = true;
                journal.entries[index].error = Some(message.into());
                failed = true;
                if save_journal(root, journal).is_err() {
                    journal_persisted = false;
                }
            }
        }
    }
    if failed || !journal_persisted {
        Err(MigrationError::Recovery(
            "Automatic migration restore failed; original backup is preserved.".into(),
        ))
    } else {
        Ok(())
    }
}

fn fail_batch(
    root: &Path,
    journal: &mut Journal,
    indices: &[usize],
    id: &str,
    from_version: &str,
    to_version: &str,
    message: &str,
) -> MigrationError {
    let restore = rollback_entry_indices(root, journal, indices, message);
    let _ = write_failure(
        root,
        &MigrationFailure {
            schema: 1,
            from_version: from_version.into(),
            to_version: to_version.into(),
            migration_id: Some(id.into()),
            message: message.into(),
        },
    );
    match restore {
        Ok(()) => MigrationError::Apply {
            id: id.into(),
            message: message.into(),
        },
        Err(_) => MigrationError::Recovery(
            "Automatic migration restore failed; original backup is preserved.".into(),
        ),
    }
}

fn handle_setup_failure(
    root: &Path,
    journal: &mut Journal,
    current_indices: &[usize],
    id: &str,
    from_version: &str,
    to_version: &str,
    message: &str,
    original: MigrationError,
) -> MigrationError {
    if current_indices.is_empty() {
        original
    } else {
        fail_batch(
            root,
            journal,
            current_indices,
            id,
            from_version,
            to_version,
            message,
        )
    }
}

fn parse_migration_version(value: &str) -> Option<(u64, u64, u64)> {
    fn component(part: &str) -> Option<u64> {
        if part.is_empty()
            || !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        part.parse().ok()
    }
    let mut parts = value.split('.');
    let (Some(major), Some(minor), Some(patch), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    Some((component(major)?, component(minor)?, component(patch)?))
}

fn select_migrations<'a>(
    run: &RunDeclarations<'a>,
) -> Result<Vec<&'a Migration>, MigrationError> {
    validate_registry(run.registry)?;
    validate_notices(run.declared, "target")?;
    let declared_ids: std::collections::BTreeSet<&str> =
        run.declared.iter().map(|notice| notice.id.as_str()).collect();
    let registered_by_id: std::collections::BTreeMap<&str, &Migration> = run
        .registry
        .iter()
        .map(|migration| (migration.id, migration))
        .collect();
    let mut selected = Vec::new();
    if run.app_range {
        let from = parse_migration_version(run.from_version)
            .ok_or_else(|| MigrationError::Invalid("Invalid migration version.".into()))?;
        let to = parse_migration_version(run.to_version)
            .ok_or_else(|| MigrationError::Invalid("Invalid migration version.".into()))?;
        for (index, migration) in run.registry.iter().enumerate() {
            let introduced = parse_migration_version(migration.introduced_in).ok_or_else(|| {
                MigrationError::Invalid("Invalid migration version.".into())
            })?;
            if introduced > from && introduced <= to {
                selected.push((migration, index, introduced));
            }
        }
        selected.sort_by(|left, right| left.2.cmp(&right.2).then(left.1.cmp(&right.1)));
    } else {
        for (index, migration) in run.registry.iter().enumerate() {
            if migration.introduced_in == run.to_version {
                selected.push((migration, index, (0, 0, 0)));
            }
        }
    }
    let selected_ids: std::collections::BTreeSet<&str> =
        selected.iter().map(|(migration, _, _)| migration.id).collect();
    for (migration, _, _) in &selected {
        if !declared_ids.contains(migration.id) {
            return Err(MigrationError::UndeclaredMigration(format!(
                "Registered migration {} is not declared by the target release.",
                migration.id
            )));
        }
    }
    for notice in run.declared {
        let Some(migration) = registered_by_id.get(notice.id.as_str()) else {
            return Err(MigrationError::UnknownMigration(format!(
                "Declared migration {} has no registered implementation.",
                notice.id
            )));
        };
        if !selected_ids.contains(migration.id) {
            return Err(MigrationError::UnknownMigration(format!(
                "Declared migration {} belongs to a different target version.",
                notice.id
            )));
        }
    }
    Ok(selected.into_iter().map(|(migration, _, _)| migration).collect())
}

struct RunDeclarations<'a> {
    root: &'a Path,
    from_version: &'a str,
    to_version: &'a str,
    declared: &'a [MigrationNotice],
    registry: &'a [Migration],
    timestamp: &'a str,
    remove_pending: bool,
    app_range: bool,
    handshake: Option<&'a Path>,
    engine_id: Option<&'a str>,
}

fn run_declared(run: RunDeclarations<'_>) -> Result<MigrationReport, MigrationError> {
    let root = run.root;
    real_root(root)?;
    safe_version(run.from_version)?;
    safe_version(run.to_version)?;
    safe_component(run.timestamp, "migration timestamp")?;
    let ordered = select_migrations(&run)?;
    let mut journal = load_journal(root)?;
    retry_pending_restores(root, &mut journal)?;

    if !run.app_range {
        let selected_ids: std::collections::BTreeSet<&str> =
            ordered.iter().map(|migration| migration.id).collect();
        if let Some(running_index) = journal.entries.iter().position(|entry| {
            engine_entry_matches(entry, run.from_version, run.to_version)
                && entry.status == JournalStatus::Running
                && selected_ids.contains(entry.id.as_str())
        }) {
            // Every completed or running uncommitted engine migration for this
            // target version belongs to the rollback set, even when it came from
            // an earlier attempt. Committed entries and other kinds are retired.
            let indices: Vec<usize> = journal
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    engine_entry_matches(entry, run.from_version, run.to_version)
                        && matches!(entry.status, JournalStatus::Completed | JournalStatus::Running)
                })
                .map(|(index, _)| index)
                .collect();
            let message = "An interrupted migration batch was restored from backup.";
            let running_id = journal.entries[running_index].id.clone();
            let restore = rollback_entry_indices(root, &mut journal, &indices, message);
            match restore {
                Ok(()) => {
                    let _ = write_failure(
                        root,
                        &MigrationFailure {
                            schema: 1,
                            from_version: run.from_version.into(),
                            to_version: run.to_version.into(),
                            migration_id: Some(running_id),
                            message: "An interrupted migration was restored from backup.".into(),
                        },
                    );
                    return Err(MigrationError::InterruptedRestored(
                        "An interrupted migration was restored from its backup.".into(),
                    ));
                }
                Err(error) => {
                    let _ = write_failure(
                        root,
                        &MigrationFailure {
                            schema: 1,
                            from_version: run.from_version.into(),
                            to_version: run.to_version.into(),
                            migration_id: Some(running_id),
                            message: "An interrupted migration could not be restored; original backup is preserved.".into(),
                        },
                    );
                    return Err(error);
                }
            }
        }
    }

    if ordered.is_empty() {
        if run.remove_pending {
            remove_pending(root)?;
        }
        return Ok(MigrationReport {
            completed: Vec::new(),
            backup_dir: None,
        });
    }
    let last_id = ordered.last().map(|migration| migration.id).unwrap_or("");
    let mut completed = Vec::new();
    let mut last_backup = None;
    let mut current_indices: Vec<usize> = Vec::new();
    let run_kind = if run.app_range {
        JournalKind::App
    } else {
        JournalKind::Engine
    };
    for migration in &ordered {
        let existing_index = journal
            .entries
            .iter()
            .position(|entry| {
                entry.kind == run_kind
                    && entry.id == migration.id
                    && entry.from_version == run.from_version
                    && entry.to_version == run.to_version
                    && entry.status == JournalStatus::Committed
            })
            .or_else(|| {
                journal.entries.iter().position(|entry| {
                    entry.kind == run_kind
                        && entry.id == migration.id
                        && entry.from_version == run.from_version
                        && entry.to_version == run.to_version
                        && entry.status == JournalStatus::Completed
                })
            });
        if let Some(index) = existing_index {
            if journal.entries[index].status == JournalStatus::Completed
                && !run.app_range
                && !current_indices.contains(&index)
            {
                // An engine retry adopts uncommitted entries completed by an
                // earlier attempt; committed migrations are retired and skipped.
                current_indices.push(index);
            }
            completed.push(migration.id.to_string());
            continue;
        }
        let affected = match validate_affected(root, &(migration.affected)(root)) {
            Ok(affected) => affected,
            Err(error) => {
                return Err(handle_setup_failure(
                    root,
                    &mut journal,
                    &current_indices,
                    migration.id,
                    run.from_version,
                    run.to_version,
                    "Migration setup failed; original data was restored.",
                    error,
                ))
            }
        };
        if affected.is_empty() {
            let empty = MigrationError::Invalid(format!(
                "Migration {} declares no affected paths.",
                migration.id
            ));
            return Err(handle_setup_failure(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration setup failed; original data was restored.",
                empty,
            ));
        }
        let backup_name = format!("{}-{}", run.timestamp, run.from_version);
        let (backup_dir, _) = match create_backup(
            root,
            &backup_name,
            run.from_version,
            run.to_version,
            &affected,
        ) {
            Ok(backup) => backup,
            Err(error) => {
                return Err(handle_setup_failure(
                    root,
                    &mut journal,
                    &current_indices,
                    migration.id,
                    run.from_version,
                    run.to_version,
                    "Migration backup failed; original data was restored.",
                    error,
                ))
            }
        };
        let manifest = match load_verified_backup(root, &backup_dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                return Err(handle_setup_failure(
                    root,
                    &mut journal,
                    &current_indices,
                    migration.id,
                    run.from_version,
                    run.to_version,
                    "Migration backup verification failed; original data was restored.",
                    error,
                ))
            }
        };
        last_backup = Some(backup_dir.clone());
        let entry = JournalEntry {
            kind: run_kind,
            id: migration.id.into(),
            introduced_in: migration.introduced_in.into(),
            from_version: run.from_version.into(),
            to_version: run.to_version.into(),
            status: JournalStatus::Running,
            backup_dir: Some(backup_relative(root, &backup_dir)),
            error: None,
            created: Vec::new(),
            batch: Some(run.timestamp.into()),
            engine_id: if run.app_range {
                None
            } else {
                run.engine_id.map(str::to_owned)
            },
            restore_pending: false,
        };
        let index = journal.entries.len();
        journal.entries.push(entry);
        current_indices.push(index);
        if save_journal(root, &journal).is_err() {
            return Err(fail_batch(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration journal could not be recorded; original data was restored.",
            ));
        }
        let updates = ensure_dir(root, "updates")?;
        let workspace = match tempfile::Builder::new()
            .prefix(".migration-workspace-")
            .tempdir_in(&updates)
        {
            Ok(workspace) => workspace,
            Err(_) => {
                return Err(fail_batch(
                    root,
                    &mut journal,
                    &current_indices,
                    migration.id,
                    run.from_version,
                    run.to_version,
                    "Migration workspace could not be created; original data was restored.",
                ))
            }
        };
        if write_workspace_from_backup(workspace.path(), &backup_dir, &manifest).is_err() {
            return Err(fail_batch(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration workspace copy failed; original data was restored.",
            ));
        }
        let migration_workspace = MigrationWorkspace {
            root: workspace.path().to_path_buf(),
            _temp: workspace,
        };
        if (migration.apply)(&migration_workspace).is_err() {
            return Err(fail_batch(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration failed; original data was restored.",
            ));
        }
        let mut missing_original = false;
        for backup_entry in manifest.entries.iter().filter(|entry| entry.kind == "file") {
            let relative = PathBuf::from(&backup_entry.path);
            match fs::symlink_metadata(migration_workspace.root.join(&relative)) {
                Ok(metadata) if metadata.is_file() && !is_link_or_reparse(&metadata) => {}
                _ => {
                    missing_original = true;
                    break;
                }
            }
        }
        if missing_original {
            return Err(fail_batch(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration would remove original user data; original data was restored.",
            ));
        }
        let mut publish = Vec::new();
        for relative in &affected {
            let source = migration_workspace.root.join(relative);
            match fs::symlink_metadata(&source) {
                Ok(metadata) if metadata.is_file() && !is_link_or_reparse(&metadata) => {
                    publish.push(relative.clone());
                }
                Ok(metadata) if metadata.is_dir() && !is_link_or_reparse(&metadata) => {
                    let mut files = Vec::new();
                    if collect_workspace_files(&migration_workspace.root, &source, &mut files)
                        .is_err()
                    {
                        return Err(fail_batch(
                            root,
                            &mut journal,
                            &current_indices,
                            migration.id,
                            run.from_version,
                            run.to_version,
                            "Migration output contains unsafe files; original data was restored.",
                        ));
                    }
                    publish.extend(files);
                }
                Ok(_) => {
                    return Err(fail_batch(
                        root,
                        &mut journal,
                        &current_indices,
                        migration.id,
                        run.from_version,
                        run.to_version,
                        "Migration output has an unsupported file type; original data was restored.",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let key = relative.to_string_lossy().replace('\\', "/");
                    let was_file = manifest
                        .entries
                        .iter()
                        .any(|entry| entry.path == key && entry.kind == "file");
                    if was_file {
                        return Err(fail_batch(
                            root,
                            &mut journal,
                            &current_indices,
                            migration.id,
                            run.from_version,
                            run.to_version,
                            "Migration removed an original file; original data was restored.",
                        ));
                    }
                }
                Err(error) => return Err(MigrationError::Io(error)),
            }
        }
        publish.sort();
        publish.dedup();
        let original_files: std::collections::BTreeSet<String> = manifest
            .entries
            .iter()
            .filter(|entry| entry.kind == "file")
            .map(|entry| entry.path.clone())
            .collect();
        let planned_new: Vec<String> = publish
            .iter()
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .filter(|path| !original_files.contains(path))
            .collect();
        journal.entries[index].created = planned_new;
        if save_journal(root, &journal).is_err() {
            return Err(fail_batch(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration journal update failed; original data was restored.",
            ));
        }
        let mut publish_error = false;
        for relative in &publish {
            let source = migration_workspace.root.join(relative);
            let destination = root.join(relative);
            let result = (|| -> Result<(), MigrationError> {
                if let Some(parent) = destination.parent() {
                    let parent_rel = parent
                        .strip_prefix(root)
                        .map_err(|_| MigrationError::Invalid("Unsafe publish path.".into()))?;
                    check_links_along(root, parent_rel)?;
                    fs::create_dir_all(parent)?;
                }
                if let Ok(metadata) = fs::symlink_metadata(&destination)
                    && (is_link_or_reparse(&metadata) || !metadata.is_file())
                {
                    return Err(MigrationError::Invalid(
                        "Publish destination is not a regular file.".into(),
                    ));
                }
                atomic_copy_file(&source, &destination)
            })();
            if result.is_err() {
                publish_error = true;
                break;
            }
        }
        if publish_error {
            return Err(fail_batch(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration publish failed; original data was restored.",
            ));
        }
        journal.entries[index].status = JournalStatus::Completed;
        journal.entries[index].error = None;
        journal.entries[index].restore_pending = false;
        if save_journal(root, &journal).is_err() {
            return Err(fail_batch(
                root,
                &mut journal,
                &current_indices,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration journal update failed; original data was restored.",
            ));
        }
        completed.push(migration.id.to_string());
    }
    if let Some(handshake) = run.handshake
        && write_commit_marker(root, run.from_version, run.to_version, run.timestamp, handshake)
            .is_err()
    {
        return Err(fail_batch(
            root,
            &mut journal,
            &current_indices,
            last_id,
            run.from_version,
            run.to_version,
            "Migration commit could not be recorded; original data was restored.",
        ));
    }
    if run.remove_pending
        && let Err(_) = remove_pending(root)
    {
        let _ = remove_commit_marker(root);
        return Err(fail_batch(
            root,
            &mut journal,
            &current_indices,
            last_id,
            run.from_version,
            run.to_version,
            "Pending migration declaration could not be cleared; original data was restored.",
        ));
    }
    Ok(MigrationReport {
        completed,
        backup_dir: last_backup,
    })
}

fn remove_pending(root: &Path) -> Result<(), MigrationError> {
    let relative = Path::new("updates/pending-migrations.json");
    check_links_along(root, relative)?;
    let path = pending_migrations_path(root);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_file() {
                return Err(MigrationError::Invalid(
                    "Pending migration declaration must be a regular file.".into(),
                ));
            }
            fs::remove_file(&path)?;
            if let Some(parent) = path.parent() {
                sync_directory(parent);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(MigrationError::Io(error)),
    }
    Ok(())
}

fn migration_commit_marker_path(root: &Path) -> PathBuf {
    root.join("updates/migration-commit.json")
}

pub fn migration_commit_marker_for_test(root: &Path) -> PathBuf {
    migration_commit_marker_path(root)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MigrationCommitMarker {
    schema: u32,
    from_version: String,
    to_version: String,
    batch: String,
    handshake: String,
}

fn write_commit_marker(
    root: &Path,
    from_version: &str,
    to_version: &str,
    batch: &str,
    handshake: &Path,
) -> Result<(), MigrationError> {
    let handshake_text = handshake.to_str().ok_or_else(|| {
        MigrationError::Invalid("Update handshake path is not valid UTF-8.".into())
    })?;
    if !handshake.is_absolute()
        || handshake.components().any(|component| {
            matches!(component, Component::ParentDir | Component::CurDir)
        })
    {
        return Err(MigrationError::Invalid(
            "Update handshake path is unsafe.".into(),
        ));
    }
    ensure_dir(root, "updates")?;
    let relative = Path::new("updates/migration-commit.json");
    check_links_along(root, relative)?;
    let path = migration_commit_marker_path(root);
    if let Ok(metadata) = fs::symlink_metadata(&path)
        && (is_link_or_reparse(&metadata) || !metadata.is_file())
    {
        return Err(MigrationError::Invalid(
            "Migration commit marker must be a regular file.".into(),
        ));
    }
    let marker = MigrationCommitMarker {
        schema: 1,
        from_version: from_version.into(),
        to_version: to_version.into(),
        batch: batch.into(),
        handshake: handshake_text.into(),
    };
    let bytes = serde_json::to_vec_pretty(&marker)
        .map_err(|_| MigrationError::Invalid("Cannot serialize migration commit marker.".into()))?;
    atomic_write(&path, &bytes)
}

fn read_commit_marker(root: &Path) -> Result<Option<MigrationCommitMarker>, MigrationError> {
    let relative = Path::new("updates/migration-commit.json");
    check_links_along(root, relative)?;
    let path = migration_commit_marker_path(root);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(MigrationError::Recovery(
                "Migration commit marker is unreadable.".into(),
            ))
        }
    };
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(MigrationError::Recovery(
            "Migration commit marker is not a regular file.".into(),
        ));
    }
    let bytes = read_regular_bytes(&path, 64 * 1024)
        .map_err(|_| MigrationError::Recovery("Migration commit marker is unreadable.".into()))?;
    let marker: MigrationCommitMarker = serde_json::from_slice(&bytes)
        .map_err(|_| MigrationError::Recovery("Migration commit marker is malformed.".into()))?;
    if marker.schema != 1 {
        return Err(MigrationError::Recovery(
            "Unsupported migration commit marker schema.".into(),
        ));
    }
    safe_version(&marker.from_version)?;
    safe_version(&marker.to_version)?;
    safe_component(&marker.batch, "migration batch")?;
    let handshake = PathBuf::from(&marker.handshake);
    if marker.handshake.is_empty()
        || !handshake.is_absolute()
        || handshake.components().any(|component| {
            matches!(component, Component::ParentDir | Component::CurDir)
        })
    {
        return Err(MigrationError::Recovery(
            "Migration commit marker has an unsafe handshake path.".into(),
        ));
    }
    Ok(Some(marker))
}

fn remove_commit_marker(root: &Path) -> Result<(), MigrationError> {
    let relative = Path::new("updates/migration-commit.json");
    check_links_along(root, relative)?;
    let path = migration_commit_marker_path(root);
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_file() {
                return Err(MigrationError::Recovery(
                    "Migration commit marker must be a regular file.".into(),
                ));
            }
            fs::remove_file(&path)?;
            if let Some(parent) = path.parent() {
                sync_directory(parent);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(MigrationError::Io(error)),
    }
    Ok(())
}

/// Remove the commit marker once the updater handshake file has been written.
pub fn confirm_migration_commit(root: &Path, handshake: &Path) -> Result<(), MigrationError> {
    real_root(root)?;
    let Some(marker) = read_commit_marker(root)? else {
        return Ok(());
    };
    if Path::new(&marker.handshake) != handshake {
        return Err(MigrationError::Invalid(
            "Migration commit marker belongs to a different update handshake.".into(),
        ));
    }
    remove_commit_marker(root)
}

/// The updater writes a result record before relaunching the previous
/// application. A stale handshake left behind by a rolled-back attempt must
/// never confirm migrations just because the file exists.
fn updater_result_reports_rollback(root: &Path) -> bool {
    let relative = Path::new("updates/result.json");
    if check_links_along(root, relative).is_err() {
        return false;
    }
    let path = root.join(relative);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return false;
    };
    if is_link_or_reparse(&metadata) || !metadata.is_file() || metadata.len() > 64 * 1024 {
        return false;
    }
    let Ok(bytes) = fs::read(&path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value.get("schema").and_then(serde_json::Value::as_u64) == Some(1)
        && matches!(
            value.get("outcome").and_then(serde_json::Value::as_str),
            Some("rolled_back" | "aborted")
        )
}

/// Resolve a migration commit that never received the updater handshake. If
/// the handshake marker exists and no updater rollback result contradicts it,
/// the update succeeded and only cleanup remains; otherwise restore every
/// migration applied by that committed batch.
pub fn settle_unconfirmed_migration_commit(root: &Path) -> Result<(), MigrationError> {
    real_root(root)?;
    let Some(marker) = read_commit_marker(root)? else {
        return Ok(());
    };
    let handshake = PathBuf::from(&marker.handshake);
    let confirmed = !updater_result_reports_rollback(root)
        && fs::symlink_metadata(&handshake)
            .is_ok_and(|metadata| metadata.is_file() && !is_link_or_reparse(&metadata));
    if confirmed {
        remove_commit_marker(root)?;
        return Ok(());
    }
    let mut journal = load_journal(root)?;
    let batch_indices: Vec<usize> = journal
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.kind == JournalKind::App
                && entry.from_version == marker.from_version
                && entry.to_version == marker.to_version
                && entry.batch.as_deref() == Some(marker.batch.as_str())
        })
        .map(|(index, _)| index)
        .collect();
    if batch_indices.is_empty() {
        remove_commit_marker(root)?;
        return Ok(());
    }
    retry_pending_restores(root, &mut journal).map_err(|_| {
        MigrationError::Recovery(
            "Unconfirmed migration commit restore could not be completed; the original backup is preserved.".into(),
        )
    })?;
    let restore_indices: Vec<usize> = journal
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.kind == JournalKind::App
                && entry.from_version == marker.from_version
                && entry.to_version == marker.to_version
                && entry.batch.as_deref() == Some(marker.batch.as_str())
                && matches!(entry.status, JournalStatus::Completed | JournalStatus::Running)
        })
        .map(|(index, _)| index)
        .collect();
    if !restore_indices.is_empty() {
        let message = "Update did not confirm startup; migration data was restored.";
        if rollback_entry_indices(root, &mut journal, &restore_indices, message).is_err() {
            return Err(MigrationError::Recovery(
                "Unconfirmed migration commit could not be restored; the original backup is preserved.".into(),
            ));
        }
    }
    let first_id = journal
        .entries
        .get(batch_indices[0])
        .map(|entry| entry.id.clone());
    let _ = write_failure(
        root,
        &MigrationFailure {
            schema: 1,
            from_version: marker.from_version.clone(),
            to_version: marker.to_version.clone(),
            migration_id: first_id,
            message: "Update did not confirm startup; original data was restored.".into(),
        },
    );
    remove_commit_marker(root)?;
    Ok(())
}

pub fn run_pending_app_migrations(
    root: &Path,
    current_version: &str,
    timestamp: &str,
    registry: &[Migration],
) -> Result<MigrationReport, MigrationError> {
    run_pending_app_migrations_with(root, current_version, timestamp, registry, None)
}

pub fn run_pending_app_migrations_awaiting_handshake(
    root: &Path,
    current_version: &str,
    timestamp: &str,
    registry: &[Migration],
    handshake: &Path,
) -> Result<MigrationReport, MigrationError> {
    run_pending_app_migrations_with(root, current_version, timestamp, registry, Some(handshake))
}

fn run_pending_app_migrations_with(
    root: &Path,
    current_version: &str,
    timestamp: &str,
    registry: &[Migration],
    handshake: Option<&Path>,
) -> Result<MigrationReport, MigrationError> {
    real_root(root)?;
    let mut journal = load_journal(root)?;
    retry_pending_restores(root, &mut journal)?;
    let Some(pending) = read_pending(root)? else {
        return Ok(MigrationReport {
            completed: Vec::new(),
            backup_dir: None,
        });
    };
    let interrupted: Vec<usize> = journal
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.kind == JournalKind::App
                && entry.from_version == pending.from_version
                && entry.to_version == pending.to_version
                && matches!(entry.status, JournalStatus::Completed | JournalStatus::Running)
        })
        .map(|(index, _)| index)
        .collect();
    if !interrupted.is_empty() {
        let message = "An interrupted migration batch was restored from backup.";
        let restore = rollback_entry_indices(root, &mut journal, &interrupted, message);
        match restore {
            Ok(()) => {
                let _ = write_failure(
                    root,
                    &MigrationFailure {
                        schema: 1,
                        from_version: pending.from_version.clone(),
                        to_version: pending.to_version.clone(),
                        migration_id: journal
                            .entries
                            .get(interrupted[0])
                            .map(|entry| entry.id.clone()),
                        message: "An interrupted migration was restored from backup.".into(),
                    },
                );
                if pending.to_version != current_version {
                    // The restored previous application still owns the data and
                    // must boot normally so it can surface the rollback notice.
                    return Ok(MigrationReport {
                        completed: Vec::new(),
                        backup_dir: None,
                    });
                }
                return Err(MigrationError::InterruptedRestored(
                    "An interrupted migration batch was restored from its backup.".into(),
                ));
            }
            Err(error) => {
                let _ = write_failure(
                    root,
                    &MigrationFailure {
                        schema: 1,
                        from_version: pending.from_version.clone(),
                        to_version: pending.to_version.clone(),
                        migration_id: journal
                            .entries
                            .get(interrupted[0])
                            .map(|entry| entry.id.clone()),
                        message: "An interrupted migration could not be restored; original backup is preserved.".into(),
                    },
                );
                return Err(error);
            }
        }
    }
    if pending.to_version != current_version {
        return Ok(MigrationReport {
            completed: Vec::new(),
            backup_dir: None,
        });
    }
    run_declared(RunDeclarations {
        root,
        from_version: &pending.from_version,
        to_version: &pending.to_version,
        declared: &pending.app,
        registry,
        timestamp,
        remove_pending: true,
        app_range: true,
        handshake,
        engine_id: None,
    })
}

fn run_engine_migrations_inner(
    root: &Path,
    target_version: &str,
    engine_id: Option<&str>,
    declared: &[MigrationNotice],
    timestamp: &str,
    registry: &[Migration],
) -> Result<MigrationReport, MigrationError> {
    real_root(root)?;
    if let Some(engine_id) = engine_id {
        safe_component(engine_id, "engine id")?;
    }
    run_declared(RunDeclarations {
        root,
        from_version: target_version,
        to_version: target_version,
        declared,
        registry,
        timestamp,
        remove_pending: false,
        app_range: false,
        handshake: None,
        engine_id,
    })
}

pub fn run_engine_migrations(
    root: &Path,
    target_version: &str,
    declared: &[MigrationNotice],
    timestamp: &str,
    registry: &[Migration],
) -> Result<MigrationReport, MigrationError> {
    run_engine_migrations_inner(
        root,
        target_version,
        None,
        declared,
        timestamp,
        registry,
    )
}

/// Run engine migrations against an explicit managed engine target identity.
/// The identity is recorded in new journal entries so activation rollback can
/// avoid restoring backups for an engine that is currently active.
pub fn run_engine_migrations_for_engine(
    root: &Path,
    target_version: &str,
    engine_id: &str,
    declared: &[MigrationNotice],
    timestamp: &str,
    registry: &[Migration],
) -> Result<MigrationReport, MigrationError> {
    run_engine_migrations_inner(
        root,
        target_version,
        Some(engine_id),
        declared,
        timestamp,
        registry,
    )
}

/// Retire successfully activated engine migration entries so later failures,
/// reinstalls or activation rollbacks cannot restore their old backups.
pub fn commit_engine_migrations(
    root: &Path,
    target_version: &str,
    timestamp: &str,
) -> Result<(), MigrationError> {
    real_root(root)?;
    safe_version(target_version)?;
    safe_component(timestamp, "migration timestamp")?;
    let mut journal = load_journal(root)?;
    retry_pending_restores(root, &mut journal)?;
    let mut changed = false;
    for entry in &mut journal.entries {
        if engine_entry_matches(entry, target_version, target_version)
            && entry.status == JournalStatus::Completed
        {
            entry.status = JournalStatus::Committed;
            entry.error = None;
            entry.restore_pending = false;
            changed = true;
        }
    }
    if !changed {
        return Ok(());
    }
    save_journal(root, &journal).map_err(|_| {
        MigrationError::Recovery(
            "Engine migration commitment could not be recorded; the migration journal is unchanged."
                .into(),
        )
    })
}

/// Restore uncommitted engine migrations for a target version after a failed
/// activation. Committed entries, entries for other kinds/from-versions, and
/// entries whose managed engine is currently active are never rolled back.
pub fn rollback_engine_migration_batch(
    root: &Path,
    target_version: &str,
    timestamp: &str,
) -> Result<(), MigrationError> {
    real_root(root)?;
    safe_version(target_version)?;
    safe_component(timestamp, "migration timestamp")?;
    let mut journal = load_journal(root)?;
    retry_pending_restores(root, &mut journal)?;
    let active_engine_id = local_asr::engine::ManagedEngines::new(root)
        .active()
        .map(|engine| engine.identity.engine_id);
    let indices: Vec<usize> = journal
        .entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            engine_entry_matches(entry, target_version, target_version)
                && matches!(entry.status, JournalStatus::Completed | JournalStatus::Running)
                && !entry.engine_id.as_deref().is_some_and(|recorded| {
                    active_engine_id.as_deref() == Some(recorded)
                })
        })
        .map(|(index, _)| index)
        .collect();
    if indices.is_empty() {
        return Ok(());
    }
    let message = "Engine activation failed; migration data was restored.";
    rollback_entry_indices(root, &mut journal, &indices, message)
}

#[cfg(test)]
mod rollback_journal_tests {
    use super::*;

    struct JournalFault {
        _private: (),
    }

    impl JournalFault {
        fn on(call: usize) -> Self {
            JOURNAL_SAVE_CALLS.with(|calls| calls.set(0));
            JOURNAL_SAVE_FAIL_ON.with(|fail| fail.set(Some(call)));
            Self { _private: () }
        }
    }

    impl Drop for JournalFault {
        fn drop(&mut self) {
            JOURNAL_SAVE_FAIL_ON.with(|fail| fail.set(None));
            JOURNAL_SAVE_CALLS.with(|calls| calls.set(0));
        }
    }

    fn affected_settings(_root: &Path) -> Vec<PathBuf> {
        vec![PathBuf::from("settings.json")]
    }

    fn apply_settings_append(workspace: &MigrationWorkspace) -> Result<(), String> {
        let old = workspace.read(Path::new("settings.json"))?;
        let text = String::from_utf8_lossy(&old);
        workspace.write(Path::new("settings.json"), format!("{text}+new").as_bytes())
    }

    fn setup_running_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        fs::write(root.join("settings.json"), b"partially-migrated").unwrap();
        let updates = root.join("updates");
        fs::create_dir_all(&updates).unwrap();
        let pending = serde_json::json!({
            "schema": 1,
            "from_version": "0.50.0",
            "to_version": "0.51.0",
            "app": [{"id": "settings-v2", "summary": "Update settings layout"}],
            "engine": []
        });
        fs::write(
            updates.join("pending-migrations.json"),
            serde_json::to_vec_pretty(&pending).unwrap(),
        )
        .unwrap();
        let backup_rel = "backups/20261222T120000Z-0.50.0";
        let backup = root.join(backup_rel);
        fs::create_dir_all(backup.join("data")).unwrap();
        fs::write(backup.join("data/settings.json"), b"old-settings").unwrap();
        let digest = format!("{:x}", Sha256::digest(b"old-settings"));
        let manifest = BackupManifest {
            schema: 1,
            from_version: "0.50.0".into(),
            to_version: "0.51.0".into(),
            entries: vec![BackupEntry {
                path: "settings.json".into(),
                kind: "file".into(),
                bytes: 12,
                sha256: digest,
            }],
        };
        fs::write(
            backup.join("backup.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let journal = Journal {
            schema: 1,
            entries: vec![JournalEntry {
                kind: JournalKind::App,
                id: "settings-v2".into(),
                introduced_in: "0.51.0".into(),
                from_version: "0.50.0".into(),
                to_version: "0.51.0".into(),
                status: JournalStatus::Running,
                backup_dir: Some(backup_rel.into()),
                error: None,
                created: Vec::new(),
                batch: Some("20261222T120000Z".into()),
                engine_id: None,
                restore_pending: false,
            }],
        };
        fs::create_dir_all(root.join("migrations")).unwrap();
        fs::write(
            root.join("migrations/journal.json"),
            serde_json::to_vec_pretty(&journal).unwrap(),
        )
        .unwrap();
        (dir, root)
    }

    fn registry() -> [Migration; 1] {
        [Migration {
            id: "settings-v2",
            introduced_in: "0.51.0",
            affected: affected_settings,
            apply: apply_settings_append,
        }]
    }

    #[test]
    fn rollback_does_not_restore_before_pending_journal_persists() {
        let (_dir, root) = setup_running_root();
        let mut journal = load_journal(&root).unwrap();
        {
            let _fault = JournalFault::on(1);
            let result = rollback_entry_indices(&root, &mut journal, &[0], "rollback message");
            assert!(matches!(result, Err(MigrationError::Recovery(_))), "{result:?}");
        }
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"partially-migrated",
            "no original is touched until the pending-restore marker is durable"
        );
        let on_disk = load_journal(&root).unwrap();
        assert_eq!(on_disk.entries[0].status, JournalStatus::Running);
        assert!(!on_disk.entries[0].restore_pending);

        let mut retried = load_journal(&root).unwrap();
        rollback_entry_indices(&root, &mut retried, &[0], "rollback message").unwrap();
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
        let on_disk = load_journal(&root).unwrap();
        assert_eq!(on_disk.entries[0].status, JournalStatus::Failed);
        assert!(!on_disk.entries[0].restore_pending);
    }

    #[test]
    fn commit_failure_leaves_engine_migration_uncommitted_and_rollback_safe() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        fs::write(root.join("settings.json"), b"old-settings").unwrap();
        let registry = [Migration {
            id: "settings-v2",
            introduced_in: "0.52.0",
            affected: affected_settings,
            apply: apply_settings_append,
        }];
        let notice = MigrationNotice {
            id: "settings-v2".into(),
            summary: "Update settings layout".into(),
        };
        run_engine_migrations(
            &root,
            "0.52.0",
            std::slice::from_ref(&notice),
            "20261222T120000Z",
            &registry,
        )
        .unwrap();
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings+new"
        );
        {
            let _fault = JournalFault::on(1);
            let result = commit_engine_migrations(&root, "0.52.0", "20261222T120001Z");
            assert!(matches!(result, Err(MigrationError::Recovery(_))), "{result:?}");
        }
        let on_disk = load_journal(&root).unwrap();
        assert_eq!(on_disk.entries[0].status, JournalStatus::Completed);
        assert!(!on_disk.entries[0].restore_pending);
        rollback_engine_migration_batch(&root, "0.52.0", "20261222T120001Z").unwrap();
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"old-settings");
        let on_disk = load_journal(&root).unwrap();
        assert_eq!(on_disk.entries[0].status, JournalStatus::Failed);
    }

    #[test]
    fn committed_engine_migration_is_retired_from_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        fs::write(root.join("settings.json"), b"old-settings").unwrap();
        let registry = [Migration {
            id: "settings-v2",
            introduced_in: "0.52.0",
            affected: affected_settings,
            apply: apply_settings_append,
        }];
        let notice = MigrationNotice {
            id: "settings-v2".into(),
            summary: "Update settings layout".into(),
        };
        run_engine_migrations(
            &root,
            "0.52.0",
            std::slice::from_ref(&notice),
            "20261222T120000Z",
            &registry,
        )
        .unwrap();
        commit_engine_migrations(&root, "0.52.0", "20261222T120001Z").unwrap();
        let on_disk = load_journal(&root).unwrap();
        assert_eq!(on_disk.entries[0].status, JournalStatus::Committed);
        rollback_engine_migration_batch(&root, "0.52.0", "20261222T120001Z").unwrap();
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings+new"
        );
        let on_disk = load_journal(&root).unwrap();
        assert_eq!(on_disk.entries[0].status, JournalStatus::Committed);
    }

    #[test]
    fn failed_clearing_save_returns_recovery_and_next_startup_recovers_cleanly() {
        let (_dir, root) = setup_running_root();
        let registry = registry();
        {
            let _fault = JournalFault::on(2);
            let result = run_pending_app_migrations(
                &root,
                "0.51.0",
                "20261222T120001Z",
                &registry,
            );
            assert!(matches!(result, Err(MigrationError::Recovery(_))), "{result:?}");
        }
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings",
            "the restore ran, but the helper returned an error instead of claiming completion"
        );
        let on_disk = load_journal(&root).unwrap();
        assert_eq!(on_disk.entries[0].status, JournalStatus::Failed);
        assert!(
            on_disk.entries[0].restore_pending,
            "the clearing save failed, so pending restore remains recorded on disk"
        );
        assert!(pending_migrations_path(&root).is_file());

        let report = run_pending_app_migrations(
            &root,
            "0.51.0",
            "20261222T120002Z",
            &registry,
        )
        .unwrap();
        assert_eq!(report.completed, ["settings-v2"]);
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings+new"
        );
        let on_disk = load_journal(&root).unwrap();
        assert!(
            on_disk.entries.iter().all(|entry| !entry.restore_pending),
            "the next startup retries the pending restore before applying a fresh migration"
        );
        assert_eq!(
            on_disk.entries.last().unwrap().status,
            JournalStatus::Completed
        );
        assert!(!pending_migrations_path(&root).exists());

        // A later startup no longer replays the old backup over the migrated data.
        assert!(
            run_pending_app_migrations(&root, "0.51.0", "20261222T120003Z", &registry)
                .unwrap()
                .completed
                .is_empty()
        );
        assert_eq!(
            fs::read(root.join("settings.json")).unwrap(),
            b"old-settings+new"
        );
    }
}
