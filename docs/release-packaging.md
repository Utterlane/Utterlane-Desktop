# Windows release packaging

`scripts/package_windows.py` turns a built Windows x64 release into one self-contained folder, then verifies that folder against a byte-for-byte manifest. It exists because the application and its speech engine locate helpers by exact filename beside the executable: a package that contains only `utterlane.exe` starts, but silently loses transcription, speaker labels and compressed imports.

The script uses only the Python standard library and never downloads anything. To run the whole local build, staging, packaging and verification from a clean checkout in one command, use the [local release entry point](release-build.md) instead of assembling the inputs by hand.

## What the package must contain

The release folder `Utterlane-Desktop-<version>-windows-x64/` contains:

| Relative path | Source | Why it is required |
| --- | --- | --- |
| `utterlane.exe` | `--exe` | The application. It is copied under this exact name. |
| `utterlane-updater.exe` | `--updater` | The portable swap helper copied out by the runtime before applying an explicit app update. |
| `engine.json` | generated | The runtime-readable engine identity: schema, engine ID derived from the pinned revisions, normalized version, revisions, platform, minimum application version and SHA-256 inventory of every file under `crispasr/`. |
| `utterlane-audio-codec.exe` | `--codec` | The FFmpeg worker resolved beside the executable in `crates/local-asr/src/media.rs`. |
| `avcodec-62.dll`, `avformat-62.dll`, `avutil-60.dll`, `swresample-6.dll` | beside `--codec` | The worker loads these matching shared libraries. |
| `crispasr/crispasr.dll` | `--crispasr-dir` | The resident speech engine resolves this DLL beside the engine executable. This copy is the generic x86-64 baseline. |
| `crispasr/crispasr.exe` | `--crispasr-dir` | The bundled engine entry point. This copy is the generic x86-64 baseline. |
| `crispasr/avx2/...`, `crispasr/avx512/...` | `--crispasr-dir` | The same complete engine set built for AVX2 and AVX-512 CPUs. `crates/local-asr/src/cpu.rs` picks the most capable tier the host CPU supports at startup; a machine that supports neither keeps the baseline. |
| `crispasr/utterlane-speech-worker.exe` | `--crispasr-dir` | The resident speech worker resolved by `crates/local-asr/src/resident.rs`. |
| `crispasr/utterlane-speaker-stream.exe` | `--crispasr-dir` | The live speaker-label worker launched by `crates/local-asr/src/speaker_stream.rs`. |
| `crispasr/ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll` | `--crispasr-dir` | CrispASR's inference runtime. `ggml-cpu.dll` carries the tier's instruction set, so the three copies must be three different builds; the packager refuses a package where they are not. |
| `crispasr/msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` | `--crispasr-dir` | The engine's MSVC C runtime. Each tier directory carries its own copies because Windows resolves a DLL beside the executable that loads it, not beside the package root. The tier build disables OpenMP, so no OpenMP runtime is required or packaged. |
| `crispasr/LICENSE.txt`, `crispasr/THIRD_PARTY_NOTICES.txt` | `--crispasr-dir` | CrispASR and bundled third-party notices. |
| `licenses/FFmpeg-LGPL-3.0.txt`, `licenses/FFmpeg-LICENSE.md` | codec stage | FFmpeg's LGPL text and licensing explanation at the pinned revision. |
| `licenses/FFmpeg-build.txt`, `licenses/FFmpeg-build-windows.py` | codec stage | Captured configure settings and Windows build recipe. |
| `licenses/FFmpeg-THIRD-PARTY-NOTICES.txt`, `licenses/OpenCORE-AMR-LICENSE.txt`, `licenses/OpenCORE-AMR-NOTICE.txt` | codec stage | Third-party notice, license, and upstream attribution for the OpenCORE AMR decoders in libavcodec. |
| `licenses/FFmpeg-SOURCE.txt`, `licenses/FFmpeg-SOURCE-INVENTORY.json` | codec stage | Verified source and binary URLs, byte sizes, revisions and SHA-256 pins. |
| `LICENSE` | `licenses/GPL-3.0-only.txt` | The linked application is GPL-3.0-only. |
| `NOTICE` | generated | Distribution terms, bundled-component notices and the corresponding-source pointer. |
| `README.txt` | generated | A short run and licensing note for the recipient. |
| `manifest.json` | generated | Version, source commit and SHA-256 for every packaged file except itself. |

