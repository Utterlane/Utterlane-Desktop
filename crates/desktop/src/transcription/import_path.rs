//! Preserve paths the OS can open but JSON strings cannot represent. Keep the existing string representation for UTF-8 paths, including in import recovery bindings.
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredPath {
    Text(PathBuf),
    #[cfg(unix)]
    Unix { unix_bytes: Vec<u8> },
    #[cfg(windows)]
    Windows { windows_wide: Vec<u16> },
}

pub(super) fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    if path.to_str().is_some() {
        return path.serialize(serializer);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        #[derive(Serialize)]
        struct NativePath<'a> {
            unix_bytes: &'a [u8],
        }
        NativePath { unix_bytes: path.as_os_str().as_bytes() }.serialize(serializer)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[derive(Serialize)]
        struct NativePath {
            windows_wide: Vec<u16>,
        }
        NativePath { windows_wide: path.as_os_str().encode_wide().collect() }.serialize(serializer)
    }
    #[cfg(not(any(unix, windows)))]
    path.serialize(serializer)
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
    match StoredPath::deserialize(deserializer)? {
        StoredPath::Text(path) => Ok(path),
        #[cfg(unix)]
        StoredPath::Unix { unix_bytes } => {
            use std::{ffi::OsString, os::unix::ffi::OsStringExt};
            if unix_bytes.contains(&0) {
                return Err(D::Error::custom("Invalid native import path"));
            }
            Ok(OsString::from_vec(unix_bytes).into())
        }
        #[cfg(windows)]
        StoredPath::Windows { windows_wide } => {
            use std::{ffi::OsString, os::windows::ffi::OsStringExt};
            if windows_wide.contains(&0) {
                return Err(D::Error::custom("Invalid native import path"));
            }
            Ok(OsString::from_wide(&windows_wide).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcription::JobSource;

    #[test]
    fn import_path_preserves_the_legacy_json_string() {
        let legacy = r#"{"File":"audio.wav"}"#;
        let source: JobSource = serde_json::from_str(legacy).unwrap();
        assert_eq!(source, JobSource::File(PathBuf::from("audio.wav")));
        assert_eq!(serde_json::to_string(&source).unwrap(), legacy);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn native_import_path_round_trips_without_unicode_conversion() {
        #[cfg(unix)]
        let persisted = r#"{"File":{"unix_bytes":[120,255]}}"#;
        #[cfg(windows)]
        let persisted = r#"{"File":{"windows_wide":[120,55296]}}"#;
        let source: JobSource = serde_json::from_str(persisted).unwrap();
        let JobSource::File(path) = &source else { panic!("expected an import") };
        assert!(path.to_str().is_none());
        assert_eq!(serde_json::to_string(&source).unwrap(), persisted);
    }
}
