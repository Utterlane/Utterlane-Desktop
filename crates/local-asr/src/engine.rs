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
    io::{self, Read, Write},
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

const ENGINE_VERSION_LABEL: &str = "CrispASR";
const BUILD_INFO_HEADER: &str = "=== build info ===";
const BUILD_INFO_FIELDS: [&str; 10] = [
    "version",
    "git sha",
    "git date",
    "git subject",
    "build date",
    "build type",
    "compiler",
    "os",
    "arch",
    "ggml backends",
];
const MAX_VERSION_CHARS: usize = 128;
// A bounded whole-output limit protects diagnostic paths from stalling on
// runaway engine output while leaving ample room for future build metadata.
const MAX_VERSION_OUTPUT_CHARS: usize = 4096;

pub fn normalize_version(raw: &str) -> Result<String, EngineError> {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty()
        || normalized.chars().count() > MAX_VERSION_CHARS
        || raw.chars().any(char::is_control)
    {
        return Err(EngineError::Invalid(
            "Engine version must be a single bounded printable line.".into(),
        ));
    }
    Ok(normalized)
}

fn validate_version_token(token: &str) -> Result<(), EngineError> {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return Err(EngineError::Invalid(
            "Engine build info contains an empty version value.".into(),
        ));
    };
    let mut has_digit = first.is_ascii_digit();
    if !first.is_ascii_alphanumeric() {
        return Err(EngineError::Invalid(
            "Engine build info contains an invalid version value.".into(),
        ));
    }
    for character in chars {
        if character.is_ascii_digit() {
            has_digit = true;
        } else if !(character.is_ascii_alphabetic() || matches!(character, '.' | '-' | '+' | '_')) {
            return Err(EngineError::Invalid(
                "Engine build info contains an invalid version value.".into(),
            ));
        }
    }
    if !has_digit {
        return Err(EngineError::Invalid(
            "Engine build info version value must contain a digit.".into(),
        ));
    }
    Ok(())
}

fn legacy_version_line(line: &str) -> Result<&str, EngineError> {
    let mut parts = line.trim_matches(' ').split(' ').filter(|part| !part.is_empty());
    let (Some(label), Some(version), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(EngineError::Invalid(
            "Engine version output is not a valid single-line version.".into(),
        ));
    };
    if label != ENGINE_VERSION_LABEL {
        return Err(EngineError::Invalid(
            "Engine version output does not start with the CrispASR label.".into(),
        ));
    }
    validate_version_token(version)?;
    Ok(version)
}

fn build_info_version<'a>(lines: &[&'a str]) -> Result<&'a str, EngineError> {
    if lines
        .first()
        .map(|line| line.trim_matches(' '))
        != Some(BUILD_INFO_HEADER)
    {
        return Err(EngineError::Invalid(
            "Engine version output is not a recognized build-info block.".into(),
        ));
    }
    // Each labeled field is required exactly once. This rejects truncated
    // blocks, unrelated trailing text, and conflicting duplicate version lines
    // instead of scraping the first matching token from arbitrary output.
    let mut seen = [false; BUILD_INFO_FIELDS.len()];
    let mut version = None;
    for line in &lines[1..] {
        let line = line.trim_matches(' ');
        let Some((label, value)) = line.trim_matches(' ').split_once(':') else {
            return Err(EngineError::Invalid(
                "Engine build info contains a malformed field line.".into(),
            ));
        };
        let label = label.trim_matches(' ');
        let value = value.trim_matches(' ');
        let Some(index) = BUILD_INFO_FIELDS.iter().position(|known| *known == label) else {
            return Err(EngineError::Invalid(
                "Engine build info contains an unknown or duplicate field.".into(),
            ));
        };
        if seen[index] {
            return Err(EngineError::Invalid(
                "Engine build info contains a duplicate field.".into(),
            ));
        }
        if value.is_empty() {
            return Err(EngineError::Invalid(
                "Engine build info contains an empty field value.".into(),
            ));
        }
        seen[index] = true;
        if label == "version" {
            validate_version_token(value)?;
            version = Some(value);
        }
    }
    if !seen.iter().all(|seen| *seen) {
        return Err(EngineError::Invalid(
            "Engine build info is missing required fields.".into(),
        ));
    }
    version.ok_or_else(|| {
        EngineError::Invalid("Engine build info does not contain a version field.".into())
    })
}

