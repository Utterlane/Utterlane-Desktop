//! Persisted offline catalogs for models added from Hugging Face. The app stores only validated pins here; a repository card is never required after the initial resolution.

use super::{AsrError, ModelKind, SpeakerPin, gguf};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::NamedTempFile;

pub const VERSION: u32 = 1;
pub const MAX_VARIANTS: usize = 32;
pub const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_CATALOG_BYTES: u64 = 1024 * 1024;
const MAX_REPO_ID_BYTES: usize = 200;
const MAX_NAME_BYTES: usize = 240;
const MAX_LICENSE_BYTES: usize = 240;
const MAX_QUANT_BYTES: usize = 48;
const MAX_FILENAME_BYTES: usize = 200;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CustomVariant {
    pub quant: String,
    /// Repository-relative path used by the Hub download.
    pub remote_name: String,
    /// Flattened name in the private repository directory.
    pub filename: String,
    pub url: String,
    pub bytes: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CustomCatalog {
    pub version: u32,
    pub repo_id: String,
    pub name: String,
    pub license: Option<String>,
    pub revision: String,
    pub kind: Option<ModelKind>,
    /// Architecture read from the first verified download, kept for an honest unsupported warning.
    pub architecture: Option<String>,
    pub selected: Option<String>,
    pub variants: Vec<CustomVariant>,
}

impl CustomCatalog {
    pub fn variant(&self, quant: &str) -> Option<&CustomVariant> {
        self.variants.iter().find(|variant| variant.quant == quant)
    }

    pub fn selected_variant(&self) -> Option<&CustomVariant> {
        self.selected
            .as_deref()
            .and_then(|quant| self.variant(quant))
            .or_else(|| self.variants.first())
    }

    fn validate(&self) -> Result<(), AsrError> {
        if self.version != VERSION {
            return Err(invalid(
                "This added-model catalog version is not supported.",
            ));
        }
        validate_repo_id(&self.repo_id)?;
        if self.name.trim().is_empty() || self.name.len() > MAX_NAME_BYTES {
            return Err(invalid("The added model name is invalid."));
        }
        if self.revision.len() < 7
            || self.revision.len() > 64
            || !self.revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid("The added model revision is invalid."));
        }
        if let Some(license) = &self.license
            && (license.len() > MAX_LICENSE_BYTES || license.chars().any(char::is_control))
        {
            return Err(invalid("The added model license is invalid."));
        }
        if self.variants.is_empty() || self.variants.len() > MAX_VARIANTS {
            return Err(invalid("The added model has an invalid number of files."));
        }
        let mut quants = std::collections::BTreeSet::new();
        let mut names = std::collections::BTreeSet::new();
        let mut total = 0u64;
        for variant in &self.variants {
            if variant.quant.trim().is_empty()
                || variant.quant.len() > MAX_QUANT_BYTES
                || variant.quant.chars().any(char::is_control)
            {
                return Err(invalid("An added-model quant name is invalid."));
            }
            if !quants.insert(variant.quant.to_ascii_lowercase()) {
                return Err(invalid("Two added-model files use the same quant name."));
            }
            validate_remote_name(&variant.remote_name)?;
            validate_filename(&variant.filename)?;
            if !names.insert(variant.filename.to_ascii_lowercase()) {
                return Err(invalid("Two added-model files use the same local name."));
            }
            if variant.url.len() > 2048 || !variant.url.starts_with("https://huggingface.co/") {
                return Err(invalid(
                    "An added-model file URL is not a Hugging Face HTTPS URL.",
                ));
            }
            if let Some(sha) = &variant.sha256
                && (sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
            {
                return Err(invalid("An added-model SHA-256 is invalid."));
            }
            total = total.saturating_add(variant.bytes.unwrap_or(0));
        }
        if total > MAX_TOTAL_BYTES {
            return Err(invalid(
                "The added model exceeds the repository size limit.",
            ));
        }
        if let Some(selected) = &self.selected
            && !self
                .variants
                .iter()
                .any(|variant| &variant.quant == selected)
        {
            return Err(invalid(
                "The saved quant is not in this added-model catalog.",
            ));
        }
        if let Some(architecture) = &self.architecture
            && (architecture.len() > 80 || architecture.chars().any(char::is_control))
        {
            return Err(invalid("The saved architecture is invalid."));
        }
        if let Some(kind) = self.kind
            && let Some(architecture) = &self.architecture
            && !super::supported_architecture(kind, architecture)
        {
            return Err(invalid("The saved model architecture is not supported."));
        }
        Ok(())
    }
}

