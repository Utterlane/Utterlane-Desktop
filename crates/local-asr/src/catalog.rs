use super::{AsrError, custom, local_selection, open_gguf};
use crate::gguf;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Speech,
    Speaker,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModelArtifact {
    pub id: &'static str,
    /// Complete card name, including the quantization.
    pub name: &'static str,
    /// Stable grouping key used by one model card with a quant selector.
    pub family: &'static str,
    /// Card title without the quantization.
    pub family_name: &'static str,
    /// Lowercase quantization label shown in the selector.
    pub quant: &'static str,
    pub kind: ModelKind,
    pub filename: &'static str,
    pub url: &'static str,
    pub repo_id: &'static str,
    pub revision: &'static str,
    pub bytes: u64,
    /// Lowercase, hexadecimal SHA-256 of the complete publisher artifact.
    pub sha256: &'static str,
    pub license: &'static str,
    /// Offline RAM recommendation in MiB, or `None` when Utterlane has not measured a number for this entry.
    pub ram_mib: Option<u32>,
    /// True when `ram_mib` is measured worker RSS; false when it is the documented estimate.
    pub ram_measured: bool,
    /// Optional family-level guidance rendered once on the shared model card; user-added entries leave this unset.
    pub guidance: Option<&'static str>,
}

/// Pinned acquisition information only. Display before explicit acquisition, and verify the resulting file before claiming a successful import. Compatibility with the selected engine is a separate check. Every entry carries its download URL, license and RAM recommendation so readiness, the quant selector and acquisition work without the network.
pub const MODEL_CATALOG: &[ModelArtifact] = &[
    // The workspace's chosen Ultra artifact. Publisher size and SHA-256 are the LFS size and oid from /api/models/cstr/parakeet-ultra-GGUF/tree/252cd632a21e98ba5edbdeb61c7274d01c54cb73 (not the Git blob oid or Xet hash).
    ModelArtifact {
        id: "parakeet-ultra-q8_0",
        name: "Moondream Parakeet Ultra Q8_0",
        family: "parakeet-ultra",
        family_name: "Moondream Parakeet Ultra",
        quant: "q8_0",
        kind: ModelKind::Speech,
        filename: "parakeet-ultra-q8_0.gguf",
        url: "https://huggingface.co/cstr/parakeet-ultra-GGUF/resolve/252cd632a21e98ba5edbdeb61c7274d01c54cb73/parakeet-ultra-q8_0.gguf",
        repo_id: "cstr/parakeet-ultra-GGUF",
        revision: "252cd632a21e98ba5edbdeb61c7274d01c54cb73",
        bytes: 674_342_400,
        sha256: "ebf1186c3dc7e77f71877a5380a73e39d5c0aaf5cb55e65e56b077b1b2aacef1",
        license: "CC-BY-4.0",
        ram_mib: Some(1_155),
        ram_measured: false,
        guidance: None,
    },
    // Published siblings from the same pinned repository revision.
    ModelArtifact {
        id: "parakeet-ultra-q4_k",
        name: "Moondream Parakeet Ultra Q4_K",
        family: "parakeet-ultra",
        family_name: "Moondream Parakeet Ultra",
        quant: "q4_k",
        kind: ModelKind::Speech,
        filename: "parakeet-ultra-q4_k.gguf",
        url: "https://huggingface.co/cstr/parakeet-ultra-GGUF/resolve/252cd632a21e98ba5edbdeb61c7274d01c54cb73/parakeet-ultra-q4_k.gguf",
        repo_id: "cstr/parakeet-ultra-GGUF",
        revision: "252cd632a21e98ba5edbdeb61c7274d01c54cb73",
        bytes: 402_226_496,
        sha256: "09bb4a91da4c14f158ad01829b9bb3d81eedc85156d884e9a9c483dfe09238c6",
        license: "CC-BY-4.0",
        ram_mib: Some(896),
        ram_measured: false,
        guidance: None,
    },
    ModelArtifact {
        id: "parakeet-ultra-f16",
        name: "Moondream Parakeet Ultra F16",
        family: "parakeet-ultra",
        family_name: "Moondream Parakeet Ultra",
        quant: "f16",
        kind: ModelKind::Speech,
        filename: "parakeet-ultra-f16.gguf",
        url: "https://huggingface.co/cstr/parakeet-ultra-GGUF/resolve/252cd632a21e98ba5edbdeb61c7274d01c54cb73/parakeet-ultra-f16.gguf",
        repo_id: "cstr/parakeet-ultra-GGUF",
        revision: "252cd632a21e98ba5edbdeb61c7274d01c54cb73",
        bytes: 1_255_338_880,
        sha256: "d717e660ee98189bdb067980ce0a88dc26e8ac9e81388ecf5fac6d4940982395",
        license: "CC-BY-4.0",
        ram_mib: Some(1_709),
        ram_measured: false,
        guidance: None,
    },
    // CrispASR PR #624: `convert-parakeet-to-gguf.py --quant q2_0` copies the published ternary codes and FP16 scales into standard ggml Q2_0 blocks, so the stock Parakeet runtime loads it without a new type or loader change. The verified conversion is 217,248,256 bytes with 725 tensors and 264 Q2_0 projections (169,869,312 bytes), and every payload is byte-identical to an independently written control. The canonical `cstr/parakeet-redux-GGUF` revision `da543757` carries the same bytes, SHA-256, source revision and CC-BY-4.0 licence, and CrispASR's registry selects that same Q2_0 file as the `parakeet-redux` default. The revision pin therefore identifies the artifact, its provenance and the runtime's registry choice.
    ModelArtifact {
        id: "parakeet-redux-q2_0",
        name: "Moondream Parakeet Redux Q2_0",
        family: "parakeet-redux",
        family_name: "Moondream Parakeet Redux",
        quant: "q2_0",
        kind: ModelKind::Speech,
        filename: "parakeet-redux-q2_0.gguf",
        url: "https://huggingface.co/cstr/parakeet-redux-GGUF/resolve/da54375705b594a5b8bedc0d36b75f068bd66e12/parakeet-redux-q2_0.gguf",
        repo_id: "cstr/parakeet-redux-GGUF",
        revision: "da54375705b594a5b8bedc0d36b75f068bd66e12",
        bytes: 217_248_256,
        sha256: "227c2a59d5bb7f543edfe40fda44b380c8e7100f2409468029be99fc9b0caaf9",
        license: "CC-BY-4.0",
        ram_mib: Some(719),
        ram_measured: false,
        guidance: None,
    },
    // CrispASR 030d14de: tests/regression/manifest.json pins the revision; docs/compact-redux-windows-cpu.md records the Q4_K digest. Byte count checked against the corresponding local bench artifact.
    ModelArtifact {
        id: "parakeet-redux-q4_k",
        name: "Moondream Parakeet Redux Q4_K",
        family: "parakeet-redux",
        family_name: "Moondream Parakeet Redux",
        quant: "q4_k",
        kind: ModelKind::Speech,
        filename: "parakeet-redux-q4_k.gguf",
        url: "https://huggingface.co/cstr/parakeet-redux-GGUF/resolve/3f288b7fb33caff80f1424bd5ea1cecaf9808209/parakeet-redux-q4_k.gguf",
        repo_id: "cstr/parakeet-redux-GGUF",
        revision: "3f288b7fb33caff80f1424bd5ea1cecaf9808209",
        bytes: 402_226_496,
        sha256: "c07c7a0c76aa573334df88afc3a0c3bed45f90a35f09c22979e811078be30e6d",
        license: "CC-BY-4.0",
        ram_mib: Some(896),
        ram_measured: false,
        guidance: None,
    },
    ModelArtifact {
        id: "parakeet-redux-q8_0",
        name: "Moondream Parakeet Redux Q8_0",
        family: "parakeet-redux",
        family_name: "Moondream Parakeet Redux",
        quant: "q8_0",
        kind: ModelKind::Speech,
        filename: "parakeet-redux-q8_0.gguf",
        url: "https://huggingface.co/cstr/parakeet-redux-GGUF/resolve/da54375705b594a5b8bedc0d36b75f068bd66e12/parakeet-redux-q8_0.gguf",
        repo_id: "cstr/parakeet-redux-GGUF",
        revision: "da54375705b594a5b8bedc0d36b75f068bd66e12",
        bytes: 674_342_400,
        sha256: "606135796d55fd64b5baeb21966b3fcb469b61e6950ba2e0f9269c49cc734ff2",
        license: "CC-BY-4.0",
        ram_mib: Some(1_155),
        ram_measured: false,
        guidance: None,
    },
    ModelArtifact {
        id: "parakeet-redux-f16",
        name: "Moondream Parakeet Redux F16",
        family: "parakeet-redux",
        family_name: "Moondream Parakeet Redux",
        quant: "f16",
        kind: ModelKind::Speech,
        filename: "parakeet-redux-f16.gguf",
        url: "https://huggingface.co/cstr/parakeet-redux-GGUF/resolve/da54375705b594a5b8bedc0d36b75f068bd66e12/parakeet-redux-f16.gguf",
        repo_id: "cstr/parakeet-redux-GGUF",
        revision: "da54375705b594a5b8bedc0d36b75f068bd66e12",
        bytes: 1_255_338_880,
        sha256: "0b4fe28c72447fd4012ed6072c60887e69b36f6c54bc4c35069cb316acc1c113",
        license: "CC-BY-4.0",
        ram_mib: Some(1_709),
        ram_measured: false,
        guidance: None,
    },
    // TypeWhisper R2T2 CrispASR 7b47cded, assets/models.json.
    ModelArtifact {
        id: "r2t2-q4_k",
        name: "Confucius4 R2T2 Q4_K",
        family: "r2t2",
        family_name: "Confucius4 R2T2",
        quant: "q4_k",
        kind: ModelKind::Speech,
        filename: "confucius4-r2t2-q4_k.gguf",
        url: "https://huggingface.co/cstr/confucius4-r2t2-GGUF/resolve/6a9aa41833f577a7a2f5d0a2ed61d8250c0c57b4/confucius4-r2t2-q4_k.gguf",
        repo_id: "cstr/confucius4-r2t2-GGUF",
        revision: "6a9aa41833f577a7a2f5d0a2ed61d8250c0c57b4",
        bytes: 1_490_915_264,
        sha256: "a754788730d7b2a62542de295d37e431e79795d5bea418fa0e4f9618f0f8e3b3",
        license: "NetEase Youdao model license",
        ram_mib: Some(1_934),
        ram_measured: false,
        guidance: None,
    },
    ModelArtifact {
        id: "r2t2-q8_0",
        name: "Confucius4 R2T2 Q8_0",
        family: "r2t2",
        family_name: "Confucius4 R2T2",
        quant: "q8_0",
        kind: ModelKind::Speech,
        filename: "confucius4-r2t2-q8_0.gguf",
        url: "https://huggingface.co/cstr/confucius4-r2t2-GGUF/resolve/6a9aa41833f577a7a2f5d0a2ed61d8250c0c57b4/confucius4-r2t2-q8_0.gguf",
        repo_id: "cstr/confucius4-r2t2-GGUF",
        revision: "6a9aa41833f577a7a2f5d0a2ed61d8250c0c57b4",
        bytes: 2_506_723_264,
        sha256: "6d8936c05befde4775c442ddfca61e3964495781070370b0a7dbdc10f652098f",
        license: "NetEase Youdao model license",
        ram_mib: Some(2_903),
        ram_measured: false,
        guidance: None,
    },
    ModelArtifact {
        id: "r2t2-f16",
        name: "Confucius4 R2T2 F16",
        family: "r2t2",
        family_name: "Confucius4 R2T2",
        quant: "f16",
        kind: ModelKind::Speech,
        filename: "confucius4-r2t2-f16.gguf",
        url: "https://huggingface.co/cstr/confucius4-r2t2-GGUF/resolve/6a9aa41833f577a7a2f5d0a2ed61d8250c0c57b4/confucius4-r2t2-f16.gguf",
        repo_id: "cstr/confucius4-r2t2-GGUF",
        revision: "6a9aa41833f577a7a2f5d0a2ed61d8250c0c57b4",
        bytes: 4_704_800_608,
        sha256: "45f0fb2b731c0ee0d8abbbdbb856c5902a94cdc44d9e5dcedffafc295dd10509",
        license: "NetEase Youdao model license",
        ram_mib: Some(4_998),
        ram_measured: false,
        guidance: None,
    },
    // Cohere Transcribe 2 and Cohere Transcribe 2 Nano are Apache-2.0 14-language ASR conversions from the pinned cstr repositories. Upstream lists word timing and automatic language detection, not translation; Desktop exposes no translation task or target-language selector. Their RAM working sets have not been measured by Utterlane, so each entry keeps the honest unknown state and family guidance instead of an invented recommendation.
    ModelArtifact {
        id: "cohere-transcribe-2-q4_k",
        name: "Cohere Transcribe 2 Q4_K",
        family: "cohere-transcribe-2",
        family_name: "Cohere Transcribe 2",
        quant: "q4_k",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-q4_k.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-GGUF/resolve/22225efed010d41d55c7b6e188111088fab07be4/cohere-transcribe-2-q4_k.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-GGUF",
        revision: "22225efed010d41d55c7b6e188111088fab07be4",
        bytes: 1_251_917_792,
        sha256: "1d20179c4e6a1025b88be8b688e0fd3889064d81e78ba035c5dc9d1e1a722960",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Upstream reports roughly 1.7–2.7 GB working memory depending on quantization; not measured by Utterlane.",
        ),
    },
    ModelArtifact {
        id: "cohere-transcribe-2-q5_k",
        name: "Cohere Transcribe 2 Q5_K",
        family: "cohere-transcribe-2",
        family_name: "Cohere Transcribe 2",
        quant: "q5_k",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-q5_k.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-GGUF/resolve/22225efed010d41d55c7b6e188111088fab07be4/cohere-transcribe-2-q5_k.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-GGUF",
        revision: "22225efed010d41d55c7b6e188111088fab07be4",
        bytes: 1_517_371_360,
        sha256: "f13ebce25f139a2cff7055b185a54238bc63f47f849ca41cedc5592a9761bb41",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Upstream reports roughly 1.7–2.7 GB working memory depending on quantization; not measured by Utterlane.",
        ),
    },
    ModelArtifact {
        id: "cohere-transcribe-2-q6_k",
        name: "Cohere Transcribe 2 Q6_K",
        family: "cohere-transcribe-2",
        family_name: "Cohere Transcribe 2",
        quant: "q6_k",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-q6_k.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-GGUF/resolve/22225efed010d41d55c7b6e188111088fab07be4/cohere-transcribe-2-q6_k.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-GGUF",
        revision: "22225efed010d41d55c7b6e188111088fab07be4",
        bytes: 1_799_415_776,
        sha256: "ec82474c15aaa0b071b58fdb94fb989224fd4d44b1916dbcd0038b8d11a35fc9",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Upstream reports roughly 1.7–2.7 GB working memory depending on quantization; not measured by Utterlane.",
        ),
    },
    ModelArtifact {
        id: "cohere-transcribe-2-q8_0",
        name: "Cohere Transcribe 2 Q8_0",
        family: "cohere-transcribe-2",
        family_name: "Cohere Transcribe 2",
        quant: "q8_0",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-q8_0.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-GGUF/resolve/22225efed010d41d55c7b6e188111088fab07be4/cohere-transcribe-2-q8_0.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-GGUF",
        revision: "22225efed010d41d55c7b6e188111088fab07be4",
        bytes: 2_313_732_064,
        sha256: "4f9e7fa9b5af1f4f993d6984f2218ffa38502a8578dc821f99aecefbea561820",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Upstream reports roughly 1.7–2.7 GB working memory depending on quantization; not measured by Utterlane.",
        ),
    },
    ModelArtifact {
        id: "cohere-transcribe-2-nano-q4_k",
        name: "Cohere Transcribe 2 Nano Q4_K",
        family: "cohere-transcribe-2-nano",
        family_name: "Cohere Transcribe 2 Nano",
        quant: "q4_k",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-nano-q4_k.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-nano-GGUF/resolve/e6ea048e799a67d0d41085ccb48d72f34a6aaecb/cohere-transcribe-2-nano-q4_k.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-nano-GGUF",
        revision: "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
        bytes: 283_641_920,
        sha256: "8371a9b6f043166d2775094de78bf070f949959abb5739be247c5300b8deb3b6",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Lighter and faster than the 2B model; upstream reports roughly 0.5–0.7 GB working memory and modestly lower accuracy; not measured by Utterlane.",
        ),
    },
    ModelArtifact {
        id: "cohere-transcribe-2-nano-q5_k",
        name: "Cohere Transcribe 2 Nano Q5_K",
        family: "cohere-transcribe-2-nano",
        family_name: "Cohere Transcribe 2 Nano",
        quant: "q5_k",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-nano-q5_k.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-nano-GGUF/resolve/e6ea048e799a67d0d41085ccb48d72f34a6aaecb/cohere-transcribe-2-nano-q5_k.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-nano-GGUF",
        revision: "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
        bytes: 338_856_000,
        sha256: "3382370e11f8bc6bf69e98873af20fc8fdb04f30bdc57521640f740405f5acbe",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Lighter and faster than the 2B model; upstream reports roughly 0.5–0.7 GB working memory and modestly lower accuracy; not measured by Utterlane.",
        ),
    },
    ModelArtifact {
        id: "cohere-transcribe-2-nano-q6_k",
        name: "Cohere Transcribe 2 Nano Q6_K",
        family: "cohere-transcribe-2-nano",
        family_name: "Cohere Transcribe 2 Nano",
        quant: "q6_k",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-nano-q6_k.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-nano-GGUF/resolve/e6ea048e799a67d0d41085ccb48d72f34a6aaecb/cohere-transcribe-2-nano-q6_k.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-nano-GGUF",
        revision: "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
        bytes: 397_520_960,
        sha256: "77919e89a45e898e34c73c91a2cecf1d7376ff7aed42422776596a3b3753a968",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Lighter and faster than the 2B model; upstream reports roughly 0.5–0.7 GB working memory and modestly lower accuracy; not measured by Utterlane.",
        ),
    },
    ModelArtifact {
        id: "cohere-transcribe-2-nano-q8_0",
        name: "Cohere Transcribe 2 Nano Q8_0",
        family: "cohere-transcribe-2-nano",
        family_name: "Cohere Transcribe 2 Nano",
        quant: "q8_0",
        kind: ModelKind::Speech,
        filename: "cohere-transcribe-2-nano-q8_0.gguf",
        url: "https://huggingface.co/cstr/cohere-transcribe-2.0-nano-GGUF/resolve/e6ea048e799a67d0d41085ccb48d72f34a6aaecb/cohere-transcribe-2-nano-q8_0.gguf",
        repo_id: "cstr/cohere-transcribe-2.0-nano-GGUF",
        revision: "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
        bytes: 504_498_240,
        sha256: "190d17c4cc5eb57cea55d4b8dae41ec1c033c6f7e8a7bd1efcd526d0cc4e9037",
        license: "Apache-2.0",
        ram_mib: None,
        ram_measured: false,
        guidance: Some(
            "14 languages with automatic detection. Lighter and faster than the 2B model; upstream reports roughly 0.5–0.7 GB working memory and modestly lower accuracy; not measured by Utterlane.",
        ),
    },
    // Desktop design kit, "Speaker model": the upstream Q8_0 is accepted directly by CrispASR's Sortformer post-step. Keep this publisher file for the q8_0 slot; the larger re-quant is not used.
    ModelArtifact {
        id: "nemotron-3-diarization-q8_0",
        name: "NVIDIA Nemotron-3-Diarization Q8_0",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q8_0",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q8_0.gguf",
        url: "https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/Nemotron-3-Diarization.q8_0.gguf",
        repo_id: "nvidia/Nemotron-3-Diarization",
        revision: "52a432672732425e4c19765b9fec9b5810e6f4ba",
        bytes: 107_012_128,
        sha256: "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1",
        license: "OpenMDW-1.1",
        ram_mib: Some(126),
        ram_measured: true,
        guidance: None,
    },
    // Passing ladder quants from lrq3000/Nemotron-3-Diarization-GGUF at revision 53f7ef36. Q2_K failed the identity gate and is deliberately absent. Sizes, SHA-256 values and measured worker RSS come from the published manifest.json and metrics.json; the pinned files have identical bytes.
    ModelArtifact {
        id: "nemotron-3-diarization-q3_k",
        name: "NVIDIA Nemotron-3-Diarization Q3_K",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q3_k",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q3_k.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q3_k.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 48_549_184,
        sha256: "668bca03d6ca351948bf426e593d3ec0384b2cd17a6851ce03f4a1b783c3cee1",
        license: "OpenMDW-1.1",
        ram_mib: Some(72),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-iq4_xs",
        name: "NVIDIA Nemotron-3-Diarization IQ4_XS",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "iq4_xs",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.iq4_xs.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.iq4_xs.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 58_463_296,
        sha256: "efb58508be03113116b956c4f4a2a70a82476fff7f6d206b90348f2e9b75f08c",
        license: "OpenMDW-1.1",
        ram_mib: Some(81),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-iq4_nl",
        name: "NVIDIA Nemotron-3-Diarization IQ4_NL",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "iq4_nl",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.iq4_nl.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.iq4_nl.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 61_513_792,
        sha256: "e443404b42e574a1bc29e3d7157d45bc14e3a98600da02b525cc14501d78757a",
        license: "OpenMDW-1.1",
        ram_mib: Some(82),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-q4_0",
        name: "NVIDIA Nemotron-3-Diarization Q4_0",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q4_0",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q4_0.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q4_0.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 61_513_792,
        sha256: "4007fc7c15777f11fb923231e0b0c99bc799cc417412d8783e07e3af6ac06f41",
        license: "OpenMDW-1.1",
        ram_mib: Some(82),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-q4_k",
        name: "NVIDIA Nemotron-3-Diarization Q4_K",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q4_k",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q4_k.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q4_k.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 61_513_792,
        sha256: "898e4ef00883b70a32bb2450a2ce984fef83868d27d101b977ae90dc6f56bc93",
        license: "OpenMDW-1.1",
        ram_mib: Some(85),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-q4_1",
        name: "NVIDIA Nemotron-3-Diarization Q4_1",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q4_1",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q4_1.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q4_1.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 67_614_784,
        sha256: "058fa522ec34d8b52f55cdeeceac0dd4cd2f89bda1760193b47b9ff6760c9f10",
        license: "OpenMDW-1.1",
        ram_mib: Some(88),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-q5_0",
        name: "NVIDIA Nemotron-3-Diarization Q5_0",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q5_0",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q5_0.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q5_0.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 73_715_776,
        sha256: "c44d0e941038049b39ffcb10181fcb759f8c22ae91d763efbc48176e2863d481",
        license: "OpenMDW-1.1",
        ram_mib: Some(93),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-q5_1",
        name: "NVIDIA Nemotron-3-Diarization Q5_1",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q5_1",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q5_1.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q5_1.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 79_816_768,
        sha256: "2dd98668708ab359673deb5d8e68e7ccdaad969429703f05be7cdcd38983e37e",
        license: "OpenMDW-1.1",
        ram_mib: Some(100),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-q5_k",
        name: "NVIDIA Nemotron-3-Diarization Q5_K",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q5_k",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q5_k.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q5_k.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 73_715_776,
        sha256: "28ab2ef94b80c694099952a7eed70a21682f5362c4399d97886b2d8d5e4235aa",
        license: "OpenMDW-1.1",
        ram_mib: Some(96),
        ram_measured: true,
        guidance: None,
    },
    ModelArtifact {
        id: "nemotron-3-diarization-q6_k",
        name: "NVIDIA Nemotron-3-Diarization Q6_K",
        family: "nemotron-3-diarization",
        family_name: "NVIDIA Nemotron-3-Diarization",
        quant: "q6_k",
        kind: ModelKind::Speaker,
        filename: "Nemotron-3-Diarization.q6_k.gguf",
        url: "https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF/resolve/53f7ef3647a1df113c8900bea672a4aefcad2a84/Nemotron-3-Diarization.q6_k.gguf",
        repo_id: "lrq3000/Nemotron-3-Diarization-GGUF",
        revision: "53f7ef3647a1df113c8900bea672a4aefcad2a84",
        bytes: 86_680_384,
        sha256: "f0916ea289ce675de28ba95863ddbcb13c60d378a421528c820ed69ac27c904a",
        license: "OpenMDW-1.1",
        ram_mib: Some(108),
        ram_measured: true,
        guidance: None,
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
    pub fn verify_file(&self, file: &File) -> Result<(), AsrError> {
        verify_file_bytes(file, self.bytes, self.sha256)
    }

    /// Read the stored architecture for compatibility checks after acquisition.
    pub fn architecture(&self, path: &Path) -> Result<String, AsrError> {
        let architecture = gguf::architecture(path)?;
        if !super::supported_architecture(self.kind, &architecture) {
            return Err(AsrError::InvalidSelection(
                "This GGUF architecture is not supported by this Utterlane build.",
            ));
        }
        Ok(architecture)
    }
}