/// Parse raw `crispasr --version` stdout into the canonical engine version
/// stored in `engine.json` and update manifests.
///
/// Older engines print one `CrispASR <version>` line. Newer engines print a
/// complete labeled build-info block whose `version` field is extracted and
/// combined with the same established `CrispASR` label. The parser is strict
/// about block structure so unrelated diagnostics or truncated output are
/// rejected rather than searched for a version-like substring.
pub fn parse_version_output(raw: &str) -> Result<String, EngineError> {
    if raw.chars().count() > MAX_VERSION_OUTPUT_CHARS {
        return Err(EngineError::Invalid(
            "Engine version output exceeds the bounded size.".into(),
        ));
    }
    let unified = raw.replace("\r\n", "\n");
    if unified
        .chars()
        .any(|character| character == '\r' || (character.is_control() && character != '\n'))
    {
        return Err(EngineError::Invalid(
            "Engine version output contains unsupported control characters.".into(),
        ));
    }
    let trimmed = unified.trim_matches(|character| character == ' ' || character == '\n');
    if trimmed.is_empty() {
        return Err(EngineError::Invalid("Engine version output is empty.".into()));
    }
    let lines: Vec<&str> = trimmed.split('\n').collect();
    let version = if lines.len() == 1 {
        legacy_version_line(lines[0])?
    } else {
        build_info_version(&lines)?
    };
    normalize_version(&format!("{ENGINE_VERSION_LABEL} {version}"))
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
    validate_identity_for_platform(identity, current_platform())
}

