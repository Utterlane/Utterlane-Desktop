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
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "migration storage: {error}"),
            Self::Invalid(message)
            | Self::UnknownMigration(message)
            | Self::UndeclaredMigration(message)
            | Self::Recovery(message) => f.write_str(message),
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

fn broken_failure(kind: &str, path: &str) -> BackupEntry {
    if kind == "dir" {
        BackupEntry {
            path: path.into(),
            kind: "dir".into(),
            bytes: 0,
            sha256: String::new(),
        }
    } else {
        BackupEntry {
            path: path.into(),
            kind: "missing".into(),
            bytes: 0,
            sha256: String::new(),
        }
    }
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

fn load_backup_manifest(backup_dir: &Path) -> Result<BackupManifest, MigrationError> {
    let metadata = fs::symlink_metadata(backup_dir)?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(MigrationError::Recovery(
            "Migration backup directory is missing or unsafe.".into(),
        ));
    }
    let bytes = read_regular_bytes(&backup_dir.join("backup.json"), 8 * 1024 * 1024)
        .map_err(|_| MigrationError::Recovery("Migration backup manifest is unreadable.".into()))?;
    let manifest: BackupManifest = serde_json::from_slice(&bytes)
        .map_err(|_| MigrationError::Recovery("Migration backup manifest is malformed.".into()))?;
    if manifest.schema != 1 {
        return Err(MigrationError::Recovery(
            "Unsupported migration backup manifest.".into(),
        ));
    }
    for entry in &manifest.entries {
        safe_relative(Path::new(&entry.path))
            .map_err(|_| MigrationError::Recovery("Unsafe migration backup path.".into()))?;
    }
    Ok(manifest)
}