The [Windows release codec pin](../native/audio-codec/windows-release-codec.json) names the published runtime ZIP, source bundle, exact worker and DLL bytes, and their matching notices. The separate historical SDK pin is retained for reproducing historical source records.

The checked-in [`native/release-update.json`](../native/release-update.json) declares the engine minimum application version (`0.51.0`, the first update-center release) and the per-platform application and engine `data_migrations` lists that are copied into the generated update manifest. Migration lists stay empty until a migration actually ships; the packager validates the metadata and refuses a floor newer than the release version being packaged. The packager also records the exact pinned revisions (`c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9` for CrispASR and `b2c04a757044b418009c9ec7b36485429f0b714e` for ggml) in `engine.json` and refuses a `--crispasr-revision` or `--ggml-revision` that differs from the canonical pins. A second engine-only archive, `Utterlane-CrispASR-<engine_id>-windows-x64.zip`, is built from the same staged engine tree with one top-level folder containing `engine.json` and `crispasr/...`, including all three tiers and notices, and no `.gguf`.

## Models are never packaged

A release package carries **no model weights**. The script refuses any source whose package path or file name ends in `.gguf`, refuses a `.gguf` found in the assembled tree, and refuses a manifest or folder entry that names one. The release workflow makes the same check twice more, on the manifest and on the actual ZIP entries.

This is a product rule, not a size preference. From 0.31.1 through 0.32.2 the Windows ZIP was about 811 MB and the Linux tarball about 847 MB, of which 781,354,528 bytes (96.35% and 92.25%) were two GGUFs. The package did not make first run work either: `models_directory` in `crates/iced-app/src/models.rs` resolves `<app data>/models`, never a folder beside the executable, so the recipient still had to select the shipped files in Settings. The runtime download path already satisfies the need: `catalog()` pins each model's Hugging Face repository, revision, byte size and SHA-256, `download_model()` verifies the complete transfer, and the UI asks for explicit confirmation with the size and source before it starts.

A build that carries weights is refused rather than warned about, because the failure mode is expensive and silent: the archive grows by 781 MB, every download and every artifact copy pays for it, and nothing in the app uses the bundled copy automatically. `python -B -m unittest tests.test_package_windows` proves the rule for the folder, the ZIP, the verifier and the removed command-line arguments. The catalog also offers the Apache-2.0 Cohere Transcribe 2 and Cohere Transcribe 2 Nano GGUF conversions pinned to `cstr/cohere-transcribe-2.0-GGUF` revision `22225efed010d41d55c7b6e188111088fab07be4` and `cstr/cohere-transcribe-2.0-nano-GGUF` revision `e6ea048e799a67d0d41085ccb48d72f34a6aaecb`; the repository records use the upstream `CohereLabs/cohere-transcribe-2.0` card at revision `e7a14c47621a0b2f905fe22e42f601ac0e218201` and `CohereLabs/cohere-transcribe-2.0-nano` card at revision `d99838e261282b5198596c33d7a106ca66230ff0`. These records live only under [`native/models/licenses/`](../native/models/licenses) and are never package payloads; the zero-weight guards above are unchanged.

## Engine instruction-set tiers

ggml compiles for the machine that builds it: `GGML_NATIVE` defaults to `ON`, and with MSVC ggml runs `FindSIMD.cmake`, which compiles and runs small probes and then compiles `ggml-cpu` with `/arch:AVX2` or `/arch:AVX512`. A runner with AVX-512 therefore produced an engine that refused to start anywhere else. That was the 0.31.0-0.31.2 Windows regression: their `ggml-cpu.dll` required `AVX512F/AVX2/FMA/F16C/AVX`, and every other CPU failed CrispASR's own startup guard with an illegal-instruction warning.

The release builds the pinned source once per tier and ships a complete engine for each:

| Package directory | Tier file | Compiler switch | Runs on |
| --- | --- | --- | --- |
| `crispasr/` | `native/tiers/baseline.cmake` | default x64 (SSE2) | any x86-64 CPU |
| `crispasr/avx2/` | `native/tiers/avx2.cmake` | `/arch:AVX2` plus BMI2 | AVX2, FMA, F16C and BMI2 (Intel Haswell 2013+, AMD Excavator 2015+) |
| `crispasr/avx512/` | `native/tiers/avx512.cmake` | `/arch:AVX512` plus the AVX2 set | those features plus AVX512F (Skylake-X 2017+) |

