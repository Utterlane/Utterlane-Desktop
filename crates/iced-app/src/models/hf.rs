//! The only module that imports `hf-hub`. Repository resolution, sibling metadata and downloads stay behind the small `Hub` trait.

use super::{Hub, HubDownload, HubFile, HubRepo, Progress, ProgressSink};
use hf_hub::{
    HFClient, HFClientSync,
    progress::{DownloadEvent, Progress as HfProgress, ProgressEvent, ProgressHandler},
    repository::RepoTreeEntry,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

const HF_ENDPOINT: &str = "https://huggingface.co";

pub(crate) struct HfHub {
    client: HFClientSync,
}

impl HfHub {
    pub(crate) fn new() -> Result<Self, String> {
        let client = HFClient::builder()
            .endpoint(HF_ENDPOINT)
            .build_sync()
            .map_err(|error| format!("Cannot start the Hugging Face client: {error}"))?;
        Ok(Self { client })
    }
}

impl Hub for HfHub {
    fn resolve(&self, repo_id: &str) -> Result<HubRepo, String> {
        let (owner, name) = repo_id
            .split_once('/')
            .ok_or_else(|| "Enter a Hugging Face repository as owner/repo.".to_owned())?;
        let repo = self.client.model(owner, name);
        let info = repo
            .info()
            .send()
            .map_err(|error| format!("Cannot resolve this Hugging Face repository: {error}"))?;
        let revision = info
            .sha
            .clone()
            .filter(|sha| {
                sha.len() >= 7
                    && sha.len() <= 64
                    && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or_else(|| "The Hub did not return a pinned repository revision.".to_owned())?;
        let tree = repo
            .list_tree()
            .revision(revision.clone())
            .recursive(true)
            .expand(true)
            .send()
            .map_err(|error| format!("Cannot list this Hugging Face repository: {error}"))?;
        let mut files: Vec<HubFile> = tree.into_iter().filter_map(hub_file).collect();
        // hf-hub 1.0.0 names the Hub's LFS `oid` field `sha256` and then drops
        // it during deserialization. Supplement only the missing pin from the
        // official `?blobs=true` response; a missing value stays a warning.
        if files.iter().any(|file| file.sha256.is_none()) {
            if let Ok(pins) = fetch_lfs_pins(&info.id) {
                for file in &mut files {
                    if let Some((bytes, sha256)) = pins.get(&file.path) {
                        if file.bytes.is_none() {
                            file.bytes = *bytes;
                        }
                        if file.sha256.is_none() {
                            file.sha256 = sha256.clone();
                        }
                    }
                }
            }
        }
        Ok(HubRepo {
            id: info.id.clone(),
            name: info.id,
            license: license(&info.card_data),
            revision,
            files,
        })
    }

    fn download(
        &self,
        request: &HubDownload,
        staging: &Path,
        progress: ProgressSink,
    ) -> Result<PathBuf, String> {
        let (owner, name) = request
            .repo_id
            .split_once('/')
            .ok_or_else(|| "The added model has an invalid repository id.".to_owned())?;
        let repo = self.client.model(owner, name);
        let handler = HfProgress::new(SinkProgress(progress));
        repo.download_file()
            .filename(request.remote_name.clone())
            .local_dir(staging.to_path_buf())
            .revision(request.revision.clone())
            .progress(handler)
            .send()
            .map_err(|error| format!("Model download failed: {error}"))
    }
}

fn hub_file(entry: RepoTreeEntry) -> Option<HubFile> {
    match entry {
        RepoTreeEntry::File {
            path, size, lfs, ..
        } => Some(HubFile {
            path,
            bytes: (size > 0).then_some(size),
            sha256: lfs.and_then(|lfs| lfs.sha256),
        }),
        RepoTreeEntry::Directory { .. } => None,
    }
}

/// Read the official `?blobs=true` sibling pins. This is the only fallback in
/// the Hub adapter and exists because hf-hub 1.0.0 loses `lfs.oid`.
fn fetch_lfs_pins(repo_id: &str) -> Result<HashMap<String, (Option<u64>, Option<String>)>, String> {
    const MAX_RESPONSE: usize = 4 * 1024 * 1024;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| format!("Cannot start the Hub metadata client: {error}"))?;
    let response = client
        .get(format!("{HF_ENDPOINT}/api/models/{repo_id}?blobs=true"))
        .send()
        .map_err(|error| format!("Cannot read Hub file pins: {error}"))?
        .error_for_status()
        .map_err(|error| format!("Cannot read Hub file pins: {error}"))?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE as u64)
    {
        return Err("The Hub metadata response is too large.".into());
    }
    let bytes = response
        .bytes()
        .map_err(|error| format!("Cannot read Hub file pins: {error}"))?;
    if bytes.len() > MAX_RESPONSE {
        return Err("The Hub metadata response is too large.".into());
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Cannot parse Hub file pins: {error}"))?;
    let mut pins = HashMap::new();
    for sibling in value
        .get("siblings")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(path) = sibling.get("rfilename").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let bytes = sibling
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .filter(|size| *size > 0);
        let sha256 = sibling
            .get("lfs")
            .and_then(|lfs| lfs.get("sha256").or_else(|| lfs.get("oid")))
            .and_then(serde_json::Value::as_str)
            .filter(|sha| sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase);
        pins.insert(path.to_owned(), (bytes, sha256));
    }
    Ok(pins)
}

fn license(card_data: &Option<serde_json::Value>) -> Option<String> {
    let card = card_data.as_ref()?;
    if let Some(value) = card.get("license") {
        if let Some(value) = value.as_str() {
            return nonempty(value);
        }
        if let Some(values) = value.as_array() {
            if let Some(value) = values.iter().filter_map(serde_json::Value::as_str).next() {
                return nonempty(value);
            }
        }
    }
    card.get("license_name")
        .and_then(serde_json::Value::as_str)
        .and_then(nonempty)
}

fn nonempty(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && value.len() <= 240 && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

struct SinkProgress(ProgressSink);

impl ProgressHandler for SinkProgress {
    fn on_progress(&self, event: &ProgressEvent) {
        match event {
            ProgressEvent::Download(DownloadEvent::Start { total_bytes, .. }) => {
                (self.0)(Progress::Transferring {
                    bytes: 0,
                    total: *total_bytes,
                });
            }
            ProgressEvent::Download(DownloadEvent::Progress { files }) => {
                if let Some(file) = files.first() {
                    let total = file.total_bytes.max(file.bytes_completed);
                    (self.0)(Progress::Transferring {
                        bytes: file.bytes_completed,
                        total,
                    });
                }
            }
            ProgressEvent::Download(DownloadEvent::AggregateProgress {
                bytes_completed,
                total_bytes,
                ..
            }) => {
                (self.0)(Progress::Transferring {
                    bytes: *bytes_completed,
                    total: *total_bytes,
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_tree_entries_preserve_missing_size_and_hash_as_warnings() {
        let entry: RepoTreeEntry = serde_json::from_value(serde_json::json!({
            "type": "file",
            "oid": "abc",
            "size": 42,
            "path": "model-q4_k.gguf"
        }))
        .unwrap();
        let file = hub_file(entry).unwrap();
        assert_eq!(file.bytes, Some(42));
        assert!(file.sha256.is_none());

        let unknown: RepoTreeEntry = serde_json::from_value(serde_json::json!({
            "type": "file",
            "oid": "abc",
            "size": 0,
            "path": "model-q6_k.gguf"
        }))
        .unwrap();
        assert!(hub_file(unknown).unwrap().bytes.is_none());
    }

    #[test]
    #[ignore = "requires network access to the public Hugging Face Hub"]
    fn resolves_public_repository_metadata_with_sizes_and_lfs_hashes() {
        let hub = HfHub::new().unwrap();
        let repo = hub.resolve("cstr/parakeet-ultra-GGUF").unwrap();
        assert_eq!(repo.id, "cstr/parakeet-ultra-GGUF");
        assert!(repo.revision.len() >= 7);
        let q8 = repo
            .files
            .iter()
            .find(|file| file.path == "parakeet-ultra-q8_0.gguf")
            .unwrap();
        assert_eq!(q8.bytes, Some(674_342_400));
        assert_eq!(
            q8.sha256.as_deref(),
            Some("ebf1186c3dc7e77f71877a5380a73e39d5c0aaf5cb55e65e56b077b1b2aacef1")
        );
        assert_eq!(repo.license.as_deref(), Some("cc-by-4.0"));
    }

    #[test]
    fn license_reads_the_card_value_without_inventing_one() {
        assert_eq!(
            license(&Some(serde_json::json!({"license": "apache-2.0"}))).as_deref(),
            Some("apache-2.0")
        );
        assert_eq!(
            license(&Some(serde_json::json!({"license": ["cc-by-4.0", "mit"]}))).as_deref(),
            Some("cc-by-4.0")
        );
        assert_eq!(
            license(&Some(serde_json::json!({"license_name": "custom"}))).as_deref(),
            Some("custom")
        );
        assert!(license(&Some(serde_json::json!({"tags": ["license:mit"]}))).is_none());
        assert!(license(&None).is_none());
    }
}