pub fn validate_identity_for_platform(
    identity: &EngineIdentity,
    platform: &str,
) -> Result<(), EngineError> {
    if !matches!(
        platform,
        "windows-x64" | "linux-x64" | "macos-arm64" | "macos-x64"
    ) {
        return Err(EngineError::Invalid("Unsupported engine platform.".into()));
    }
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
    if identity.platform != platform {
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
    (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(EngineError::Invalid("Engine file is too large.".into()));
    }
    Ok(bytes)
}

pub fn read_identity(engine_root: &Path) -> Result<EngineIdentity, EngineError> {
    read_identity_for_platform(engine_root, current_platform())
}

pub fn read_identity_for_platform(
    engine_root: &Path,
    platform: &str,
) -> Result<EngineIdentity, EngineError> {
    real_directory(engine_root)?;
    let bytes = read_bounded(&engine_root.join(ENGINE_FILE), 4 * 1024 * 1024)?;
    let identity: EngineIdentity = serde_json::from_slice(&bytes)
        .map_err(|_| EngineError::Invalid("Malformed engine identity file.".into()))?;
    validate_identity_for_platform(&identity, platform)?;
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
    verify_inventory_for_platform(engine_root, identity, current_platform())
}

pub fn verify_inventory_for_platform(
    engine_root: &Path,
    identity: &EngineIdentity,
    platform: &str,
) -> Result<(), EngineError> {
    validate_identity_for_platform(identity, platform)?;
    real_directory(engine_root)?;
    let existing = read_identity_for_platform(engine_root, platform)?;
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

/// Verify a staged engine tree belongs directly to the engines root, or is the
/// single verified tree inside a private one-level `.staging-*` container.
pub fn validate_staged_engine_root(
    engines_root: &Path,
    staged_root: &Path,
) -> Result<PathBuf, EngineError> {
    real_directory(engines_root)?;
    let canonical_root = engines_root.canonicalize()?;
    if canonical_root.parent().is_none() {
        return Err(EngineError::Invalid(
            "Refusing to stage an engine under a filesystem root.".into(),
        ));
    }
    real_directory(staged_root)?;
    let canonical_staged = staged_root.canonicalize()?;
    if canonical_staged == canonical_root || !canonical_staged.starts_with(&canonical_root) {
        return Err(EngineError::Invalid(
            "Staged engine must live inside the engines root.".into(),
        ));
    }
    let relative = canonical_staged.strip_prefix(&canonical_root).map_err(|_| {
        EngineError::Invalid("Staged engine must live inside the engines root.".into())
    })?;
    let components: Vec<_> = relative.components().collect();
    if components.is_empty() || components.len() > 2 {
        return Err(EngineError::Invalid(
            "Staged engine must be a direct child or a one-level staging entry.".into(),
        ));
    }
    for component in &components {
        match component {
            Component::Normal(_) => {}
            _ => {
                return Err(EngineError::Invalid(
                    "Staged engine path contains unsafe components.".into(),
                ))
            }
        }
    }
    if components.len() == 2 {
        let Component::Normal(container_name) = components[0] else {
            unreachable!();
        };
        let Some(container_name) = container_name.to_str() else {
            return Err(EngineError::Invalid(
                "Staged engine container name is not valid UTF-8.".into(),
            ));
        };
        if !container_name.starts_with(".staging-")
            || container_name.len() <= ".staging-".len()
            || container_name
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':'))
        {
            return Err(EngineError::Invalid(
                "Staged engine must live in a private .staging- container.".into(),
            ));
        }
        let container = canonical_root.join(components[0].as_os_str());
        let metadata = fs::symlink_metadata(&container)?;
        if is_link_or_reparse(&metadata) || !metadata.is_dir() {
            return Err(EngineError::Invalid(
                "Staged engine container must be a regular directory.".into(),
            ));
        }
        let canonical_container = container.canonicalize()?;
        if canonical_container.parent() != Some(canonical_root.as_path()) {
            return Err(EngineError::Invalid(
                "Staged engine container escaped the engines root.".into(),
            ));
        }
    }
    // Walk canonical components without following links so a nested path cannot
    // hide a redirected intermediate directory.
    let mut current = canonical_root.clone();
    for component in &components {
        let Component::Normal(part) = component else {
            unreachable!();
        };
        current.push(part);
        let metadata = fs::symlink_metadata(&current)?;
        if is_link_or_reparse(&metadata) || !metadata.is_dir() {
            return Err(EngineError::Invalid(
                "Staged engine directories must be regular.".into(),
            ));
        }
    }
    Ok(canonical_staged)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineSource {
    Bundled,
    Managed { engine_id: String },
    External,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedEngine {
    pub source: EngineSource,
    pub root: PathBuf,
    pub executable: PathBuf,
    pub tier: crate::CpuTier,
    pub identity: Option<EngineIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveEngineStatus {
    pub source: EngineSource,
    pub identity: Option<EngineIdentity>,
    pub root: Option<PathBuf>,
    pub executable: Option<PathBuf>,
}

static MANAGED_ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

pub fn configure_managed_root(engines_root: Option<&Path>) {
    *MANAGED_ROOT
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = engines_root.map(Path::to_path_buf);
}

pub fn configured_managed_root() -> Option<PathBuf> {
    MANAGED_ROOT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn read_pointer(engines_root: &Path) -> Result<ActiveEnginePointer, EngineError> {
    real_directory(engines_root)?;
    let bytes = read_bounded(&engines_root.join(ACTIVE_POINTER_FILE), 64 * 1024)?;
    let pointer: ActiveEnginePointer = serde_json::from_slice(&bytes)
        .map_err(|_| EngineError::Invalid("Malformed active engine pointer.".into()))?;
    if pointer.schema != 1 {
        return Err(EngineError::Invalid(
            "Unsupported active engine pointer schema.".into(),
        ));
    }
    if pointer.engine_id.is_empty()
        || pointer.directory.is_empty()
        || pointer.directory != pointer.engine_id
        || pointer.manifest_digest.len() != 64
        || !pointer
            .manifest_digest
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(EngineError::Invalid(
            "Invalid active engine pointer fields.".into(),
        ));
    }
    if let Some(previous) = &pointer.previous_directory {
        let safe = !previous.is_empty()
            && previous != "."
            && previous != ".."
            && previous.len() <= 255
            && !previous
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':' | '\0'));
        if !safe {
            return Err(EngineError::Invalid(
                "Invalid previous engine directory.".into(),
            ));
        }
    }
    Ok(pointer)
}

fn resolve_managed(
    engines_root: &Path,
    features: crate::CpuFeatures,
) -> Option<(ActiveEnginePointer, EngineIdentity, PathBuf, crate::BundledEngine)> {
    let pointer = read_pointer(engines_root).ok()?;
    let root = engine_id_root(engines_root, &pointer.directory).ok()?;
    let identity = read_identity(&root).ok()?;
    if identity.engine_id != pointer.engine_id {
        return None;
    }
    if manifest_digest(&root).ok()? != pointer.manifest_digest {
        return None;
    }
    let engine = crate::cpu::engine_in_root(&root, features)?;
    Some((pointer, identity, root, engine))
}

/// Resolve the package-bundled engine directly from the application layout,
/// ignoring any managed pointer or explicit external selection.
pub fn resolve_bundled_engine(
    package_executable: &Path,
    features: crate::CpuFeatures,
) -> Option<ResolvedEngine> {
    let package_root = package_executable.parent()?;
    let engine = crate::cpu::engine_in_root(package_root, features)?;
    let identity = read_identity(package_root).ok();
    Some(ResolvedEngine {
        source: EngineSource::Bundled,
        root: package_root.to_path_buf(),
        executable: engine.executable,
        tier: engine.tier,
        identity,
    })
}

pub fn resolve_engine(
    package_executable: &Path,
    explicit: Option<&Path>,
    managed_engines_root: Option<&Path>,
    features: crate::CpuFeatures,
) -> Option<ResolvedEngine> {
    if let Some(path) = explicit {
        let metadata = fs::symlink_metadata(path).ok()?;
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return None;
        }
        let root = path.parent()?.to_path_buf();
        return Some(ResolvedEngine {
            source: EngineSource::External,
            root,
            executable: path.to_path_buf(),
            tier: crate::CpuTier::Baseline,
            identity: None,
        });
    }
    if let Some(engines_root) = managed_engines_root
        && let Some((pointer, identity, root, engine)) = resolve_managed(engines_root, features)
    {
        return Some(ResolvedEngine {
            source: EngineSource::Managed {
                engine_id: pointer.engine_id,
            },
            root,
            executable: engine.executable,
            tier: engine.tier,
            identity: Some(identity),
        });
    }
    resolve_bundled_engine(package_executable, features)
}