The definitions live only in [`native/crispasr-windows-tier.cmake`](../native/crispasr-windows-tier.cmake); the per-tier files pre-load it through `cmake -C`. Do not pass the tier with `-D`: CMake processes `-C` scripts before `-D` entries, so `-DUTTERLANE_CPU_TIER=baseline` alongside `-C native/tiers/avx2.cmake` would leave AVX2 switches in place under a `baseline` cache entry.

The shared tier file also pins the Windows CPU-only engine options in the CMake cache. `GGML_OPENMP=OFF` and `CMAKE_DISABLE_FIND_PACKAGE_OpenMP=TRUE` match Mobile and Desktop Unix and remove the OpenMP runtime dependency; `GGML_BACKEND_DL=OFF` links the CPU backend without dynamic backend modules; `GGML_CPU_KLEIDIAI=OFF` matches Mobile and excludes the ARM-only fetched kernels; `GGML_LLAMAFILE=ON` preserves the pinned CrispASR CPU tinyBLAS default that Mobile also selects; `CRISPASR_MEL_BLAS=OFF` matches Mobile and Desktop Unix; and `GGML_CUDA`, `GGML_VULKAN`, `GGML_METAL`, `GGML_BLAS`, `GGML_HIP`, `GGML_SYCL`, `GGML_MUSA`, `GGML_RPC` and `GGML_WEBGPU` are explicitly off for the CPU-only Windows package. The standalone speaker worker includes the same tier file, so both executables in a tier share the configuration. The release workflow asserts these configured cache values before building; `python -B -m unittest tests.test_windows_engine_config tests.test_package_windows` exercises a real CMake tier preload configure and the packager's OpenMP-free tier contract.

At runtime `crates/local-asr/src/cpu.rs` detects the host instruction sets and launches the most capable installed tier, falling back to `crispasr/` itself. The choice is derived from the application's own directory, so the CLI, the resident speech worker and the speaker worker all use the same engine. `utterlane-desktop engine` prints the choice and the detected sets, which is the quickest way to diagnose a CPU report.

Each tier is a complete copy because the executables import `ggml-cpu.dll` by name and Windows resolves that name beside the executable that loads it, not beside the package root. That is why every tier directory also carries the MSVC C runtime; it carries no OpenMP runtime because the tier build disables OpenMP. The packager refuses a package whose three `ggml-cpu.dll` files are not three distinct builds, so a staging loop cannot quietly ship the AVX-512 engine in all three directories.

## Prerequisites

Build the release executable first, for example with the repository's build-scratch workflow. Stage the qualified codec into a new directory:

```text
python -B scripts/windows_codec_release.py --stage <codec-staging>
```

The stage downloads and verifies both first-party release assets, including the FFmpeg and OpenCORE AMR source archives inside the source bundle. It stages only the worker, four DLLs and matching notices. For offline rehearsal add `--runtime-zip <published-windows-zip> --source-bundle <published-sources-tar.gz>`; the same checks apply. The packager itself remains offline.

Use the CrispASR bundle that was actually exercised with the release executable. Do not assemble a folder from files chosen by name alone. The bundle holds the generic x86-64 engine directly in the folder and one complete engine in each of `avx2/` and `avx512/`. Build each tier from the pinned source with its pre-load file, and each speaker worker with the matching `-DUTTERLANE_CPU_TIER`:

```text
cmake -C native/tiers/avx2.cmake -S <crispasr-source> -B <build-avx2> -A x64 ^
  -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=ON ^
  -DCRISPASR_BUILD_TESTS=OFF -DCRISPASR_BUILD_SERVER=OFF
cmake --build <build-avx2> --config Release --target crispasr-cli --target crispasr-lib
cmake -S native/speaker-stream -B <speaker-avx2> -A x64 -DCMAKE_BUILD_TYPE=Release ^
  -DCRISPASR_SOURCE=<crispasr-source> -DUTTERLANE_CPU_TIER=avx2
cmake --build <speaker-avx2> --config Release --target utterlane-speaker-stream
```

Repeat with `native/tiers/baseline.cmake` / `-DUTTERLANE_CPU_TIER=baseline` for the folder root and `native/tiers/avx512.cmake` / `-DUTTERLANE_CPU_TIER=avx512` for the third tier. Copy the five CrispASR runtime files (`crispasr.exe`, `crispasr.dll`, `ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll`) of each tier from `<build>/bin/Release` into its directory, then add the three MSVC C runtime DLLs, the resident speech worker and that tier's speaker worker beside them, as the workflow's staging step does.

