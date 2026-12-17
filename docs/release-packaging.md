# Windows release packaging

`scripts/package_windows.py` turns a built Windows x64 release into one self-contained folder, then verifies that folder against a byte-for-byte manifest. It exists because the application and its speech engine locate helpers by exact filename beside the executable: a package that contains only `utterlane.exe` starts, but silently loses transcription, speaker labels and compressed imports.

The script uses only the Python standard library and never downloads anything.

## What the package must contain

The release folder `Utterlane-Desktop-<version>-windows-x64/` contains:

| Relative path | Source | Why it is required |
| --- | --- | --- |
| `utterlane.exe` | `--exe` | The application. It is copied under this exact name. |
| `utterlane-audio-codec.exe` | `--codec` | The FFmpeg worker resolved beside the executable in `crates/local-asr/src/media.rs`. |
| `avcodec-62.dll`, `avformat-62.dll`, `avutil-60.dll`, `swresample-6.dll` | beside `--codec` | The pinned Windows FFmpeg SDK is a shared build. The worker cannot start without these libraries. |
| `crispasr/crispasr.dll` | `--crispasr-dir` | The resident speech engine resolves this DLL beside the engine executable. This copy is the generic x86-64 baseline. |
| `crispasr/crispasr.exe` | `--crispasr-dir` | The bundled engine entry point. This copy is the generic x86-64 baseline. |
| `crispasr/avx2/...`, `crispasr/avx512/...` | `--crispasr-dir` | The same complete engine set built for AVX2 and AVX-512 CPUs. `crates/local-asr/src/cpu.rs` picks the most capable tier the host CPU supports at startup; a machine that supports neither keeps the baseline. |
| `crispasr/utterlane-speech-worker.exe` | `--crispasr-dir` | The resident speech worker resolved by `crates/local-asr/src/resident.rs`. |
| `crispasr/utterlane-speaker-stream.exe` | `--crispasr-dir` | The live speaker-label worker launched by `crates/local-asr/src/speaker_stream.rs`. |
| `crispasr/ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll` | `--crispasr-dir` | CrispASR's inference runtime. `ggml-cpu.dll` carries the tier's instruction set, so the three copies must be three different builds; the packager refuses a package where they are not. |
| `crispasr/msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll` | `--crispasr-dir` | The engine's MSVC C runtime. Each tier directory carries its own copies because Windows resolves a DLL beside the executable that loads it, not beside the package root. The tier build disables OpenMP, so no OpenMP runtime is required or packaged. |
| `crispasr/LICENSE.txt`, `crispasr/THIRD_PARTY_NOTICES.txt` | `--crispasr-dir` | CrispASR and bundled third-party notices. |
| `licenses/FFmpeg-LGPL-3.0.txt` | `native/audio-codec/licenses/` | LGPL v3 text from the pinned SDK. |
| `licenses/FFmpeg-LICENSE.md` | `native/audio-codec/licenses/` | FFmpeg's licensing explanation at the pinned revision. |
| `licenses/FFmpeg-build.txt` | `native/audio-codec/licenses/` | Captured SDK build configuration. |
| `licenses/FFmpeg-THIRD-PARTY-NOTICES.txt` | `native/audio-codec/licenses/` | Third-party component notice and upstream source index. |
| `licenses/FFmpeg-Builds-MIT.txt` | `native/audio-codec/licenses/` | FFmpeg-Builds build-tooling license. |
| `licenses/FFmpeg-SOURCE.txt` | `native/audio-codec/ffmpeg-windows-x64-source-record.txt` | SDK URL, byte size, SHA-256, upstream revisions, build recipe and packaged binary hashes. |
| `licenses/FFmpeg-SOURCE-INVENTORY.json` | `native/audio-codec/ffmpeg-windows-x64-sources.json` | Source coordinates for every third-party build input. |
| `LICENSE` | `licenses/GPL-3.0-only.txt` | The linked application is GPL-3.0-only. |
| `NOTICE` | generated | Distribution terms, bundled-component notices and the corresponding-source pointer. |
| `README.txt` | generated | A short run and licensing note for the recipient. |
| `manifest.json` | generated | Version, source commit and SHA-256 for every packaged file except itself. |

The four FFmpeg names follow the current pin in `native/audio-codec/ffmpeg-windows-x64.toml`. Update `FFMPEG_RUNTIME_DLLS` in the script when that pin changes. The script checks that each library is present and hashes it; qualification against the pinned upstream archive remains the job of the native codec build.

## Models are never packaged