pub fn active_engine() -> Option<ResolvedEngine> {
    let package = std::env::current_exe().ok()?;
    let managed = configured_managed_root();
    resolve_engine(
        &package,
        None,
        managed.as_deref(),
        crate::CpuFeatures::detect(),
    )
}

pub fn active_executable() -> Option<PathBuf> {
    active_engine().map(|engine| engine.executable)
}

pub fn active_engine_status(explicit: Option<&Path>) -> ActiveEngineStatus {
    if let Some(path) = explicit {
        return ActiveEngineStatus {
            source: EngineSource::External,
            identity: None,
            root: path.parent().map(Path::to_path_buf),
            executable: Some(path.to_path_buf()),
        };
    }
    let package = std::env::current_exe().ok();
    let package_root = package
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let managed = configured_managed_root();
    if let Some(package) = package.as_deref()
        && let Some(resolved) = resolve_engine(
            package,
            None,
            managed.as_deref(),
            crate::CpuFeatures::detect(),
        )
    {
        if matches!(resolved.source, EngineSource::Managed { .. }) {
            return ActiveEngineStatus {
                source: resolved.source,
                identity: resolved.identity,
                root: Some(resolved.root),
                executable: Some(resolved.executable),
            };
        }
        return ActiveEngineStatus {
            source: EngineSource::Bundled,
            identity: resolved.identity,
            root: Some(resolved.root),
            executable: Some(resolved.executable),
        };
    }
    let identity = package_root
        .as_deref()
        .and_then(|root| read_identity(root).ok());
    ActiveEngineStatus {
        source: EngineSource::Bundled,
        identity,
        root: package_root,
        executable: None,
    }
}