/// Verify an opened GGUF against a complete size and SHA-256 pin. The caller still owns the file and the pathname.
pub fn verify_file_bytes(file: &File, bytes: u64, sha256: &str) -> Result<(), AsrError> {
    let mut file = file;
    let metadata = file
        .metadata()
        .map_err(|e| AsrError::Io("Inspect catalog GGUF", e))?;
    if metadata.len() != bytes {
        return Err(AsrError::InvalidSelection(
            "File size does not match the selected catalog model.",
        ));
    }
    file.rewind()
        .map_err(|e| AsrError::Io("Rewind catalog GGUF", e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file.take(bytes.saturating_add(1)));
    let mut magic = [0; 4];
    reader
        .read_exact(&mut magic)
        .map_err(|e| AsrError::Io("Read GGUF header", e))?;
    if &magic != b"GGUF" {
        return Err(AsrError::InvalidSelection(
            "The selected model is not a GGUF file.",
        ));
    }
    let mut hash = Sha256::new();
    hash.update(magic);
    let read =
        io::copy(&mut reader, &mut hash).map_err(|e| AsrError::Io("Verify catalog GGUF", e))?;
    if read + magic.len() as u64 != bytes
        || !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(sha256)
    {
        return Err(AsrError::InvalidSelection(
            "SHA-256 does not match the selected catalog model.",
        ));
    }
    Ok(())
}

/// A verified speaker-model pin. It covers both native catalog quants and user-added files whose persisted catalog carries the same size and SHA-256.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpeakerPin {
    pub bytes: u64,
    pub sha256: String,
}

