//! Frozen History consent in the atomically published route receipt. No public operation can add consent to an existing recording.
use super::tracks::TrackReceipt;
use crate::retention::RetentionPolicy;
use serde::{Deserialize, Deserializer};
use std::{
    fs::{self, File},
    io::{self, BufReader},
    path::Path,
};

fn damaged() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Missing or damaged capture retention receipt; the journal remains available for explicit export.",
    )
}

fn versioned_id(id: &str) -> bool {
    id.split_once('-')
        .is_some_and(|(_, rest)| rest.starts_with("v2-"))
}

/// Called only inside initial group creation. The normal create-only route publication makes the mapping and consent durable together before capture opens.
pub(super) fn route_document(
    receipt: &TrackReceipt,
    policy: RetentionPolicy,
) -> io::Result<serde_json::Value> {
    policy.validate()?;
    if !versioned_id(&receipt.take_id) {
        return Err(damaged());
    }
    let mut document = serde_json::to_value(receipt)?;
    document["version"] = 2.into();
    document["retention"] = serde_json::to_value(policy)?;
    Ok(document)
}

// Missing and explicit null are different: a valid v1 receipt omits retention; a v2 receipt must explicitly declare both choices, even when one is disabled.
#[derive(Deserialize)]
struct Evidence {
    version: u8,
    take_id: String,
    #[serde(default, deserialize_with = "present_policy")]
    retention: Option<RetentionPolicy>,
}

fn present_policy<'de, D: Deserializer<'de>>(
    reader: D,
) -> Result<Option<RetentionPolicy>, D::Error> {
    use crate::retention::RetentionWindow;
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ExplicitPolicy {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        text: Option<RetentionWindow>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        audio: Option<RetentionWindow>,
        #[serde(default = "crate::retention::legacy_wav")]
        audio_format: crate::retention::AudioFormat,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        import_max_seconds: Option<f64>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        import_max_mb: Option<f64>,
    }
    let ExplicitPolicy {
        text,
        audio,
        audio_format,
        import_max_seconds,
        import_max_mb,
    } = ExplicitPolicy::deserialize(reader)?;
    let policy = RetentionPolicy {
        text,
        audio,
        audio_format,
        import_max_seconds,
        import_max_mb,
    };
    policy.validate().map_err(D::Error::custom)?;
    Ok(Some(policy))
}

/// `None` is reserved for standalone legacy captures and valid v1 groups. Missing new-format evidence or an unreadable existing group must not authorize the current settings.
pub fn read(root: &Path, take_id: &str) -> io::Result<Option<RetentionPolicy>> {
    Ok(snapshot(root, take_id)?.map(|capture| capture.policy))
}

pub(crate) struct CaptureConsent {
    pub(crate) policy: RetentionPolicy,
    pub(crate) language: Option<String>,
    pub(crate) one_speaker: bool,
    pub(crate) streamed_live: bool,
}

pub(crate) fn snapshot(
    root: &Path,
    take_id: &str,
) -> io::Result<Option<CaptureConsent>> {
    if !(1..=100).contains(&take_id.len())
        || !take_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(damaged());
    }
    let group = take_id
        .strip_prefix("aux-")
        .and_then(|rest| rest.split_once('-'))
        .map_or(take_id, |(_, id)| id);
    let dir = root.join(format!("trackset-{group}"));
    match fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && !versioned_id(group) => return Ok(None),
        Ok(meta) if meta.is_dir() && !crate::transcription::is_link(&meta) => (),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => return Err(damaged()),
    }
    let path = dir.join("routes.json");
    let meta = fs::symlink_metadata(&path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            damaged()
        } else {
            e
        }
    })?;
    if !meta.is_file() || crate::transcription::is_link(&meta) || meta.len() > 256 * 1024 {
        return Err(damaged());
    }
    let evidence: Evidence =
        serde_json::from_reader(BufReader::new(File::open(path)?)).map_err(|_| damaged())?;
    if evidence.take_id != group {
        return Err(damaged());
    }
    // Reuse the route owner's validation of the primary journal, all auxiliary ordinals and the bounded registration header. AppData holds the instance lock; routes.json is immutable.
    let receipt = super::tracks::load_receipt(root, group)?;
    match (evidence.version, evidence.retention) {
        (1, None) if !versioned_id(group) => Ok(None),
        (2, Some(policy)) if group == take_id && versioned_id(group) => {
            Ok(Some(CaptureConsent {
                policy,
                language: receipt.language,
                one_speaker: receipt.one_speaker,
                streamed_live: receipt.streamed_live,
            }))
        }
        _ => Err(damaged()),
    }
}
