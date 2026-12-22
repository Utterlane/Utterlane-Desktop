//! Runtime-readable identity and inventory verification for packaged and managed
//! CrispASR engine trees.
//!
//! `engine.json` sits at the engine root beside `crispasr/`. It records pins and
//! hashes as runtime data; release provenance remains the release manifest.

use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

pub const ENGINE_SCHEMA: u32 = 1;
pub const ENGINE_FILE: &str = "engine.json";
pub const ACTIVE_POINTER_FILE: &str = "active.json";

#[derive(Debug)]
pub enum EngineError {
    Io(io::Error),
    Invalid(String),
    Busy(String),
    ResidentBusy(String),
    TargetExists(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "engine storage: {error}"),
            Self::Invalid(message)
            | Self::Busy(message)
            | Self::ResidentBusy(message)
            | Self::TargetExists(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for EngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for EngineError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineIdentity {
    pub schema: u32,
    pub engine_id: String,
    pub version: String,
    pub crispasr_revision: String,
    pub ggml_revision: String,
    pub platform: String,
    pub min_app_version: String,
    pub files: Vec<EngineFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveEnginePointer {
    pub schema: u32,
    pub engine_id: String,
    pub directory: String,
    pub manifest_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_directory: Option<String>,
}

pub fn derive_engine_id(crispasr_revision: &str, ggml_revision: &str) -> Result<String, EngineError> {
    fn short(name: &str, value: &str) -> Result<String, EngineError> {
        if value.len() < 12 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(EngineError::Invalid(format!(
                "Invalid {name} revision for engine identity."
            )));
        }
        Ok(value[..12].to_ascii_lowercase())
    }
    Ok(format!(
        "crispasr-{}-ggml-{}",
        short("CrispASR", crispasr_revision)?,
        short("ggml", ggml_revision)?
    ))
}

pub fn current_platform() -> &'static str {
    if cfg!(windows) {
        "windows-x64"
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "macos-arm64"
        } else {
            "macos-x64"
        }
    } else {
        "linux-x64"
    }
}

pub fn normalize_version(raw: &str) -> Result<String, EngineError> {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty()
        || normalized.chars().count() > 128
        || raw.chars().any(char::is_control)
    {
        return Err(EngineError::Invalid(
            "Engine version must be a single bounded printable line.".into(),
        ));
    }
    Ok(normalized)
}

fn validate_min_app_version(value: &str) -> bool {
    let mut parts = value.split('.');
    let (Some(major), Some(minor), Some(patch), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    [major, minor, patch].iter().all(|part| {
        !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part.len() == 1 || !part.starts_with('0'))
    })
}