A release package carries **no model weights**. The script refuses any source whose package path or file name ends in `.gguf`, refuses a `.gguf` found in the assembled tree, and refuses a manifest or folder entry that names one. The release workflow makes the same check twice more, on the manifest and on the actual ZIP entries.

This is a product rule, not a size preference. From 0.31.1 through 0.32.2 the Windows ZIP was about 811 MB and the Linux tarball about 847 MB, of which 781,354,528 bytes (96.35% and 92.25%) were two GGUFs. The package did not make first run work either: `models_directory` in `crates/iced-app/src/models.rs` resolves `<app data>/models`, never a folder beside the executable, so the recipient still had to select the shipped files in Settings. The runtime download path already satisfies the need: `catalog()` pins each model's Hugging Face repository, revision, byte size and SHA-256, `download_model()` verifies the complete transfer, and the UI asks for explicit confirmation with the size and source before it starts.

A build that carries weights is refused rather than warned about, because the failure mode is expensive and silent: the archive grows by 781 MB, every download and every artifact copy pays for it, and nothing in the app uses the bundled copy automatically. `python -B -m unittest tests.test_package_windows` proves the rule for the folder, the ZIP, the verifier and the removed command-line arguments.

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

Build the release executable first, for example with the repository's build-scratch workflow. Build and install the codec worker with a separately obtained, pinned FFmpeg SDK:

```text
cmake -S native/audio-codec -B <build> -DFFMPEG_ROOT=<extracted-sdk> -DBUILD_TESTING=OFF
cmake --build <build> --config Release
cmake --install <build> --config Release --prefix <codec-staging>
```

`cmake --install` stages `utterlane-audio-codec.exe` and its four matching DLLs in `<codec-staging>/bin/`. Pass that worker as `--codec`; the script finds the DLLs beside it. The repository does not fetch FFmpeg, and the packaging script does not either.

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

Do not use a codec worker copied from an ad hoc test staging directory. Rebuild and install the worker for the release from the pinned SDK, and record the source commit used for the binaries. Two local builds can share a filename but differ in bytes; `manifest.json` records what was shipped, but it cannot prove that the worker was qualified.

## Assemble

From the repository root:

```text
python scripts/package_windows.py `
  --exe <release>/utterlane.exe `
  --codec <codec-staging>/bin/utterlane-audio-codec.exe `
  --crispasr-dir <crispasr-bundle> `
  --version 0.31.1 `
  --out <release-output> `
  --zip
```

There is no model argument. `--speech-model`, `--speaker-model` and `--model-pin` were removed with the bundled mode, and passing one is an argument error rather than a quietly ignored option.

The script prints the package path, file count, total bytes and the ZIP SHA-256 when `--zip` is used. It records the source commit from Git `HEAD`; pass `--source-commit` when packaging binaries built from a different commit. It derives the repository URL from `origin`; pass `--source-url` when the checkout has no remote.

The script writes into a temporary sibling directory and renames it into place only after every file and `manifest.json` are complete. A preflight failure therefore leaves no partial package, and an existing package or archive is never overwritten.

## Verify an assembled folder

```text
python scripts/package_windows.py --verify-only <release-output>/Utterlane-Desktop-0.30.0-windows-x64
```

Verification checks every manifest entry for presence, byte size and SHA-256, and rejects files that are not listed in the manifest. It does not modify the folder. A release is not qualified merely because assembly succeeded: run this check on the exact folder or extracted ZIP that will be published.

## Automated Windows release workflow

[`.github/workflows/desktop-release.yml`](../.github/workflows/desktop-release.yml) automates the procedure above for a version tag and for a manual dispatch. It does not replace the licensing or acceptance gates; it runs the same packager and verifies the exact folder and ZIP.

| Event | Ref | Build and package | Upload workflow artifact | Attach to a GitHub release |
| --- | --- | --- | --- | --- |
| Push of a `v*` tag | Tag | Yes | Yes | Only when `UTTERLANE_DESKTOP_RELEASE` is exactly `true` |
| Manual dispatch | Tag | Yes | Yes | Only when `UTTERLANE_DESKTOP_RELEASE` is exactly `true` |
| Manual dispatch | Branch | Yes | Yes | Never |

The product release version comes from `crates/desktop/Cargo.toml`, not from `crates/iced-app/Cargo.toml`; the 0.31.0 release paired a 0.31.0 desktop product with a 0.34.0 UI crate. A tag run also requires the tag to be exactly `v` followed by that version, so a mismatched tag fails before anything is packaged. A manual dispatch from a branch uses the version in the checkout.

