---
license: cc-by-4.0
base_model: moondream/parakeet-ultra
tags:
- gguf
- ggml
- crispasr
- parakeet
- speech-to-text
pipeline_tag: automatic-speech-recognition
---

# parakeet-ultra — GGUF (CrispASR)

GGUF conversion of [moondream/parakeet-ultra](https://huggingface.co/moondream/parakeet-ultra) for [CrispASR](https://github.com/CrispStrobe/CrispASR). Use `-m parakeet-ultra` to auto-download Q4_K, or `--backend parakeet -m <gguf>`.

parakeet-tdt-0.6b-v3 architecture, shipped by moondream in transformers' `ParakeetForTDT` format. The converter maps the HF tensor names onto CrispASR's parakeet layout and synthesises NeMo's featurizer filterbank.

| file | notes |
|---|---|
| `parakeet-ultra-q4_k.gguf` | registry default |
| `parakeet-ultra-q8_0.gguf` | |
| `parakeet-ultra-f16.gguf` | |

## Verification

Reference: transformers `ParakeetForTDT`. The independent check is moondream's own **Photon** runtime.

- **Diff harness (F16):** mel, subsampling, all 24 encoder layers and the encoder output pass, on jfk (11 s, English) and a German clip.
- **Transcripts:** F16, Q8_0 and Q4_K are identical to transformers and to Photon on both clips.

```
en: And so, my fellow Americans, ask not what your country can do for you, ask what you can do for your country.
de: Guten Morgen, die Sitzung beginnt heute um 9 Uhr im großen Saal.
```

Licence: CC-BY-4.0, as the original.