/// Root of all user-added repositories. It stays inside the private model store.
pub fn custom_root(root: &Path) -> PathBuf {
    root.join("models").join("custom")
}

pub fn repo_dir_name(repo_id: &str) -> Result<String, AsrError> {
    let (owner, name) = split_repo_id(repo_id)?;
    Ok(format!("{owner}--{name}"))
}

pub fn repo_path(root: &Path, repo_id: &str) -> Result<PathBuf, AsrError> {
    Ok(custom_root(root).join(repo_dir_name(repo_id)?))
}

pub fn variant_path(
    root: &Path,
    catalog: &CustomCatalog,
    variant: &CustomVariant,
) -> Result<PathBuf, AsrError> {
    validate_filename(&variant.filename)?;
    Ok(repo_path(root, &catalog.repo_id)?.join(&variant.filename))
}

pub fn load_all(root: &Path) -> io::Result<Vec<CustomCatalog>> {
    let custom = custom_root(root);
    let entries = match fs::read_dir(&custom) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut catalogs = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let catalog = path.join("catalog.json");
        let Ok(meta) = fs::symlink_metadata(&catalog) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_CATALOG_BYTES {
            continue;
        }
        let Ok(file) = File::open(&catalog) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_CATALOG_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_CATALOG_BYTES
        {
            continue;
        }
        if let Ok(catalog) = serde_json::from_slice::<CustomCatalog>(&bytes)
            && catalog.validate().is_ok()
            && path.file_name().and_then(|name| name.to_str())
                == repo_dir_name(&catalog.repo_id).ok().as_deref()
        {
            catalogs.push(catalog);
        }
    }
    catalogs.sort_by(|a, b| a.repo_id.cmp(&b.repo_id));
    Ok(catalogs)
}

pub fn load(root: &Path, repo_id: &str) -> io::Result<CustomCatalog> {
    let path = repo_path(root, repo_id)
        .map_err(io::Error::other)?
        .join("catalog.json");
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_CATALOG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The added-model catalog is invalid.",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_CATALOG_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CATALOG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The added-model catalog is too large.",
        ));
    }
    let catalog: CustomCatalog = serde_json::from_slice(&bytes)?;
    catalog.validate().map_err(io::Error::other)?;
    Ok(catalog)
}

pub fn save(root: &Path, catalog: &CustomCatalog) -> io::Result<()> {
    catalog.validate().map_err(io::Error::other)?;
    let dir = repo_path(root, &catalog.repo_id).map_err(io::Error::other)?;
    ensure_private_dir(&dir)?;
    let mut staging = NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(staging.as_file_mut(), catalog)?;
    staging.as_file_mut().write_all(b"\n")?;
    staging.as_file().sync_all()?;
    staging
        .persist(dir.join("catalog.json"))
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(&dir)?.sync_all()?;
    Ok(())
}

/// Remove exactly one added repository. Native catalog files are never addressed by this function.
pub fn remove(root: &Path, repo_id: &str) -> io::Result<()> {
    let dir = repo_path(root, repo_id).map_err(io::Error::other)?;
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => fs::remove_dir_all(&dir),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The added-model directory is not a private directory.",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Persist the selected quant in the offline catalog. This is a card preference, not an enabled-model claim.
pub fn set_selected(root: &Path, repo_id: &str, quant: &str) -> io::Result<()> {
    let mut catalog = load(root, repo_id)?;
    if catalog.variant(quant).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a listed quant.",
        ));
    }
    catalog.selected = Some(quant.to_owned());
    save(root, &catalog)
}

/// Persist the architecture learned from a verified download. A supported architecture also fixes the model kind for later offline use.
pub fn set_architecture(
    root: &Path,
    repo_id: &str,
    architecture: &str,
    kind: Option<ModelKind>,
) -> io::Result<()> {
    let mut catalog = load(root, repo_id)?;
    catalog.architecture = Some(architecture.to_owned());
    if let Some(kind) = kind {
        catalog.kind = Some(kind);
    }
    save(root, &catalog)
}

