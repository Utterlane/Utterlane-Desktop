use crate::transport::{
    ReleaseTransport, ReqwestTransport, TransportRequest, TransportResponse,
};
use crate::{CancelToken, UpdateError, UpdateManifest, parse_manifest, parse_release_tag};
use sha2::Digest;
use std::{fs::File, io::Write, path::Path};

pub const RELEASES_LATEST_PATH: &str = "repos/Utterlane/Utterlane-Desktop/releases/latest";
pub const USER_AGENT_PREFIX: &str = "Utterlane-Desktop/";
pub const MAX_LATEST_BYTES: u64 = 1024 * 1024;
pub const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 8 * 1024 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct ReleaseAsset {
    pub name: String,
    pub bytes: u64,
    pub digest: Option<String>,
    pub download_url: String,
}

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub release_url: String,
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug)]
pub enum LatestFetch {
    NotModified,
    Release {
        etag: Option<String>,
        release: ReleaseInfo,
    },
}

#[derive(Clone, Debug)]
pub struct ReleaseDownload {
    pub asset_name: String,
    pub bytes: u64,
    pub sha256: String,
    pub download_url: String,
}

pub struct ReleaseClient {
    transport: Box<dyn ReleaseTransport>,
    app_version: String,
    api_base: String,
}

fn valid_app_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

struct HashingWriter<'a> {
    file: &'a mut File,
    hasher: sha2::Sha256,
    written: u64,
}

impl Write for HashingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.file.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl ReleaseClient {
    pub fn github(app_version: &str) -> Result<Self, UpdateError> {
        Self::new(
            Box::new(ReqwestTransport::new()?),
            app_version,
            "https://api.github.com",
        )
    }