pub fn validate_inventory_path(path: &str) -> Result<(), EngineError> {
    if path.is_empty()
        || path.len() > 1024
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path.chars().any(|ch| ch.is_control())
    {
        return Err(EngineError::Invalid("Unsafe engine inventory path.".into()));
    }
    let mut segments = path.split('/');
    if segments.next() != Some("crispasr") {
        return Err(EngineError::Invalid(
            "Engine inventory path must live under crispasr/.".into(),
        ));
    }
    let mut seen = false;
    for segment in segments {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(EngineError::Invalid("Unsafe engine inventory path.".into()));
        }
        if segment.to_ascii_lowercase().ends_with(".gguf") {
            return Err(EngineError::Invalid(
                "Model weights are not allowed in an engine inventory.".into(),
            ));
        }
        let native = Path::new(segment);
        if native.components().count() != 1
            || !matches!(native.components().next(), Some(Component::Normal(_)))
        {
            return Err(EngineError::Invalid("Unsafe engine inventory path.".into()));
        }
        seen = true;
    }
    if !seen {
        return Err(EngineError::Invalid(
            "Engine inventory path must name a file under crispasr/.".into(),
        ));
    }
    Ok(())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn validate_identity(identity: &EngineIdentity) -> Result<(), EngineError> {
    if identity.schema != ENGINE_SCHEMA {
        return Err(EngineError::Invalid("Unsupported engine identity schema.".into()));
    }
    if identity.engine_id != derive_engine_id(&identity.crispasr_revision, &identity.ggml_revision)? {
        return Err(EngineError::Invalid(
            "Engine identity does not match its pinned revisions.".into(),
        ));
    }
    if identity.crispasr_revision.len() < 12
        || identity.ggml_revision.len() < 12
        || !identity
            .crispasr_revision
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || !identity.ggml_revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(EngineError::Invalid("Invalid engine revision.".into()));
    }
    if normalize_version(&identity.version)? != identity.version {
        return Err(EngineError::Invalid("Engine version is not normalized.".into()));
    }
    if identity.platform != current_platform() {
        return Err(EngineError::Invalid(
            "Engine identity is for a different platform.".into(),
        ));
    }
    if !validate_min_app_version(&identity.min_app_version) {
        return Err(EngineError::Invalid(
            "Engine minimum application version is not a valid SemVer.".into(),
        ));
    }
    if identity.files.is_empty() {
        return Err(EngineError::Invalid("Engine inventory is empty.".into()));
    }
    let mut unique = std::collections::BTreeSet::new();
    for file in &identity.files {
        validate_inventory_path(&file.path)?;
        if file.bytes == 0 {
            return Err(EngineError::Invalid("Engine inventory files must be non-empty.".into()));
        }
        if !valid_sha256(&file.sha256) {
            return Err(EngineError::Invalid("Invalid engine file SHA-256.".into()));
        }
        if file.mode.is_some_and(|mode| mode > 0o7777) {
            return Err(EngineError::Invalid("Invalid engine file mode.".into()));
        }
        if !unique.insert(file.path.to_ascii_lowercase()) {
            return Err(EngineError::Invalid(
                "Duplicate engine inventory path.".into(),
            ));
        }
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

fn real_directory(path: &Path) -> Result<(), EngineError> {
    let metadata = fs::symlink_metadata(path)?;
    if is_link_or_reparse(&metadata) || !metadata.is_dir() {
        return Err(EngineError::Invalid(
            "Engine path must be a regular directory.".into(),
        ));
    }
    Ok(())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, EngineError> {
    let metadata = fs::symlink_metadata(path)?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(EngineError::Invalid("Engine file must be regular.".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o170000 != 0o100000 {
            return Err(EngineError::Invalid("Engine file must be regular.".into()));
        }
    }
    if metadata.len() > limit {
        return Err(EngineError::Invalid("Engine file is too large.".into()));
    }
    let mut file = File::open(path)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(EngineError::Invalid("Engine file is too large.".into()));
    }
    Ok(bytes)
}

pub fn read_identity(engine_root: &Path) -> Result<EngineIdentity, EngineError> {
    real_directory(engine_root)?;
    let bytes = read_bounded(&engine_root.join(ENGINE_FILE), 4 * 1024 * 1024)?;
    let identity: EngineIdentity = serde_json::from_slice(&bytes)
        .map_err(|_| EngineError::Invalid("Malformed engine identity file.".into()))?;
    validate_identity(&identity)?;
    Ok(identity)
}

pub fn manifest_digest(engine_root: &Path) -> Result<String, EngineError> {
    real_directory(engine_root)?;
    let bytes = read_bounded(&engine_root.join(ENGINE_FILE), 4 * 1024 * 1024)?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok(format!("{:x}", hasher.finalize()))
}

fn hash_file(path: &Path, expected: &EngineFile) -> Result<(), EngineError> {
    let metadata = fs::symlink_metadata(path)?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(EngineError::Invalid("Engine inventory file must be regular.".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o170000 != 0o100000 {
            return Err(EngineError::Invalid("Engine inventory file must be regular.".into()));
        }
        if let Some(mode) = expected.mode
            && metadata.mode() & 0o7777 != mode
        {
            return Err(EngineError::Invalid(
                "Engine inventory file mode does not match.".into(),
            ));
        }
    }
    if metadata.len() != expected.bytes {
        return Err(EngineError::Invalid(
            "Engine inventory file size does not match.".into(),
        ));
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > expected.bytes {
            return Err(EngineError::Invalid(
                "Engine inventory file is larger than declared.".into(),
            ));
        }
        hasher.update(&buffer[..read]);
    }
    if total != expected.bytes || format!("{:x}", hasher.finalize()) != expected.sha256 {
        return Err(EngineError::Invalid(
            "Engine inventory file hash does not match.".into(),
        ));
    }
    Ok(())
}

pub fn verify_inventory(engine_root: &Path, identity: &EngineIdentity) -> Result<(), EngineError> {
    validate_identity(identity)?;
    real_directory(engine_root)?;
    let existing = read_identity(engine_root)?;
    if &existing != identity {
        return Err(EngineError::Invalid(
            "Engine identity file differs from the expected identity.".into(),
        ));
    }
    let expected: BTreeMap<&str, &EngineFile> = identity
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let mut allowed_dirs = std::collections::BTreeSet::new();
    for file in &identity.files {
        let mut current = String::new();
        let parts: Vec<&str> = file.path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            allowed_dirs.insert(current.clone());
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = vec![engine_root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if is_link_or_reparse(&metadata) {
                return Err(EngineError::Invalid(
                    "Links are not allowed in an engine tree.".into(),
                ));
            }
            let relative = path
                .strip_prefix(engine_root)
                .map_err(|_| EngineError::Invalid("Engine path escaped its root.".into()))?;
            let parts: Vec<String> = relative
                .components()
                .map(|component| match component {
                    Component::Normal(part) => part
                        .to_str()
                        .map(str::to_owned)
                        .ok_or_else(|| EngineError::Invalid("Non-UTF-8 engine path.".into())),
                    _ => Err(EngineError::Invalid("Unsafe engine path component.".into())),
                })
                .collect::<Result<_, _>>()?;
            let key = parts.join("/");
            if metadata.is_dir() {
                if !allowed_dirs.contains(&key) {
                    return Err(EngineError::Invalid(
                        "Unexpected directory in engine tree.".into(),
                    ));
                }
                stack.push(path);
            } else if metadata.is_file() {
                if key == ENGINE_FILE {
                    continue;
                }
                let Some(expected_file) = expected.get(key.as_str()) else {
                    return Err(EngineError::Invalid(
                        "Unexpected file in engine tree.".into(),
                    ));
                };
                hash_file(&path, expected_file)?;
                seen.insert(key);
            } else {
                return Err(EngineError::Invalid(
                    "Special files are not allowed in an engine tree.".into(),
                ));
            }
        }
    }
    if seen.len() != expected.len() {
        return Err(EngineError::Invalid(
            "Engine inventory is incomplete.".into(),
        ));
    }
    Ok(())
}

pub fn engine_id_root(engines_root: &Path, directory: &str) -> Result<PathBuf, EngineError> {
    let unsafe_component = directory.is_empty()
        || directory == "."
        || directory == ".."
        || directory.len() > 255
        || directory.ends_with('.')
        || directory.ends_with(' ')
        || directory
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':' | '\0'));
    if unsafe_component {
        return Err(EngineError::Invalid(
            "Unsafe managed engine directory name.".into(),
        ));
    }
    real_directory(engines_root)?;
    let canonical_root = engines_root.canonicalize()?;
    if canonical_root.parent().is_none() {
        return Err(EngineError::Invalid(
            "Refusing to use a filesystem root as the engines root.".into(),
        ));
    }
    let target = engines_root.join(directory);
    match fs::symlink_metadata(&target) {
        Ok(metadata) => {
            if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                return Err(EngineError::Invalid(
                    "Managed engine directory must be a regular directory.".into(),
                ));
            }
            let canonical = target.canonicalize()?;
            if canonical.parent() != Some(canonical_root.as_path()) {
                return Err(EngineError::Invalid(
                    "Managed engine directory escaped the engines root.".into(),
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(EngineError::Io(error)),
    }
    Ok(target)
}