No model file is an input. Do not download weights for a release and do not add a `models/` directory: the packager and the workflow refuse a `.gguf` anywhere in the folder, manifest or ZIP. Confirm the archive is in the tens of megabytes rather than hundreds; a package near 800 MB carried weights even when it launched. The operator still exercises recognition and live speaker labels after the app has downloaded a model of their choice.

Use the verified codec stage directly. The packager checks the assembled files against the codec pin before writing its output, and the workflow checks again after extracting the ZIP. A self-consistent package manifest cannot qualify substituted worker, library or notice bytes.

## Assemble

From the repository root:

```text
python scripts/package_windows.py `
  --exe <release>/utterlane.exe `
  --updater <release>/utterlane-updater.exe `
  --codec <codec-staging>/utterlane-audio-codec.exe `
  --crispasr-dir <crispasr-bundle> `
  --version 0.51.0 `
  --engine-version "CrispASR 1.2.3" `
  --crispasr-revision c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9 `
  --ggml-revision b2c04a757044b418009c9ec7b36485429f0b714e `
  --update-metadata native/release-update.json `
  --out <release-output> `
  --zip
```

`--engine-version` is the normalized single-line output of the baseline `crispasr.exe --version`. `--update-metadata` defaults to `native/release-update.json`; `--updater`, `--engine-version`, `--crispasr-revision` and `--ggml-revision` are required. There is no model argument. `--speech-model`, `--speaker-model` and `--model-pin` were removed with the bundled mode, and passing one is an argument error rather than a quietly ignored option.

The script prints the package path, file count, total bytes, the ZIP SHA-256 when `--zip` is used, and the engine-only archive path, byte count and SHA-256. It records the source commit from Git `HEAD`; pass `--source-commit` when packaging binaries built from a different commit. It derives the repository URL from `origin`; pass `--source-url` when the checkout has no remote.

The script writes into a temporary sibling directory and renames it into place only after every file and `manifest.json` are complete. A preflight failure therefore leaves no partial package, and an existing package or archive is never overwritten.

## Verify an assembled folder

```text
python scripts/package_windows.py --verify-only <release-output>/Utterlane-Desktop-0.30.0-windows-x64
python -B scripts/windows_codec_release.py --verify-package <release-output>/Utterlane-Desktop-0.30.0-windows-x64
```

Verification checks every manifest entry for presence, byte size and SHA-256, rejects files that are not listed in the manifest, requires `utterlane-updater.exe` and `engine.json`, verifies the `engine.json` inventory against every staged `crispasr/` file, and checks the identity platform, pinned revisions and release metadata compatibility. It does not modify the folder. A release is not qualified merely because assembly succeeded: run this check on the exact folder or extracted ZIP that will be published, and verify the engine-only archive through the same release-set gate.

## Automated Windows release workflow

[`.github/workflows/desktop-release.yml`](../.github/workflows/desktop-release.yml) automates the procedure above for a version tag and for a manual dispatch. It does not replace the licensing or acceptance gates; it runs the same packager and verifies the exact folder and ZIP.

| Event | Ref | Build and package | Upload workflow artifact | Attach to a GitHub release |
| --- | --- | --- | --- | --- |
| Push of a `v*` tag | Tag | Yes | Yes | Only when `UTTERLANE_DESKTOP_RELEASE` is exactly `true` |
| Manual dispatch | Tag | Yes | Yes | Never |
| Manual dispatch | Branch | Yes | Yes | Never |

The product release version comes from `crates/desktop/Cargo.toml`, not from `crates/iced-app/Cargo.toml`; the 0.31.0 release paired a 0.31.0 desktop product with a 0.34.0 UI crate. A tag run also requires the tag to be exactly `v` followed by that version, so a mismatched tag fails before anything is packaged. A manual dispatch from a branch uses the version in the checkout.

The workflow verifies the codec and corresponding source before the Windows builds. It runs the existing Windows CI gates plus the `update` and `updater` tests, then builds the release `utterlane.exe`, the resident `utterlane-speech-worker.exe`, the portable `utterlane-updater.exe` helper, and the pinned CrispASR engine **once per CPU tier** with its speaker worker. The per-tier compile switch stays asserted, the packager refuses three tiers that share one `ggml-cpu.dll`, and executing the AVX-512 tier requires compatible hardware. The CrispASR source and `ggml` revisions are recorded in [`native/speaker-stream/README.md`](../native/speaker-stream/README.md) and unchanged; the workflow captures the normalized baseline `crispasr.exe --version` as the engine version. The workflow downloads no model and refuses a manifest, ZIP or engine archive entry ending in `.gguf`.

Packaging uses the same invocation documented above and verifies both the assembled folder and the extracted ZIP. It also checks the extracted codec against the pin and runs the existing native worker protocol suite there, including real 3GP/AMR import and an M4A/AAC round trip without a separate FFmpeg installation. The workflow records the manifest entry count, package bytes, ZIP bytes, ZIP SHA-256 and engine archive bytes/SHA-256 in the run summary and uploads both the application ZIP and the `Utterlane-CrispASR-<engine_id>-windows-x64.zip` engine archive as workflow artifacts with 30-day retention. The Cargo cache contains only the registry download cache, never a shared `target/` directory.

The 0.31.0 ZIP had 29 entries in `manifest.json` and therefore 30 ZIP entries including `manifest.json` itself; the release note's "29 files" counts manifest entries. Use the manifest, not the prose count, when comparing a package. A model-less package is back near that entry count and weighs tens of megabytes: the 0.32.3 candidate is expected around the 0.31.0 figure rather than the 0.31.1-0.32.2 sizes, which included 781,354,528 bytes of weights.

Publication is a separate opt-in gate. The complete release-set job also requires the three [native Unix package jobs](release-packaging-unix.md) to pass. It runs only on a tag push and with the repository variable `UTTERLANE_DESKTOP_RELEASE` exactly `true`. Before any upload it generates `Utterlane-Desktop-<version>-update.json` from the exact staged application and engine archives plus `native/release-update.json`, then verifies the exact 15-asset set: the Windows application ZIP, three Unix runtime archives, three Unix corresponding-source archives, three Unix release manifests, four engine-only archives and the update manifest. It checks version, source commit, sizes, SHA-256 digests, engine identity/revisions, migration declarations and `.gguf` refusal, refusing missing, extra, unsafe or mismatched staged files. It attaches only that verified set to the exact tag's existing draft; previously attached bytes are reused only when the release reports the same size and SHA-256 digest. The job verifies the numeric draft release ID and reads back all 15 reported asset sizes and GitHub `sha256:` digests. It does not overwrite mismatched assets or publish the draft. Windows package signing and the ordinary app journey in a clean location remain manual gates; the operator must let the app download a model (or select a local one) and then check recognition and live speaker labels.

## Failure reporting

All missing or unusable inputs are reported together, for example:

```text
Preflight failed; no package was written.
5 required item(s) are missing or unusable:
  - utterlane-audio-codec.exe: missing (C:\...\utterlane-audio-codec.exe)
  - avcodec-62.dll: missing (C:\...\avcodec-62.dll)
  ...