/// Resolve the selected speaker file by size and then SHA-256 across every native quant and every persisted Hugging Face catalog. This is the capability gate for speaker labeling.
pub fn speaker_pin_for(path: &Path) -> Result<SpeakerPin, AsrError> {
    let bytes = std::fs::metadata(path)
        .map_err(|e| AsrError::Io("Inspect speaker model", e))?
        .len();
    let file = open_gguf(path)?;
    for entry in MODEL_CATALOG
        .iter()
        .filter(|entry| entry.kind == ModelKind::Speaker && entry.bytes == bytes)
    {
        if entry.verify_file(&file).is_ok() {
            return Ok(SpeakerPin {
                bytes: entry.bytes,
                sha256: entry.sha256.to_owned(),
            });
        }
    }
    if let Some(pin) = custom::pin_for_file(path)
        .map_err(|e| AsrError::Io("Inspect added speaker model pin", e))?
    {
        verify_file_bytes(&file, pin.bytes, &pin.sha256)?;
        let architecture = gguf::architecture(path)?;
        if !super::supported_architecture(ModelKind::Speaker, &architecture) {
            return Err(AsrError::InvalidSelection(
                "The selected speaker model uses an architecture this build cannot run.",
            ));
        }
        return Ok(pin);
    }
    Err(AsrError::InvalidSelection(
        "The selected file is not a verified speaker model.",
    ))
}