    pub fn new(
        transport: Box<dyn ReleaseTransport>,
        app_version: &str,
        api_base: &str,
    ) -> Result<Self, UpdateError> {
        if !valid_app_version(app_version) {
            return Err(UpdateError::Invalid("Invalid application version.".into()));
        }
        let api_base = api_base.trim_end_matches('/');
        let parsed = reqwest::Url::parse(api_base)
            .map_err(|_| UpdateError::Invalid("Invalid release API base URL.".into()))?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(UpdateError::Invalid("Invalid release API base URL.".into()));
        }
        Ok(Self {
            transport,
            app_version: app_version.to_owned(),
            api_base: api_base.to_owned(),
        })
    }

    pub fn fetch_latest(&self, etag: Option<&str>) -> Result<LatestFetch, UpdateError> {
        let mut headers = vec![
            (
                "User-Agent".into(),
                format!("{USER_AGENT_PREFIX}{}", self.app_version),
            ),
            ("Accept".into(), "application/vnd.github+json".into()),
        ];
        if let Some(etag) = etag {
            if etag.chars().any(|ch| ch == '\r' || ch == '\n' || ch == '\0') {
                return Err(UpdateError::Invalid("Invalid stored ETag.".into()));
            }
            headers.push(("If-None-Match".into(), etag.to_owned()));
        }
        let response = self.transport.get(TransportRequest {
            url: format!("{}/{RELEASES_LATEST_PATH}", self.api_base),
            headers,
            max_bytes: MAX_LATEST_BYTES,
        })?;
        if response.status == 304 {
            return Ok(LatestFetch::NotModified);
        }
        if response.status != 200 {
            return Err(self.status_error(&response));
        }
        let etag = header(&response.headers, "etag").map(str::to_owned);
        let value: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|_| UpdateError::Invalid("Malformed GitHub release response.".into()))?;
        let draft = value
            .get("draft")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release response.".into()))?;
        let prerelease = value
            .get("prerelease")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release response.".into()))?;
        if draft || prerelease {
            return Err(UpdateError::Invalid(
                "Update release is not a published stable release.".into(),
            ));
        }
        let tag = value
            .get("tag_name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release response.".into()))?
            .to_owned();
        let parsed = parse_release_tag(&tag)
            .ok_or_else(|| UpdateError::Invalid("Unsupported release tag.".into()))?;
        let version = parsed.to_string();
        let release_url = value
            .get("html_url")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release response.".into()))?;
        if release_url != crate::canonical_release_url(&version) {
            return Err(UpdateError::Verification(
                "Release page is not the canonical repository release.".into(),
            ));
        }
        let assets_value = value
            .get("assets")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release response.".into()))?;
        let mut assets = Vec::new();
        for asset in assets_value {
            let name = asset
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release asset.".into()))?;
            if !safe_asset_name(name) {
                continue;
            }
            let bytes = asset
                .get("size")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release asset.".into()))?;
            let download_url = asset
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| UpdateError::Invalid("Malformed GitHub release asset.".into()))?
                .to_owned();
            if download_url.is_empty() {
                return Err(UpdateError::Invalid("Malformed GitHub release asset.".into()));
            }
            let digest = match asset.get("digest") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(value)) => Some(value.clone()),
                Some(_) => {
                    return Err(UpdateError::Invalid(
                        "Malformed GitHub release asset digest.".into(),
                    ));
                }
            };
            assets.push(ReleaseAsset {
                name: name.to_owned(),
                bytes,
                digest,
                download_url,
            });
        }
        Ok(LatestFetch::Release {
            etag,
            release: ReleaseInfo {
                version,
                tag,
                release_url: release_url.to_owned(),
                assets,
            },
        })
    }

    pub fn fetch_manifest(&self, release: &ReleaseInfo) -> Result<Option<UpdateManifest>, UpdateError> {
        let expected_name = crate::update_manifest_asset_name(&release.version);
        let Some(asset) = release.assets.iter().find(|asset| asset.name == expected_name) else {
            return Ok(None);
        };
        if asset.bytes == 0 || asset.bytes > MAX_MANIFEST_BYTES {
            return Err(UpdateError::TooLarge);
        }
        let digest = match asset.digest.as_deref() {
            None => None,
            Some(value) => {
                let Some(hex) = value.strip_prefix("sha256:") else {
                    return Err(UpdateError::Verification(
                        "Manifest asset digest is not SHA-256.".into(),
                    ));
                };
                if !valid_sha256(hex) {
                    return Err(UpdateError::Verification(
                        "Manifest asset digest is malformed.".into(),
                    ));
                }
                Some(hex.to_owned())
            }
        };
        let response = self.transport.get(TransportRequest {
            url: asset.download_url.clone(),
            headers: vec![
                (
                    "User-Agent".into(),
                    format!("{USER_AGENT_PREFIX}{}", self.app_version),
                ),
                ("Accept".into(), "application/octet-stream".into()),
            ],
            max_bytes: MAX_MANIFEST_BYTES,
        })?;
        if response.status != 200 {
            return Err(self.status_error(&response));
        }
        if response.body.len() as u64 != asset.bytes {
            return Err(UpdateError::Verification(
                "Update manifest size differs from its release asset.".into(),
            ));
        }
        if let Some(expected) = digest {
            let mut hasher = sha2::Sha256::new();
            hasher.update(&response.body);
            let actual = format!("{:x}", hasher.finalize());
            if actual != expected {
                return Err(UpdateError::Verification(
                    "Update manifest digest differs from its release asset.".into(),
                ));
            }
        }
        parse_manifest(&response.body, &release.version, &release.tag).map(Some)
    }

    pub fn download_verified(
        &self,
        download: &ReleaseDownload,
        destination: &Path,
        progress: &mut dyn FnMut(u64, u64),
        cancel: &CancelToken,
    ) -> Result<(), UpdateError> {
        cancel.check()?;
        if !safe_asset_name(&download.asset_name)
            || download.bytes == 0
            || download.bytes > MAX_ARCHIVE_BYTES
            || !valid_sha256(&download.sha256)
            || download.download_url.is_empty()
        {
            return Err(UpdateError::Verification(
                "Invalid download metadata.".into(),
            ));
        }
        let parent = destination
            .parent()
            .ok_or_else(|| UpdateError::Invalid("Invalid download destination.".into()))?;
        let parent_metadata = std::fs::symlink_metadata(parent)?;
        if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
            return Err(UpdateError::Invalid(
                "Download destination must be a private directory.".into(),
            ));
        }
        let mut temp = tempfile::Builder::new()
            .prefix(".download-")
            .tempfile_in(parent)?;
        {
            let mut writer = HashingWriter {
                file: temp.as_file_mut(),
                hasher: sha2::Sha256::new(),
                written: 0,
            };
            let bytes = self.transport.download(
                TransportRequest {
                    url: download.download_url.clone(),
                    headers: vec![(
                        "User-Agent".into(),
                        format!("{USER_AGENT_PREFIX}{}", self.app_version),
                    )],
                    max_bytes: download.bytes,
                },
                &mut writer,
                progress,
                cancel,
            )?;
            if bytes != download.bytes || writer.written != download.bytes {
                return Err(UpdateError::Verification(
                    "Downloaded archive size differs from the release manifest.".into(),
                ));
            }
            let digest = format!("{:x}", writer.hasher.finalize());
            if digest != download.sha256 {
                return Err(UpdateError::Verification(
                    "Downloaded archive SHA-256 differs from the release manifest.".into(),
                ));
            }
        }
        temp.as_file().sync_all()?;
        temp.persist_noclobber(destination)
            .map_err(|error| UpdateError::Io(error.error))?;
        Ok(())
    }

    fn status_error(&self, response: &TransportResponse) -> UpdateError {
        if response.status == 429 {
            return UpdateError::RateLimited;
        }
        if response.status == 403 {
            let remaining = header(&response.headers, "x-ratelimit-remaining");
            let body_lower = String::from_utf8_lossy(&response.body).to_ascii_lowercase();
            if remaining == Some("0") || body_lower.contains("rate limit") {
                return UpdateError::RateLimited;
            }
        }
        UpdateError::HttpStatus(response.status)
    }
}

pub fn manifest_download(release: &ReleaseInfo) -> Option<ReleaseDownload> {
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == crate::update_manifest_asset_name(&release.version))?;
    if !safe_asset_name(&asset.name) || asset.bytes == 0 {
        return None;
    }
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
        .filter(|value| valid_sha256(value))
        .unwrap_or_default()
        .to_owned();
    Some(ReleaseDownload {
        asset_name: asset.name.clone(),
        bytes: asset.bytes,
        sha256,
        download_url: asset.download_url.clone(),
    })
}