```

Exit status is zero on success and one on a preflight or verification refusal. This makes the script usable as a release gate in a local procedure or CI job.

The codec stage fails before packaging if either pinned asset is unavailable, has changed bytes, or lacks a required member. Keep both pinned release assets publicly available while any release references them; the source link in shipped packages points there. If a route breaks, restore the exact asset at the pinned location or qualify a replacement with matching corresponding source and update the pin through review. A runner cache, an unpinned mirror, or a WAV-only package cannot satisfy this gate.

## Licensing and distribution boundary

`utterlane.exe` links `crates/platform-actions` and is distributed under GPL-3.0-only. `NOTICE` and `README.txt` name that obligation and point to the source tree and source archive for the exact commit. Original Utterlane source outside `crates/platform-actions` retains Apache-2.0. The CrispASR bundle is MIT.

No model is redistributed, so a package carries no model licence obligation. The models the catalog offers keep their own terms: Moondream Parakeet Ultra Q8_0 is CC-BY-4.0, NVIDIA Nemotron-3-Diarization Q8_0 is OpenMDW-1.1, and Cohere Transcribe 2 and Cohere Transcribe 2 Nano are Apache-2.0 from the conversion revisions above. Keep [`native/models/licenses/`](../native/models/licenses) as the repository record of those licenses and model cards for the model a user downloads; it is not a package input. A downloaded model remains the user's copy under the upstream terms, and the application shows the licence before the download starts.

The [audio codec README](../native/audio-codec/README.md#distribution-boundary) records the approved worker, FFmpeg and OpenCORE AMR terms. The package carries matching notices, configuration, build recipe and source inventory. The packager refuses missing files, and release verification checks their exact bytes against the codec pin.

The script does not sign binaries, build an installer, upload a release or qualify the codec, engine or model. Those remain separate release gates.