fn restore_backup(
    root: &Path,
    backup_dir: &Path,
    manifest: &BackupManifest,
    created: &[String],
) -> Result<(), MigrationError> {
    for relative in created {
        let relative = safe_relative(Path::new(relative))
            .map_err(|_| MigrationError::Recovery("Unsafe created-file record.".into()))?;
        check_links_along(root, &relative)
            .map_err(|_| MigrationError::Recovery("Created migration path is unsafe.".into()))?;
        let path = root.join(&relative);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() && !is_link_or_reparse(&metadata) => {
                let _ = fs::remove_file(&path);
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
                }
            }
            "dir" => {
                fs::create_dir_all(&destination)?;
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
                    fs::create_dir_all(parent)?;
                }
                let source = backup_data_path(backup_dir, &relative);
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
enum JournalStatus {
    Running,
    Completed,
    Failed,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct JournalEntry {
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
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Journal {
    #[serde(default = "journal_schema")]
    schema: u32,
    #[serde(default)]
    entries: Vec<JournalEntry>,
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

fn save_journal(root: &Path, journal: &Journal) -> Result<(), MigrationError> {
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
    for entry in &manifest.entries {
        let relative = safe_relative(Path::new(&entry.path))?;
        let destination = workspace_root.join(&relative);
        match entry.kind.as_str() {
            "missing" => {}
            "dir" => fs::create_dir_all(&destination)?,
            "file" => {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                let source = backup_data_path(backup_dir, &relative);
                fs::copy(&source, &destination)?;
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

fn fail_entry(
    root: &Path,
    journal: &mut Journal,
    index: usize,
    backup_dir: &Path,
    manifest: &BackupManifest,
    id: &str,
    from_version: &str,
    to_version: &str,
    message: &str,
) -> MigrationError {
    let created = journal.entries[index].created.clone();
    let restore = restore_backup(root, backup_dir, manifest, &created);
    journal.entries[index].status = JournalStatus::Failed;
    journal.entries[index].error = Some(message.into());
    let _ = save_journal(root, journal);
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

struct RunDeclarations<'a> {
    root: &'a Path,
    from_version: &'a str,
    to_version: &'a str,
    declared: &'a [MigrationNotice],
    registry: &'a [Migration],
    timestamp: &'a str,
    remove_pending: bool,
}

fn run_declared(run: RunDeclarations<'_>) -> Result<MigrationReport, MigrationError> {
    let root = run.root;
    real_root(root)?;
    safe_version(run.from_version)?;
    safe_version(run.to_version)?;
    safe_component(run.timestamp, "migration timestamp")?;
    validate_registry(run.registry)?;
    validate_notices(run.declared, "target")?;
    let declared_ids: std::collections::BTreeSet<&str> =
        run.declared.iter().map(|notice| notice.id.as_str()).collect();
    let registered_by_id: std::collections::BTreeMap<&str, &Migration> = run
        .registry
        .iter()
        .map(|migration| (migration.id, migration))
        .collect();
    for migration in run.registry {
        if migration.introduced_in == run.to_version && !declared_ids.contains(migration.id) {
            return Err(MigrationError::UndeclaredMigration(format!(
                "Registered migration {} is not declared by the target release.",
                migration.id
            )));
        }
    }
    let mut ordered = Vec::with_capacity(run.declared.len());
    for notice in run.declared {
        let Some(migration) = registered_by_id.get(notice.id.as_str()) else {
            return Err(MigrationError::UnknownMigration(format!(
                "Declared migration {} has no registered implementation.",
                notice.id
            )));
        };
        if migration.introduced_in != run.to_version {
            return Err(MigrationError::UnknownMigration(format!(
                "Declared migration {} belongs to a different target version.",
                notice.id
            )));
        }
        ordered.push(*migration);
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
    let mut journal = load_journal(root)?;
    let mut completed = Vec::new();
    let mut last_backup = None;
    for migration in ordered {
        if journal.entries.iter().any(|entry| {
            entry.id == migration.id
                && entry.to_version == run.to_version
                && entry.status == JournalStatus::Completed
        }) {
            completed.push(migration.id.to_string());
            continue;
        }
        if let Some(index) = journal.entries.iter().position(|entry| {
            entry.id == migration.id
                && entry.to_version == run.to_version
                && entry.status == JournalStatus::Running
        }) {
            let backup_dir = journal.entries[index]
                .backup_dir
                .as_deref()
                .map(|stored| backup_absolute(root, stored))
                .ok_or_else(|| {
                    MigrationError::Recovery("Interrupted migration has no backup record.".into())
                })?;
            let manifest = load_backup_manifest(&backup_dir)?;
            let created = journal.entries[index].created.clone();
            restore_backup(root, &backup_dir, &manifest, &created)?;
            journal.entries[index].status = JournalStatus::Failed;
            journal.entries[index].error =
                Some("Interrupted migration restored from backup.".into());
            save_journal(root, &journal)?;
            let _ = write_failure(
                root,
                &MigrationFailure {
                    schema: 1,
                    from_version: run.from_version.into(),
                    to_version: run.to_version.into(),
                    migration_id: Some(migration.id.into()),
                    message: "An interrupted migration was restored from backup.".into(),
                },
            );
            return Err(MigrationError::Recovery(
                "An interrupted migration was restored from its backup.".into(),
            ));
        }
        let affected = validate_affected(root, &(migration.affected)(root))?;
        if affected.is_empty() {
            return Err(MigrationError::Invalid(format!(
                "Migration {} declares no affected paths.",
                migration.id
            )));
        }
        let backup_name = format!("{}-{}", run.timestamp, run.from_version);
        let (backup_dir, manifest) =
            create_backup(root, &backup_name, run.from_version, run.to_version, &affected)?;
        last_backup = Some(backup_dir.clone());
        let entry = JournalEntry {
            id: migration.id.into(),
            introduced_in: migration.introduced_in.into(),
            from_version: run.from_version.into(),
            to_version: run.to_version.into(),
            status: JournalStatus::Running,
            backup_dir: Some(backup_relative(root, &backup_dir)),
            error: None,
            created: Vec::new(),
        };
        let index = journal.entries.len();
        journal.entries.push(entry);
        save_journal(root, &journal)?;
        let updates = ensure_dir(root, "updates")?;
        let workspace = match tempfile::Builder::new()
            .prefix(".migration-workspace-")
            .tempdir_in(&updates)
        {
            Ok(workspace) => workspace,
            Err(_) => {
                return Err(fail_entry(
                    root,
                    &mut journal,
                    index,
                    &backup_dir,
                    &manifest,
                    migration.id,
                    run.from_version,
                    run.to_version,
                    "Migration workspace could not be created; original data was restored.",
                ));
            }
        };
        if write_workspace_from_backup(workspace.path(), &backup_dir, &manifest).is_err() {
            return Err(fail_entry(
                root,
                &mut journal,
                index,
                &backup_dir,
                &manifest,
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
            return Err(fail_entry(
                root,
                &mut journal,
                index,
                &backup_dir,
                &manifest,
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
            return Err(fail_entry(
                root,
                &mut journal,
                index,
                &backup_dir,
                &manifest,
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
                        return Err(fail_entry(
                            root,
                            &mut journal,
                            index,
                            &backup_dir,
                            &manifest,
                            migration.id,
                            run.from_version,
                            run.to_version,
                            "Migration output contains unsafe files; original data was restored.",
                        ));
                    }
                    publish.extend(files);
                }
                Ok(_) => {
                    return Err(fail_entry(
                        root,
                        &mut journal,
                        index,
                        &backup_dir,
                        &manifest,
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
                        return Err(fail_entry(
                            root,
                            &mut journal,
                            index,
                            &backup_dir,
                            &manifest,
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
        save_journal(root, &journal)?;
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
            return Err(fail_entry(
                root,
                &mut journal,
                index,
                &backup_dir,
                &manifest,
                migration.id,
                run.from_version,
                run.to_version,
                "Migration publish failed; original data was restored.",
            ));
        }
        journal.entries[index].status = JournalStatus::Completed;
        journal.entries[index].error = None;
        save_journal(root, &journal)?;
        completed.push(migration.id.to_string());
    }
    if run.remove_pending {
        remove_pending(root)?;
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
            fs::remove_file(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(MigrationError::Io(error)),
    }
    Ok(())
}

pub fn run_pending_app_migrations(
    root: &Path,
    current_version: &str,
    timestamp: &str,
    registry: &[Migration],
) -> Result<MigrationReport, MigrationError> {
    real_root(root)?;
    let Some(pending) = read_pending(root)? else {
        return Ok(MigrationReport {
            completed: Vec::new(),
            backup_dir: None,
        });
    };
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
    })
}

pub fn run_engine_migrations(
    root: &Path,
    target_version: &str,
    declared: &[MigrationNotice],
    timestamp: &str,
    registry: &[Migration],
) -> Result<MigrationReport, MigrationError> {
    real_root(root)?;
    run_declared(RunDeclarations {
        root,
        from_version: target_version,
        to_version: target_version,
        declared,
        registry,
        timestamp,
        remove_pending: false,
    })
}