The workflow runs the existing Windows CI gates before packaging: `capture-store`, `audio-input`, `desktop` and the `iced-app` check. It then builds the release `utterlane.exe`, the resident `utterlane-speech-worker.exe`, the pinned FFmpeg codec worker, the pinned CrispASR engine **once per CPU tier** with its speaker worker, and stages one complete engine under `crispasr/`, `crispasr/avx2/` and `crispasr/avx512/`. The per-tier compile switch stays asserted in the engine build step, and the packager still refuses three tiers that share one `ggml-cpu.dll`; executing the AVX-512 tier needs a host with AVX-512 and remains a manual hardware gate. The FFmpeg URL, byte size and four DLL hashes come from [`native/audio-codec/ffmpeg-windows-x64.toml`](../native/audio-codec/ffmpeg-windows-x64.toml). The CrispASR source and `ggml` revisions are the Desktop pins recorded in [`native/speaker-stream/README.md`](../native/speaker-stream/README.md); update the workflow, the README and this page together when the engine pin changes. The workflow downloads no model and refuses a manifest or ZIP entry ending in `.gguf`.

Packaging uses the same `scripts/package_windows.py` invocation documented above, then runs `--verify-only` twice: once on the assembled folder and once on the folder extracted from the ZIP. The workflow records the manifest entry count, package bytes, ZIP bytes and ZIP SHA-256 in the run summary and uploads the ZIP as a workflow artifact with 30-day retention. The Cargo cache contains only the registry download cache, never a shared `target/` directory.

The 0.31.0 ZIP had 29 entries in `manifest.json` and therefore 30 ZIP entries including `manifest.json` itself; the release note's "29 files" counts manifest entries. Use the manifest, not the prose count, when comparing a package. A model-less package is back near that entry count and weighs tens of megabytes: the 0.32.3 candidate is expected around the 0.31.0 figure rather than the 0.31.1-0.32.2 sizes, which included 781,354,528 bytes of weights.

Publication is a separate opt-in gate. The original Windows package job and its verification remain in place. The complete release-set job also requires the three [native Unix package jobs](release-packaging-unix.md) to pass. It runs only on a tag push and with the repository variable `UTTERLANE_DESKTOP_RELEASE` exactly `true`. It verifies version, source, size and digest for all staged assets before attaching any asset to the exact tag's existing draft, and refuses a staged `.gguf`. Previously attached bytes are reused only when the release reports the same size and digest. The job does not overwrite mismatched assets or publish the draft. Windows package signing and the ordinary app journey in a clean location remain manual gates; the operator must let the app download a model (or select a local one) and then check recognition and live speaker labels. The Windows build job continues to exercise the codec protocol and source manifest before packaging.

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

## Licensing and distribution boundary

`utterlane.exe` links `crates/platform-actions` and is distributed under GPL-3.0-only. `NOTICE` and `README.txt` name that obligation and point to the source tree and source archive for the exact commit. Original Utterlane source outside `crates/platform-actions` retains Apache-2.0. The CrispASR bundle is MIT.

No model is redistributed, so a package carries no model licence obligation. The models the catalog offers keep their own terms: Moondream Parakeet Ultra Q8_0 is CC-BY-4.0 and NVIDIA Nemotron-3-Diarization Q8_0 is OpenMDW-1.1. Keep [`native/models/licenses/`](../native/models/licenses) as the repository record of those licenses and model cards for the model a user downloads; it is not a package input. A downloaded model remains the user's copy under the upstream terms, and the application shows the licence before the download starts.

The maintainer approved shipping the pinned FFmpeg codec worker and its four shared libraries. A package carries the SDK's LGPL v3 text, FFmpeg's licensing explanation at the pinned revision, the captured build configuration, the third-party component notices, the source record and the source inventory. The source record names the exact SDK URL, byte size and SHA-256, the upstream revisions and the worker build recipe; it also records the packaged worker and DLL hashes. The script refuses a package when any licence, notice, source-record or inventory file is missing.

The [audio codec README](../native/audio-codec/README.md#distribution-boundary) and the pinned SDK file are authoritative for the approved build and its notices. Do not substitute DLLs from an unrelated FFmpeg installation.

This script packages a codec-bearing release; it is not a WAV-only mode. If a WAV-only package is intended, add an explicit mode that omits the worker and its libraries instead of deleting the completeness checks; the application must then present compressed imports and M4A export as unavailable.

The script does not sign binaries, build an installer, upload a release or qualify the codec, engine or model. Those remain separate release gates.
