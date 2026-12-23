//! Shared Rust/Python vectors for parsing `crispasr --version` stdout.
//!
//! The manifest and identity version fields must stay canonical strings such as
//! `CrispASR 0.8.61`. Raw probe output is a different boundary: newer CrispASR
//! builds print a structured build-info block, so both language runtimes parse
//! that output through the same contract exercised by these vectors.

use local_asr::engine::parse_version_output;
use serde::Deserialize;
use std::{fs, path::PathBuf};

#[derive(Deserialize)]
struct VersionVector {
    name: String,
    raw: String,
    canonical: Option<String>,
}

fn fixture_vectors() -> Vec<VersionVector> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/engine_version_outputs.json");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()));
    let vectors: Vec<VersionVector> = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("failed to parse {}: {error}", path.display()));
    assert!(!vectors.is_empty());
    vectors
}

#[test]
fn parses_accepted_and_rejected_version_vectors_like_python() {
    for vector in fixture_vectors() {
        let parsed = parse_version_output(&vector.raw);
        match vector.canonical {
            Some(expected) => {
                let actual = parsed.unwrap_or_else(|error| {
                    panic!("vector {} failed to parse: {error}", vector.name)
                });
                assert_eq!(actual, expected, "vector {}", vector.name);
            }
            None => assert!(
                parsed.is_err(),
                "vector {} unexpectedly parsed as {parsed:?}",
                vector.name
            ),
        }
    }
}

#[test]
fn strict_manifest_normalization_still_rejects_multiline_probe_output() {
    let real = fixture_vectors()
        .into_iter()
        .find(|vector| vector.name == "real_build_info_crlf")
        .expect("fixture must include the real build-info block");
    assert!(local_asr::engine::normalize_version(&real.raw).is_err());
}