pub fn fallback_engines_for(
    failed: &Path,
    package_executable: Option<&Path>,
    managed_engines_root: Option<&Path>,
) -> Vec<crate::BundledEngine> {
    let Ok(failed_canon) = failed.canonicalize() else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    let mut inside_managed = false;
    if let Some(engines) = managed_engines_root
        && let Ok(engines_canon) = engines.canonicalize()
        && let Ok(relative) = failed_canon.strip_prefix(&engines_canon)
        && let Some(first) = relative.components().next()
        && let std::path::Component::Normal(name) = first
    {
        let managed_root = engines.join(name);
        chain = crate::cpu::fallback_in_root(&managed_root, &failed_canon);
        inside_managed = true;
    }
    if let Some(package) = package_executable {
        let package_root = package.parent();
        if inside_managed {
            if let Some(root) = package_root {
                let features = crate::CpuFeatures::detect();
                for tier in crate::CpuTier::PREFERENCE {
                    if !features.supports(tier) {
                        continue;
                    }
                    if let Some(engine) = crate::cpu::engine_tier_in_root(root, tier) {
                        chain.push(engine);
                    }
                }
            }
        } else if let Some(root) = package_root
            && let Ok(canon_root) = root.canonicalize()
            && failed_canon.starts_with(&canon_root)
        {
            chain = crate::cpu::fallback_in_root(root, &failed_canon);
        }
    }
    chain
}

pub fn is_packaged_or_managed_executable(path: &Path) -> bool {
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    if !canonical.is_file() {
        return false;
    }
    let expected_name = format!("crispasr{}", std::env::consts::EXE_SUFFIX);
    if canonical.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return false;
    }
    let Some(parent) = canonical.parent() else {
        return false;
    };
    if parent.file_name().and_then(|name| name.to_str()) == Some("crispasr") {
        return parent.parent().is_some();
    }
    let is_tier = matches!(
        parent.file_name().and_then(|name| name.to_str()),
        Some("avx2" | "avx512")
    );
    is_tier
        && parent
            .parent()
            .and_then(|root| root.file_name())
            .and_then(|name| name.to_str())
            == Some("crispasr")
}


static ENGINE_GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub(crate) fn engine_use_gate() -> Result<std::sync::RwLockReadGuard<'static, ()>, EngineError> {
    match ENGINE_GATE.try_read() {
        Ok(guard) => Ok(guard),
        Err(std::sync::TryLockError::WouldBlock) => {
            Err(EngineError::Busy("The CrispASR engine is being updated.".into()))
        }
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
    }
}

pub struct EngineSwitchGuard {
    _guard: std::sync::RwLockWriteGuard<'static, ()>,
}

pub fn begin_engine_switch() -> Result<EngineSwitchGuard, EngineError> {
    match ENGINE_GATE.try_write() {
        Ok(guard) => Ok(EngineSwitchGuard { _guard: guard }),
        Err(std::sync::TryLockError::WouldBlock) => Err(EngineError::Busy(
            "An engine switch is already in progress.".into(),
        )),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Ok(EngineSwitchGuard {
            _guard: poisoned.into_inner(),
        }),
    }
}

impl EngineSwitchGuard {
    pub fn stop_resident(&mut self) -> Result<(), EngineError> {
        crate::resident::stop_for_switch()
    }

    pub fn activate(
        &mut self,
        store: &ManagedEngines,
        staged_root: &Path,
        identity: &EngineIdentity,
    ) -> Result<ActiveEnginePointer, EngineError> {
        store.install(staged_root, identity)
    }

