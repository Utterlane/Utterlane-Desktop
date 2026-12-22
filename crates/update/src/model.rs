use crate::UpdateError;
use std::collections::BTreeMap;

pub const UPDATE_MANIFEST_SCHEMA: u32 = 1;
pub const PLATFORMS: [&str; 4] = ["windows-x64", "linux-x64", "macos-arm64", "macos-x64"];

pub use local_asr::engine::{EngineFile, EngineIdentity};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ArchiveFormat {
    #[serde(rename = "zip")]
    Zip,
    #[serde(rename = "tar.gz")]
    TarGz,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataMigration {
    pub id: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallerArtifact {
    pub backend: String,
    pub asset: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRelease {
    pub asset: String,
    pub bytes: u64,
    pub sha256: String,
    pub format: ArchiveFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installer: Option<InstallerArtifact>,
    #[serde(default)]
    pub data_migrations: Vec<DataMigration>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineRelease {
    pub engine_id: String,
    pub version: String,
    pub crispasr_revision: String,
    pub ggml_revision: String,
    pub asset: String,
    pub bytes: u64,
    pub sha256: String,
    pub format: ArchiveFormat,
    pub min_app_version: String,
    #[serde(default)]
    pub data_migrations: Vec<DataMigration>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateManifest {
    pub schema: u32,
    pub version: String,
    pub tag: String,
    pub release_url: String,
    pub platforms: BTreeMap<String, AppRelease>,
    pub engines: BTreeMap<String, EngineRelease>,
}

pub fn parse_release_tag(tag: &str) -> Option<semver::Version> {
    let raw = tag.strip_prefix('v')?;
    let version = semver::Version::parse(raw).ok()?;
    (version.pre.is_empty() && version.build.is_empty()).then_some(version)
}

pub fn is_newer(installed: &semver::Version, release: &semver::Version) -> bool {
    release > installed
}

pub fn canonical_release_url(version: &str) -> String {
    format!("https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v{version}")
}

pub fn release_download_url(version: &str, asset: &str) -> String {
    format!("https://github.com/Utterlane/Utterlane-Desktop/releases/download/v{version}/{asset}")
}

pub fn app_asset_name(version: &str, platform: &str, format: ArchiveFormat) -> String {
    let extension = match format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::TarGz => "tar.gz",
    };
    format!("Utterlane-Desktop-{version}-{platform}.{extension}")
}

pub fn engine_asset_name(engine_id: &str, platform: &str, format: ArchiveFormat) -> String {
    let extension = match format {
        ArchiveFormat::Zip => "zip",
        ArchiveFormat::TarGz => "tar.gz",
    };
    format!("Utterlane-CrispASR-{engine_id}-{platform}.{extension}")
}

pub fn update_manifest_asset_name(version: &str) -> String {
    format!("Utterlane-Desktop-{version}-update.json")
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_asset_name(asset: &str) -> bool {
    !asset.is_empty()
        && asset.len() <= 200
        && asset != "."
        && asset != ".."
        && !asset.contains('/')
        && !asset.contains('\\')
        && !asset.chars().any(char::is_control)
        && !asset.to_ascii_lowercase().ends_with(".gguf")
}

pub fn validate_data_migrations(list: &[DataMigration]) -> Result<(), UpdateError> {
    let mut seen = std::collections::BTreeSet::new();
    for migration in list {
        let id = migration.id.as_bytes();
        let valid_id = !id.is_empty()
            && id.len() <= 64
            && matches!(id[0], b'a'..=b'z' | b'0'..=b'9')
            && id[1..].iter().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'-' | b'_')
            });
        if !valid_id {
            return Err(UpdateError::Invalid(
                "The update manifest contains an invalid migration id.".into(),
            ));
        }
        let summary = migration.summary.as_str();
        if summary.trim().is_empty()
            || summary.chars().count() > 200
            || summary.chars().any(char::is_control)
            || summary.trim() != summary
        {
            return Err(UpdateError::Invalid(
                "The update manifest contains an invalid migration summary.".into(),
            ));
        }
        if !seen.insert(migration.id.as_str()) {
            return Err(UpdateError::Invalid(
                "The update manifest contains duplicate migration ids.".into(),
            ));
        }
    }
    Ok(())
}

fn expected_format(platform: &str) -> ArchiveFormat {
    if platform == "windows-x64" {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    }
}

fn validate_installer(installer: &InstallerArtifact) -> Result<(), UpdateError> {
    let backend = installer.backend.as_bytes();
    let valid_backend = !backend.is_empty()
        && backend.len() <= 64
        && matches!(backend[0], b'a'..=b'z' | b'0'..=b'9')
        && backend[1..]
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-');
    if !valid_backend
        || !safe_asset_name(&installer.asset)
        || installer.bytes == 0
        || !valid_sha256(&installer.sha256)
    {
        return Err(UpdateError::Invalid(
            "Invalid installer artifact metadata.".into(),
        ));
    }
    Ok(())
}

pub fn parse_manifest(
    bytes: &[u8],
    expected_version: &str,
    expected_tag: &str,
) -> Result<UpdateManifest, UpdateError> {
    let manifest: UpdateManifest = serde_json::from_slice(bytes)
        .map_err(|_| UpdateError::Invalid("Malformed update manifest.".into()))?;
    if manifest.schema != UPDATE_MANIFEST_SCHEMA {
        return Err(UpdateError::Invalid(
            "Unsupported update manifest schema.".into(),
        ));
    }
    let version = semver::Version::parse(&manifest.version)
        .map_err(|_| UpdateError::Invalid("Invalid manifest version.".into()))?;
    if !version.pre.is_empty()
        || !version.build.is_empty()
        || manifest.version != expected_version
        || manifest.tag != expected_tag
        || manifest.tag != format!("v{}", manifest.version)
        || parse_release_tag(&manifest.tag) != Some(version)
    {
        return Err(UpdateError::Verification(
            "Update manifest version or tag does not match the release.".into(),
        ));
    }
    if manifest.release_url != canonical_release_url(&manifest.version) {
        return Err(UpdateError::Verification(
            "Update manifest release URL is not the canonical repository release.".into(),
        ));
    }
    let expected_platforms: std::collections::BTreeSet<&str> = PLATFORMS.into_iter().collect();
    let platform_keys: std::collections::BTreeSet<&str> =
        manifest.platforms.keys().map(String::as_str).collect();
    let engine_keys: std::collections::BTreeSet<&str> =
        manifest.engines.keys().map(String::as_str).collect();
    if platform_keys != expected_platforms || engine_keys != expected_platforms {
        return Err(UpdateError::Invalid(
            "Update manifest must list exactly the four supported platforms.".into(),
        ));
    }
    for platform in PLATFORMS {
        let app = &manifest.platforms[platform];
        let format = expected_format(platform);
        if app.format != format
            || app.asset != app_asset_name(&manifest.version, platform, format)
            || app.bytes == 0
            || !valid_sha256(&app.sha256)
        {
            return Err(UpdateError::Verification(
                "Invalid application package entry in update manifest.".into(),
            ));
        }
        if let Some(installer) = &app.installer {
            validate_installer(installer)?;
        }
        validate_data_migrations(&app.data_migrations)?;

        let engine = &manifest.engines[platform];
        let expected_engine_id = local_asr::engine::derive_engine_id(
            &engine.crispasr_revision,
            &engine.ggml_revision,
        )
        .map_err(|_| UpdateError::Invalid("Invalid engine revisions.".into()))?;
        if engine.engine_id != expected_engine_id
            || engine.version.trim().is_empty()
            || engine.version.chars().count() > 128
            || engine.version.chars().any(char::is_control)
            || engine.format != format
            || engine.asset != engine_asset_name(&engine.engine_id, platform, format)
            || engine.bytes == 0
            || !valid_sha256(&engine.sha256)
            || semver::Version::parse(&engine.min_app_version).is_err()
            || engine.min_app_version.contains('-')
        {
            return Err(UpdateError::Verification(
                "Invalid engine entry in update manifest.".into(),
            ));
        }
        validate_data_migrations(&engine.data_migrations)?;
    }
    Ok(manifest)
}