/// Match a file directly inside a persisted repository directory. The returned pin is only a claim to verify; the caller hashes the opened file.
pub fn pin_for_file(path: &Path) -> io::Result<Option<SpeakerPin>> {
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    let catalog_path = parent.join("catalog.json");
    if !catalog_path.is_file() {
        return Ok(None);
    }
    let meta = fs::symlink_metadata(&catalog_path)?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_CATALOG_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(&catalog_path)?
        .take(MAX_CATALOG_BYTES + 1)
        .read_to_end(&mut bytes)?;
    let catalog: CustomCatalog = match serde_json::from_slice::<CustomCatalog>(&bytes) {
        Ok(catalog) if catalog.validate().is_ok() => catalog,
        _ => return Ok(None),
    };
    let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let Some(variant) = catalog
        .variants
        .iter()
        .find(|variant| variant.filename == filename)
    else {
        return Ok(None);
    };
    let (Some(bytes), Some(sha256)) = (variant.bytes, variant.sha256.clone()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "This added speaker model has no size or SHA-256 pin.",
        ));
    };
    Ok(Some(SpeakerPin { bytes, sha256 }))
}

/// Read the architecture of a staged file and decide whether this build can run it. The file itself is not enabled.
pub fn classify(path: &Path) -> Result<(String, Option<ModelKind>), AsrError> {
    let architecture = gguf::architecture(path)?;
    let kind = if super::supported_architecture(ModelKind::Speech, &architecture) {
        Some(ModelKind::Speech)
    } else if super::supported_architecture(ModelKind::Speaker, &architecture) {
        Some(ModelKind::Speaker)
    } else {
        None
    };
    Ok((architecture, kind))
}

pub fn estimate_ram_mib(kind: Option<ModelKind>, bytes: u64) -> Option<u32> {
    let mebibytes = bytes.div_ceil(1024 * 1024);
    let overhead = match kind {
        Some(ModelKind::Speech) => 512,
        Some(ModelKind::Speaker) => 32,
        None => return None,
    };
    u32::try_from(mebibytes.saturating_add(overhead)).ok()
}

pub fn quant_from_filename(name: &str) -> String {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    for token in stem.split(['-', '.', ' ']) {
        let lower = token.to_ascii_lowercase();
        if is_quant_token(&lower) {
            return lower;
        }
    }
    let mut fallback: String = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '_'
            }
        })
        .take(MAX_QUANT_BYTES)
        .collect();
    if fallback.is_empty() {
        fallback.push_str("default");
    }
    fallback
}

fn is_quant_token(token: &str) -> bool {
    let rest = if let Some(rest) = token.strip_prefix("iq") {
        rest
    } else if let Some(rest) = token.strip_prefix('q') {
        rest
    } else {
        return matches!(token, "f16" | "f32" | "bf16");
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0
        && (digits == rest.len()
            || rest.as_bytes().get(digits) == Some(&b'_')
            || rest.as_bytes().get(digits) == Some(&b'k'))
}

pub fn split_repo_id(repo_id: &str) -> Result<(&str, &str), AsrError> {
    if repo_id.len() > MAX_REPO_ID_BYTES || repo_id.chars().any(char::is_control) {
        return Err(invalid("Enter a Hugging Face repository as owner/repo."));
    }
    let mut parts = repo_id.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(invalid("Enter a Hugging Face repository as owner/repo."));
    };
    if !valid_repo_component(owner) || !valid_repo_component(name) {
        return Err(invalid("This Hugging Face repository name is not valid."));
    }
    Ok((owner, name))
}

fn valid_repo_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 100
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn validate_repo_id(repo_id: &str) -> Result<(), AsrError> {
    split_repo_id(repo_id).map(|_| ())
}

fn validate_remote_name(name: &str) -> Result<(), AsrError> {
    if name.is_empty()
        || name.len() > 512
        || name.contains('\\')
        || name.chars().any(char::is_control)
    {
        return Err(invalid("An added-model file path is invalid."));
    }
    let path = Path::new(name);
    if path.is_absolute() {
        return Err(invalid("An added-model file path must be relative."));
    }
    let mut components = path.components();
    let mut count = 0;
    for component in &mut components {
        match component {
            Component::Normal(part) if !part.is_empty() => count += 1,
            _ => {
                return Err(invalid(
                    "An added-model file path contains an unsafe component.",
                ));
            }
        }
    }
    if count == 0 || !name.to_ascii_lowercase().ends_with(".gguf") {
        return Err(invalid("Only .gguf files can be added."));
    }
    Ok(())
}