    pub fn use_bundled(&mut self, store: &ManagedEngines) -> Result<(), EngineError> {
        store.use_bundled()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedManagedEngine {
    pub pointer: ActiveEnginePointer,
    pub identity: EngineIdentity,
    pub root: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ManagedEngines {
    root: PathBuf,
}

fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn write_active_pointer(
    engines_root: &Path,
    pointer: &ActiveEnginePointer,
) -> Result<(), EngineError> {
    real_directory(engines_root)?;
    let canonical_root = engines_root.canonicalize()?;
    if canonical_root.parent().is_none() {
        return Err(EngineError::Invalid(
            "Refusing to write an active pointer at a filesystem root.".into(),
        ));
    }
    let path = engines_root.join(ACTIVE_POINTER_FILE);
    if let Ok(metadata) = fs::symlink_metadata(&path)
        && (is_link_or_reparse(&metadata) || !metadata.is_file())
    {
        return Err(EngineError::Invalid(
            "Active engine pointer must be a regular file.".into(),
        ));
    }
    let bytes = serde_json::to_vec_pretty(pointer)
        .map_err(|_| EngineError::Invalid("Cannot serialize active engine pointer.".into()))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".active-")
        .tempfile_in(engines_root)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(&path)
        .map_err(|error| EngineError::Io(error.error))?;
    sync_directory(engines_root);
    Ok(())
}

impl ManagedEngines {
    pub fn new(app_data: &Path) -> Self {
        Self::at(&app_data.join("engines"))
    }

    pub fn at(engines_root: &Path) -> Self {
        Self {
            root: engines_root.to_path_buf(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn active_pointer(&self) -> Result<ActiveEnginePointer, EngineError> {
        read_pointer(&self.root)
    }

    pub fn active(&self) -> Option<ResolvedManagedEngine> {
        let pointer = read_pointer(&self.root).ok()?;
        let root = engine_id_root(&self.root, &pointer.directory).ok()?;
        let identity = read_identity(&root).ok()?;
        if identity.engine_id != pointer.engine_id {
            return None;
        }
        if manifest_digest(&root).ok()? != pointer.manifest_digest {
            return None;
        }
        Some(ResolvedManagedEngine {
            pointer,
            identity,
            root,
        })
    }

    fn validate_target(
        &self,
        identity: &EngineIdentity,
    ) -> Result<(PathBuf, bool), EngineError> {
        let target = engine_id_root(&self.root, &identity.engine_id)?;
        let existing_target = match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                    return Err(EngineError::Invalid(
                        "Managed engine target is not a regular directory.".into(),
                    ));
                }
                true
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(EngineError::Io(error)),
        };
        if existing_target {
            let target_identity = read_identity(&target)?;
            if &target_identity != identity {
                return Err(EngineError::TargetExists(
                    "A different managed engine already uses this identity.".into(),
                ));
            }
            verify_inventory(&target, identity)?;
        }
        let pointer_path = self.root.join(ACTIVE_POINTER_FILE);
        if let Ok(metadata) = fs::symlink_metadata(&pointer_path)
            && (is_link_or_reparse(&metadata) || !metadata.is_file())
        {
            return Err(EngineError::Invalid(
                "Active engine pointer must be a regular file.".into(),
            ));
        }
        Ok((target, existing_target))
    }

    /// Validate staging, inventory, target and pointer paths before any data
    /// migration or activation mutation occurs.
    pub fn preflight_install(
        &self,
        staged_root: &Path,
        identity: &EngineIdentity,
    ) -> Result<(), EngineError> {
        validate_identity(identity)?;
        real_directory(&self.root)?;
        let canonical_root = self.root.canonicalize()?;
        if canonical_root.parent().is_none() {
            return Err(EngineError::Invalid(
                "Refusing to install an engine under a filesystem root.".into(),
            ));
        }
        let canonical_staged = validate_staged_engine_root(&self.root, staged_root)?;
        let staged_identity = read_identity(&canonical_staged)?;
        if &staged_identity != identity {
            return Err(EngineError::Invalid(
                "Staged engine identity does not match the requested update.".into(),
            ));
        }
        verify_inventory(&canonical_staged, identity)?;
        let (_target, existing_target) = self.validate_target(identity)?;
        if !existing_target {
            let probe = tempfile::Builder::new()
                .prefix(".engine-preflight-")
                .tempfile_in(&self.root)?;
            probe.close()?;
        }
        Ok(())
    }

    pub fn install(
        &self,
        staged_root: &Path,
        identity: &EngineIdentity,
    ) -> Result<ActiveEnginePointer, EngineError> {
        validate_identity(identity)?;
        real_directory(&self.root)?;
        let canonical_root = self.root.canonicalize()?;
        if canonical_root.parent().is_none() {
            return Err(EngineError::Invalid(
                "Refusing to install an engine under a filesystem root.".into(),
            ));
        }
        let canonical_staged = validate_staged_engine_root(&self.root, staged_root)?;
        let staged_identity = read_identity(&canonical_staged)?;
        if &staged_identity != identity {
            return Err(EngineError::Invalid(
                "Staged engine identity does not match the requested update.".into(),
            ));
        }
        verify_inventory(&canonical_staged, identity)?;
        let (target, existing_target) = self.validate_target(identity)?;
        if !existing_target {
            fs::rename(&canonical_staged, &target)?;
            sync_directory(&self.root);
        }
        let old_pointer = read_pointer(&self.root).ok();
        let previous_directory = old_pointer.and_then(|pointer| {
            (pointer.directory != identity.engine_id).then_some(pointer.directory)
        });
        let pointer = ActiveEnginePointer {
            schema: 1,
            engine_id: identity.engine_id.clone(),
            directory: identity.engine_id.clone(),
            manifest_digest: manifest_digest(&target)?,
            previous_directory,
        };
        write_active_pointer(&self.root, &pointer)?;
        Ok(pointer)
    }

    /// Restore a previously validated active pointer snapshot, used to roll
    /// back a failed switch that cleared the pointer before settings were saved.
    pub fn restore_active_pointer(&self, pointer: &ActiveEnginePointer) -> Result<(), EngineError> {
        write_active_pointer(&self.root, pointer)
    }

    pub fn use_bundled(&self) -> Result<(), EngineError> {
        match fs::symlink_metadata(&self.root) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                    return Err(EngineError::Invalid(
                        "Engines root must be a regular directory.".into(),
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(EngineError::Io(error)),
        }
        if self.root.canonicalize()?.parent().is_none() {
            return Err(EngineError::Invalid(
                "Refusing to remove an active pointer at a filesystem root.".into(),
            ));
        }
        let pointer = self.root.join(ACTIVE_POINTER_FILE);
        match fs::symlink_metadata(&pointer) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_file() {
                    return Err(EngineError::Invalid(
                        "Active engine pointer must be a regular file.".into(),
                    ));
                }
                fs::remove_file(&pointer)?;
                sync_directory(&self.root);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(EngineError::Io(error)),
        }
    }

    pub fn cleanup_unreferenced(
        &self,
        referenced: &std::collections::BTreeSet<PathBuf>,
    ) -> Result<(), EngineError> {
        let canonical_root = match self.root.canonicalize() {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(EngineError::Io(error)),
        };
        if canonical_root.parent().is_none() {
            return Err(EngineError::Invalid(
                "Refusing to clean an engines root at a filesystem root.".into(),
            ));
        }
        let pointer = match read_pointer(&self.root) {
            Ok(pointer) => Some(pointer),
            Err(EngineError::Invalid(_)) => return Ok(()),
            Err(EngineError::Io(error)) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut protected = std::collections::BTreeSet::new();
        if let Some(pointer) = &pointer {
            protected.insert(pointer.directory.clone());
            if let Some(previous) = &pointer.previous_directory {
                protected.insert(previous.clone());
            }
        }
        let entries = fs::read_dir(&self.root)?;
        let mut error = None;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(entry_error) => {
                    error.get_or_insert(EngineError::Io(entry_error));
                    continue;
                }
            };
            let path = entry.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(metadata_error) => {
                    error.get_or_insert(EngineError::Io(metadata_error));
                    continue;
                }
            };
            if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.chars().any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':'))
            {
                continue;
            }
            if protected.contains(&name) {
                continue;
            }
            let Ok(identity) = read_identity(&path) else {
                continue;
            };
            if identity.engine_id != name || validate_identity(&identity).is_err() {
                continue;
            }
            if verify_inventory(&path, &identity).is_err() {
                continue;
            }
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            if canonical.parent() != Some(canonical_root.as_path()) {
                continue;
            }
            let is_referenced = referenced.iter().any(|reference| {
                if reference.starts_with(&path) || reference.starts_with(&canonical) {
                    return true;
                }
                reference
                    .canonicalize()
                    .is_ok_and(|canonical_reference| canonical_reference.starts_with(&canonical))
            });
            if is_referenced {
                continue;
            }
            if let Err(remove_error) = fs::remove_dir_all(&path) {
                error.get_or_insert(EngineError::Io(remove_error));
            }
        }
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn probe_output(
    executable: &Path,
    args: &[&str],
    timeout: std::time::Duration,
    cancellation: &crate::Cancellation,
) -> Result<String, crate::AsrError> {
    let executable = crate::local_selection(executable)?;
    let mut command = crate::command(&executable);
    command.args(args);
    let mut child = cancellation.spawn(&mut command)?;
    let stdout = child.0.stdout.take().expect("probe stdout");
    let stderr = child.0.stderr.take().expect("probe stderr");
    let out_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = std::io::Read::take(stdout, 128 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let err_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = std::io::Read::take(stderr, 32 * 1024).read_to_end(&mut bytes);
        bytes
    });
    let started = std::time::Instant::now();
    let status = loop {
        cancellation
            .check()
            .map_err(|error| crate::AsrError::Io("CrispASR", error))?;
        if let Some(status) = child
            .0
            .try_wait()
            .map_err(|error| crate::AsrError::Io("Probe CrispASR", error))?
        {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.terminate_and_reap();
            return Err(crate::AsrError::Io(
                "Probe CrispASR",
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "The configured engine did not finish its version check.",
                ),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    if !status.success() {
        return Err(crate::AsrError::Engine {
            stage: "version probe",
            status,
            diagnostic: String::from_utf8_lossy(&stderr).trim().chars().take(400).collect(),
        });
    }
    let output = String::from_utf8(stdout).map_err(|_| {
        crate::AsrError::InvalidOutput("The engine version output is not valid UTF-8.")
    })?;
    parse_version_output(&output)
        .map_err(|_| crate::AsrError::InvalidOutput("The engine reported an invalid version."))
}

pub fn probe_engine_executable(
    executable: &Path,
    model: Option<&Path>,
    cancellation: &crate::Cancellation,
) -> Result<String, crate::AsrError> {
    let _gate = engine_use_gate().map_err(|error| match error {
        EngineError::Busy(message) => crate::AsrError::Busy(if message.contains("being updated") {
            "The CrispASR engine is being updated."
        } else {
            "The CrispASR engine is being updated."
        }),
        _ => crate::AsrError::Busy("The CrispASR engine is being updated."),
    })?;
    cancellation
        .check()
        .map_err(|error| crate::AsrError::Io("CrispASR", error))?;
    let canonical = crate::local_selection(executable)?;
    let version = probe_output(
        &canonical,
        &["--version"],
        std::time::Duration::from_secs(10),
        cancellation,
    )?;
    if let Some(model) = model
        && model.is_file()
    {
        let _ = crate::probe_backend(&canonical, model, cancellation)?;
    }
    Ok(version)
}
