use super::{AsrError, local_selection, open_gguf};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek},
};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelKind {
    Speech,
    Speaker,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelArtifact {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ModelKind,
    pub filename: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    /// Lowercase, hexadecimal SHA-256 of the complete publisher artifact.
    pub sha256: &'static str,
}

/// Pinned acquisition information only. Display before explicit acquisition, and verify the resulting file before claiming a successful import. Compatibility with the selected engine is a separate check.
pub const MODEL_CATALOG: &[ModelArtifact] = &[
    // The workspace's chosen Ultra artifact. Publisher size and SHA-256 are the LFS size and oid from /api/models/cstr/parakeet-ultra-GGUF/tree/252cd632a21e98ba5edbdeb61c7274d01c54cb73 (not the Git blob oid or Xet hash).
    ModelArtifact {
        id: "parakeet-ultra-q8_0",
        name: "Moondream Parakeet Ultra Q8_0",
        kind: ModelKind::Speech,
        filename: "parakeet-ultra-q8_0.gguf",
        url: "https://huggingface.co/cstr/parakeet-ultra-GGUF/resolve/252cd632a21e98ba5edbdeb61c7274d01c54cb73/parakeet-ultra-q8_0.gguf",
        bytes: 674_342_400,
        sha256: "ebf1186c3dc7e77f71877a5380a73e39d5c0aaf5cb55e65e56b077b1b2aacef1",
    },
    // CrispASR 030d14de: tests/regression/manifest.json pins the revision; docs/compact-redux-windows-cpu.md records the Q4_K digest. Byte count checked against the corresponding local bench artifact.
    ModelArtifact {
        id: "parakeet-redux-q4_k",
        name: "Moondream Parakeet Redux Q4_K",
        kind: ModelKind::Speech,
        filename: "parakeet-redux-q4_k.gguf",
        url: "https://huggingface.co/cstr/parakeet-redux-GGUF/resolve/3f288b7fb33caff80f1424bd5ea1cecaf9808209/parakeet-redux-q4_k.gguf",
        bytes: 402_226_496,
        sha256: "c07c7a0c76aa573334df88afc3a0c3bed45f90a35f09c22979e811078be30e6d",
    },
    // CrispASR PR #624: `convert-parakeet-to-gguf.py --quant q2_0` copies the published ternary codes and FP16 scales into standard ggml Q2_0 blocks, so the stock Parakeet runtime loads it without a new type or loader change. The verified conversion is 217,248,256 bytes with 725 tensors and 264 Q2_0 projections (169,869,312 bytes), and every payload is byte-identical to an independently written control. The canonical `cstr/parakeet-redux-GGUF` revision `da543757` carries the same bytes, SHA-256, source revision and CC-BY-4.0 licence, and CrispASR's registry selects that same Q2_0 file as the `parakeet-redux` default. The revision pin therefore identifies the artifact, its provenance and the runtime's registry choice.
    ModelArtifact {
        id: "parakeet-redux-q2_0",
        name: "Moondream Parakeet Redux Q2_0",
        kind: ModelKind::Speech,
        filename: "parakeet-redux-q2_0.gguf",
        url: "https://huggingface.co/cstr/parakeet-redux-GGUF/resolve/da54375705b594a5b8bedc0d36b75f068bd66e12/parakeet-redux-q2_0.gguf",
        bytes: 217_248_256,
        sha256: "227c2a59d5bb7f543edfe40fda44b380c8e7100f2409468029be99fc9b0caaf9",
    },
    // TypeWhisper R2T2 CrispASR 7b47cded, assets/models.json.
    ModelArtifact {
        id: "r2t2-q4_k",
        name: "Confucius4 R2T2 Q4_K",
        kind: ModelKind::Speech,
        filename: "confucius4-r2t2-q4_k.gguf",
        url: "https://huggingface.co/cstr/confucius4-r2t2-GGUF/resolve/6a9aa41833f577a7a2f5d0a2ed61d8250c0c57b4/confucius4-r2t2-q4_k.gguf",
        bytes: 1_490_915_264,
        sha256: "a754788730d7b2a62542de295d37e431e79795d5bea418fa0e4f9618f0f8e3b3",
    },
    // Desktop design kit, "Speaker model": this GGUF is accepted directly by CrispASR's Sortformer post-step.
    ModelArtifact {
        id: "nemotron-3-diarization-q8_0",
        name: "NVIDIA Nemotron-3-Diarization Q8_0",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q8_0.gguf",
        url: "https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf",
        bytes: 107_012_128,
        sha256: "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1",
    },
    // Locally produced Q5_K from the Q8_0 above with the pre-encode projection,
    // output head, subpixel convolution and mel filterbank held at F32. No
    // published download exists yet; the empty URL marks a local-only artifact.
    ModelArtifact {
        id: "nemotron-3-diarization-q5_k",
        name: "NVIDIA Nemotron-3-Diarization Q5_K",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q5_k.gguf",
        url: "",
        bytes: 73_715_776,
        sha256: "28ab2ef94b80c694099952a7eed70a21682f5362c4399d97886b2d8d5e4235aa",
    },
];

impl ModelArtifact {
    /// Verify an explicitly selected local file in bounded memory on a worker. A match returns the canonical path for selection; it attests only to the bytes read now. The file may be renamed, and this never copies, installs, or downloads it.
    pub fn verify_local(&self, path: impl AsRef<Path>) -> Result<PathBuf, AsrError> {
        let path = local_selection(path.as_ref())?;
        self.verify_file(&open_gguf(&path)?)?;
        Ok(path)
    }

    /// Verify an already opened model without reopening its pathname or copying the weights.
    pub fn verify_file(&self, mut file: &File) -> Result<(), AsrError> {
        let metadata = file
            .metadata()
            .map_err(|e| AsrError::Io("Inspect catalog GGUF", e))?;
        if metadata.len() != self.bytes {
            return Err(AsrError::InvalidSelection(
                "File size does not match the selected catalog model.",
            ));
        }
        file.rewind()
            .map_err(|e| AsrError::Io("Rewind catalog GGUF", e))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file.take(self.bytes.saturating_add(1)));
        let mut magic = [0; 4];
        reader.read_exact(&mut magic).map_err(|e| AsrError::Io("Read GGUF header", e))?;
        if &magic != b"GGUF" {
            return Err(AsrError::InvalidSelection("The selected model is not a GGUF file."));
        }
        let mut hash = Sha256::new();
        hash.update(magic);
        let read =
            io::copy(&mut reader, &mut hash).map_err(|e| AsrError::Io("Verify catalog GGUF", e))?;
        if read + magic.len() as u64 != self.bytes || format!("{:x}", hash.finalize()) != self.sha256 {
            return Err(AsrError::InvalidSelection(
                "SHA-256 does not match the selected catalog model.",
            ));
        }
        Ok(())
    }
}