pub fn validate_filename(name: &str) -> Result<(), AsrError> {
    if name.is_empty()
        || name.len() > MAX_FILENAME_BYTES
        || name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
        || name.chars().any(char::is_control)
        || !name.to_ascii_lowercase().ends_with(".gguf")
    {
        return Err(invalid("An added-model local file name is invalid."));
    }
    Ok(())
}

/// Flatten a safe repository path into one local file name. The original path remains in `remote_name` for the Hub.
pub fn flatten_remote_name(name: &str) -> Result<String, AsrError> {
    validate_remote_name(name)?;
    let flattened = name
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("__");
    validate_filename(&flattened)?;
    Ok(flattened)
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a private model directory.",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The added-model directory must be private to your account.",
            ));
        }
    }
    Ok(())
}

fn invalid(message: &'static str) -> AsrError {
    AsrError::InvalidSelection(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> CustomCatalog {
        CustomCatalog {
            version: VERSION,
            repo_id: "owner/repo".into(),
            name: "owner/repo".into(),
            license: Some("apache-2.0".into()),
            revision: "0123456789abcdef0123456789abcdef01234567".into(),
            kind: Some(ModelKind::Speech),
            architecture: Some("parakeet".into()),
            selected: Some("q4_k".into()),
            variants: vec![CustomVariant {
                quant: "q4_k".into(),
                remote_name: "sub/model-q4_k.gguf".into(),
                filename: "sub__model-q4_k.gguf".into(),
                url: "https://huggingface.co/owner/repo/resolve/0123456/sub/model-q4_k.gguf".into(),
                bytes: Some(1024),
                sha256: Some("a".repeat(64)),
            }],
        }
    }

    #[test]
    fn persisted_catalog_round_trips_without_network() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), &catalog()).unwrap();
        let loaded = load_all(root.path()).unwrap();
        assert_eq!(loaded, vec![catalog()]);
        assert_eq!(
            variant_path(root.path(), &loaded[0], &loaded[0].variants[0]).unwrap(),
            repo_path(root.path(), "owner/repo")
                .unwrap()
                .join("sub__model-q4_k.gguf")
        );
    }

    #[test]
    fn removal_is_scoped_to_the_added_repository() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), &catalog()).unwrap();
        let native = root.path().join("models").join("native.gguf");
        fs::write(&native, b"native").unwrap();
        remove(root.path(), "owner/repo").unwrap();
        assert!(!repo_path(root.path(), "owner/repo").unwrap().exists());
        assert!(native.exists());
        assert!(load_all(root.path()).unwrap().is_empty());
    }

    #[test]
    fn unsafe_names_and_missing_pins_are_rejected() {
        for name in [
            "../escape.gguf",
            "sub/../../escape.gguf",
            "/absolute.gguf",
            "model.bin",
            "sub\\model.gguf",
        ] {
            assert!(validate_remote_name(name).is_err(), "{name}");
        }
        assert!(split_repo_id("../repo").is_err());
        assert!(split_repo_id("owner/repo/extra").is_err());

        let mut missing = catalog();
        missing.variants[0].sha256 = None;
        assert!(missing.validate().is_ok());
        let root = tempfile::tempdir().unwrap();
        save(root.path(), &missing).unwrap();
        let dir = repo_path(root.path(), "owner/repo").unwrap();
        fs::write(dir.join("sub__model-q4_k.gguf"), b"x").unwrap();
        assert!(pin_for_file(&dir.join("sub__model-q4_k.gguf")).is_err());
    }

    #[test]
    fn quant_names_are_derived_from_published_file_names() {
        assert_eq!(quant_from_filename("parakeet-ultra-q8_0.gguf"), "q8_0");
        assert_eq!(
            quant_from_filename("Nemotron-3-Diarization.IQ4_XS.gguf"),
            "iq4_xs"
        );
        assert_eq!(quant_from_filename("model.q4_k_m.gguf"), "q4_k_m");
        assert_eq!(quant_from_filename("weights-f16.gguf"), "f16");
        assert_eq!(quant_from_filename("plain-model.gguf"), "plain-model");
    }

    #[test]
    fn architecture_pins_reject_an_unsupported_kind() {
        let mut catalog = catalog();
        catalog.kind = Some(ModelKind::Speaker);
        assert!(catalog.validate().is_err());
    }
}
