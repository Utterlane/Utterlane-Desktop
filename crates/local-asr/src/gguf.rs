//! Minimal, bounded GGUF metadata reader used to reject a model whose architecture this build cannot run. It never maps tensors.

use super::{AsrError, open_gguf};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

const MAX_METADATA_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: u64 = 8_192;
const MAX_STRING_BYTES: u64 = 1024 * 1024;
const MAX_ARRAY_ITEMS: u64 = 1_000_000;

/// Read `general.architecture` from a GGUF header. Metadata is bounded; a malformed or oversized header is rejected.
pub fn architecture(path: &Path) -> Result<String, AsrError> {
    let mut file = open_gguf(path)?;
    file.seek(SeekFrom::Start(4))
        .map_err(|error| AsrError::Io("Read GGUF header", error))?;
    let start = file
        .stream_position()
        .map_err(|error| AsrError::Io("Read GGUF header", error))?;
    let version = read_u32(&mut file)?;
    if version < 2 || version > 3 {
        return Err(AsrError::InvalidSelection(
            "The GGUF version is not supported by this build.",
        ));
    }
    let _tensor_count = read_u64(&mut file)?;
    let entry_count = read_u64(&mut file)?;
    if entry_count > MAX_ENTRIES {
        return Err(AsrError::InvalidSelection(
            "The GGUF metadata table is too large to inspect safely.",
        ));
    }
    for _ in 0..entry_count {
        let key = read_string(&mut file, MAX_STRING_BYTES)?;
        let value_type = read_u32(&mut file)?;
        if key == "general.architecture" {
            if value_type != 8 {
                return Err(AsrError::InvalidSelection(
                    "The GGUF architecture metadata has an unexpected type.",
                ));
            }
            return read_string(&mut file, MAX_STRING_BYTES);
        }
        skip_value(&mut file, value_type)?;
        if file
            .stream_position()
            .map_err(|error| AsrError::Io("Read GGUF metadata", error))?
            .saturating_sub(start)
            > MAX_METADATA_BYTES
        {
            return Err(AsrError::InvalidSelection(
                "The GGUF metadata is too large to inspect safely.",
            ));
        }
    }
    Err(AsrError::InvalidSelection(
        "The GGUF model does not declare general.architecture.",
    ))
}

fn read_u32(file: &mut File) -> Result<u32, AsrError> {
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes)
        .map_err(|error| AsrError::Io("Read GGUF metadata", error))?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(file: &mut File) -> Result<u64, AsrError> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)
        .map_err(|error| AsrError::Io("Read GGUF metadata", error))?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_string(file: &mut File, limit: u64) -> Result<String, AsrError> {
    let length = read_u64(file)?;
    if length > limit {
        return Err(AsrError::InvalidSelection(
            "The GGUF metadata string is too large to inspect safely.",
        ));
    }
    let mut bytes = vec![0; length as usize];
    file.read_exact(&mut bytes)
        .map_err(|error| AsrError::Io("Read GGUF metadata", error))?;
    String::from_utf8(bytes)
        .map_err(|_| AsrError::InvalidSelection("The GGUF metadata is not valid UTF-8."))
}

fn skip_value(file: &mut File, value_type: u32) -> Result<(), AsrError> {
    match value_type {
        0 | 1 | 7 => seek_forward(file, 1),
        2 | 3 => seek_forward(file, 2),
        4 | 5 | 6 => seek_forward(file, 4),
        8 => {
            let length = read_u64(file)?;
            seek_forward(file, length)
        }
        9 => {
            let element_type = read_u32(file)?;
            let length = read_u64(file)?;
            if length > MAX_ARRAY_ITEMS {
                return Err(AsrError::InvalidSelection(
                    "The GGUF metadata array is too large to inspect safely.",
                ));
            }
            match fixed_width(element_type) {
                Some(width) => seek_forward(file, width.saturating_mul(length)),
                None if element_type == 8 => {
                    for _ in 0..length {
                        let length = read_u64(file)?;
                        seek_forward(file, length)?;
                    }
                    Ok(())
                }
                None if element_type == 9 => Err(AsrError::InvalidSelection(
                    "Nested GGUF metadata arrays are not supported.",
                )),
                None => Err(AsrError::InvalidSelection(
                    "The GGUF metadata has an unknown value type.",
                )),
            }
        }
        10 | 11 | 12 => seek_forward(file, 8),
        _ => Err(AsrError::InvalidSelection(
            "The GGUF metadata has an unknown value type.",
        )),
    }
}

fn seek_forward(file: &mut File, amount: u64) -> Result<(), AsrError> {
    file.seek(SeekFrom::Current(amount as i64))
        .map_err(|error| AsrError::Io("Read GGUF metadata", error))?;
    Ok(())
}

fn fixed_width(value_type: u32) -> Option<u64> {
    match value_type {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4 | 5 | 6 => Some(4),
        10 | 11 | 12 => Some(8),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn header(entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        for (key, value_type, value) in entries {
            bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
            bytes.extend_from_slice(key.as_bytes());
            bytes.extend_from_slice(&value_type.to_le_bytes());
            bytes.extend_from_slice(value);
        }
        bytes
    }

    fn string_entry(key: &str, value: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
        bytes.extend_from_slice(value.as_bytes());
        header(&[(key, 8, &bytes)])
    }

    #[test]
    fn reads_the_declared_architecture_without_tensors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.gguf");
        std::fs::write(&path, string_entry("general.architecture", "parakeet")).unwrap();
        assert_eq!(architecture(&path).unwrap(), "parakeet");
    }

    #[test]
    fn missing_or_malformed_architecture_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.gguf");
        std::fs::write(
            &missing,
            header(&[("general.name", 8, &[1, 0, 0, 0, 0, 0, 0, 0, b'x'])]),
        )
        .unwrap();
        assert!(architecture(&missing).is_err());

        let malformed = dir.path().join("malformed.gguf");
        std::fs::write(
            &malformed,
            header(&[("general.architecture", 4, &[1, 0, 0, 0])]),
        )
        .unwrap();
        assert!(architecture(&malformed).is_err());
    }

    #[test]
    fn array_metadata_before_the_architecture_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("array.gguf");
        let mut array = Vec::new();
        array.extend_from_slice(&4u32.to_le_bytes()); // element type u32
        array.extend_from_slice(&3u64.to_le_bytes());
        array.extend_from_slice(&1u32.to_le_bytes());
        array.extend_from_slice(&2u32.to_le_bytes());
        array.extend_from_slice(&3u32.to_le_bytes());
        let mut value = Vec::new();
        value.extend_from_slice(&(5u64).to_le_bytes());
        value.extend_from_slice(b"qwen3");
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&2u64.to_le_bytes());
        bytes.extend_from_slice(&(11u64).to_le_bytes());
        bytes.extend_from_slice(b"tokenizer.t");
        bytes.extend_from_slice(&9u32.to_le_bytes());
        bytes.extend_from_slice(&array);
        bytes.extend_from_slice(&(20u64).to_le_bytes());
        bytes.extend_from_slice(b"general.architecture");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&value);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(architecture(&path).unwrap(), "qwen3");
    }

    #[test]
    fn a_huge_declared_string_is_rejected_before_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.gguf");
        let mut bytes = b"GGUF".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&1u64.to_le_bytes());
        bytes.extend_from_slice(&(20u64).to_le_bytes());
        bytes.extend_from_slice(b"general.architecture");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        let mut file = File::create(&path).unwrap();
        file.write_all(&bytes).unwrap();
        assert!(architecture(&path).is_err());
    }
}
