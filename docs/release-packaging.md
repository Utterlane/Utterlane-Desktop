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
| `crispasr/msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`, `vcomp140.dll` | `--crispasr-dir` | The engine's MSVC and OpenMP runtime. Each tier directory carries its own copies because Windows resolves a DLL beside the executable that loads it, not beside the package root. |
| `crispasr/LICENSE.txt`, `crispasr/THIRD_PARTY_NOTICES.txt` | `--crispasr-dir` | CrispASR and bundled third-party notices. |
| `models/parakeet-ultra-q8_0.gguf` | `--speech-model` | Pinned Parakeet Ultra Q8_0 speech model. Select it in Settings; it is not loaded automatically. |
| `models/Nemotron-3-Diarization.q8_0.gguf` | `--speaker-model` | Pinned Nemotron-3-Diarization Q8_0 speaker model for optional speaker labels. |
| `licenses/CC-BY-4.0.txt`, `licenses/Parakeet-Ultra-model-card.md` | `native/models/licenses/` | Parakeet Ultra license and attribution. |
| `licenses/OpenMDW-1.1.txt`, `licenses/Nemotron-3-Diarization-model-card.md` | `native/models/licenses/` | Nemotron-3-Diarization license and attribution. |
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

The two model files, their URLs, revisions, byte sizes and SHA-256 values are pinned in [`native/models/windows-x64-release-models.toml`](../native/models/windows-x64-release-models.toml). The packager hashes each supplied model before writing anything and refuses a size or hash mismatch. Model terms are separate from the application license: Parakeet Ultra is CC-BY-4.0, Nemotron-3-Diarization is OpenMDW-1.1, and each package carries the matching license text and model card.

## Engine instruction-set tiers

ggml compiles for the machine that builds it: `GGML_NATIVE` defaults to `ON`, and with MSVC ggml runs `FindSIMD.cmake`, which compiles and runs small probes and then compiles `ggml-cpu` with `/arch:AVX2` or `/arch:AVX512`. A runner with AVX-512 therefore produced an engine that refused to start anywhere else. That was the 0.31.0-0.31.2 Windows regression: their `ggml-cpu.dll` required `AVX512F/AVX2/FMA/F16C/AVX`, and every other CPU failed CrispASR's own startup guard with an illegal-instruction warning.

The release builds the pinned source once per tier and ships a complete engine for each:

| Package directory | Tier file | Compiler switch | Runs on |
| --- | --- | --- | --- |
| `crispasr/` | `native/tiers/baseline.cmake` | default x64 (SSE2) | any x86-64 CPU |
| `crispasr/avx2/` | `native/tiers/avx2.cmake` | `/arch:AVX2` plus BMI2 | AVX2, FMA, F16C and BMI2 (Intel Haswell 2013+, AMD Excavator 2015+) |
| `crispasr/avx512/` | `native/tiers/avx512.cmake` | `/arch:AVX512` plus the AVX2 set | those features plus AVX512F (Skylake-X 2017+) |

The definitions live only in [`native/crispasr-windows-tier.cmake`](../native/crispasr-windows-tier.cmake); the per-tier files pre-load it through `cmake -C`. Do not pass the tier with `-D`: CMake processes `-C` scripts before `-D` entries, so `-DUTTERLANE_CPU_TIER=baseline` alongside `-C native/tiers/avx2.cmake` would leave AVX2 switches in place under a `baseline` cache entry.

At runtime `crates/local-asr/src/cpu.rs` detects the host instruction sets and launches the most capable installed tier, falling back to `crispasr/` itself. The choice is derived from the application's own directory, so the CLI, the resident speech worker and the speaker worker all use the same engine. `utterlane-desktop engine` prints the choice and the detected sets, which is the quickest way to diagnose a CPU report.

Each tier is a complete copy because the executables import `ggml-cpu.dll` by name and Windows resolves that name beside the executable that loads it, not beside the package root. That is why every tier directory also carries the MSVC and OpenMP runtime. The packager refuses a package whose three `ggml-cpu.dll` files are not three distinct builds, so a staging loop cannot quietly ship the AVX-512 engine in all three directories.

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

Repeat with `native/tiers/baseline.cmake` / `-DUTTERLANE_CPU_TIER=baseline` for the folder root and `native/tiers/avx512.cmake` / `-DUTTERLANE_CPU_TIER=avx512` for the third tier. Copy the five CrispASR runtime files (`crispasr.exe`, `crispasr.dll`, `ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll`) of each tier from `<build>/bin/Release` into its directory, then add the four runtime DLLs, the resident speech worker and that tier's speaker worker beside them, as the workflow's staging step does.

Download the two model files from the revision-pinned URLs in `native/models/windows-x64-release-models.toml` and verify their complete byte sizes and SHA-256 values before packaging. The packager rechecks them, but the operator should not rely on a same-named file from an unrelated download.

Do not use a codec worker copied from an ad hoc test staging directory. Rebuild and install the worker for the release from the pinned SDK, and record the source commit used for the binaries. Two local builds can share a filename but differ in bytes; `manifest.json` records what was shipped, but it cannot prove that the worker was qualified.

## Assemble

From the repository root:

```text
python scripts/package_windows.py `
  --exe <release>/utterlane.exe `
  --codec <codec-staging>/bin/utterlane-audio-codec.exe `
  --crispasr-dir <crispasr-bundle> `
  --speech-model <models>/parakeet-ultra-q8_0.gguf `
  --speaker-model <models>/Nemotron-3-Diarization.q8_0.gguf `
  --version 0.31.1 `
  --out <release-output> `
  --zip
```

Omit `--speech-model` and `--speaker-model` only for a package that intentionally carries no models; the generated `NOTICE` and `README.txt` then say that no model is included. The release workflow always supplies both and fails if the manifest lacks either `models/` entry.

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

The workflow runs the existing Windows CI gates before packaging: `capture-store`, `audio-input`, `desktop` and the `iced-app` check. It then builds the release `utterlane.exe`, the resident `utterlane-speech-worker.exe`, the pinned FFmpeg codec worker, the pinned CrispASR engine **once per CPU tier** with its speaker worker, and stages one complete engine under `crispasr/`, `crispasr/avx2/` and `crispasr/avx512/`. Before packaging it runs each staged engine's `--dry-run-resolve` against the pinned speech model, which reaches CrispASR's instruction-set guard; a tier the runner cannot execute is reported, and only the AVX-512 tier may be skipped that way. It downloads and verifies the two pinned model GGUFs from `native/models/windows-x64-release-models.toml`, then packages them under `models/` with their license texts and model cards. The FFmpeg URL, byte size and four DLL hashes come from [`native/audio-codec/ffmpeg-windows-x64.toml`](../native/audio-codec/ffmpeg-windows-x64.toml). The CrispASR source and `ggml` revisions are the Desktop pins recorded in [`native/speaker-stream/README.md`](../native/speaker-stream/README.md); update the workflow, the README and this page together when the engine pin changes.

Packaging uses the same `scripts/package_windows.py` invocation documented above, then runs `--verify-only` twice: once on the assembled folder and once on the folder extracted from the ZIP. The workflow records the manifest entry count, package bytes, ZIP bytes and ZIP SHA-256 in the run summary and uploads the ZIP as a workflow artifact with 30-day retention. The Cargo cache contains only the registry download cache, never a shared `target/` directory.

The 0.31.0 ZIP had 29 entries in `manifest.json` and therefore 30 ZIP entries including `manifest.json` itself; the release note's "29 files" counts manifest entries. Use the manifest, not the prose count, when comparing a package. The engine-bundled 0.31.1 package adds the two `models/` GGUFs and four model license/model-card files, so its manifest entry count is higher; the model files dominate the package size and are largely incompressible.

Publication is a separate opt-in gate. Create the release for the tag yourself (a draft release is valid), then set the repository variable `UTTERLANE_DESKTOP_RELEASE` to exactly `true` and run the workflow for that tag. The publish job confirms that the release exists, uploads the ZIP with `gh release upload --clobber`, and checks the asset size and API-reported SHA-256 digest. A rerun replaces the same-named asset on that release. It does not create or move tags, create a release, or change a draft or prerelease to published. It also does not sign binaries, qualify model-dependent recognition, run the speaker worker's model-dependent protocol test, or launch the package from a clean directory; those remain the manual release gates described above and in the handoff record. The codec worker's checked-in protocol and source-manifest tests do run in the build job before the worker enters the package.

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

The bundled models retain their own terms and are not relicensed by Utterlane. Moondream Parakeet Ultra Q8_0 is CC-BY-4.0; NVIDIA Nemotron-3-Diarization Q8_0 is OpenMDW-1.1. `NOTICE` records each model's source URL, revision, byte size and SHA-256, and the package carries the complete license text and model card for each. The OpenMDW-1.1 terms require retaining the agreement and the notices of origin when the model is distributed.

The maintainer approved shipping the pinned FFmpeg codec worker and its four shared libraries. A package carries the SDK's LGPL v3 text, FFmpeg's licensing explanation at the pinned revision, the captured build configuration, the third-party component notices, the source record and the source inventory. The source record names the exact SDK URL, byte size and SHA-256, the upstream revisions and the worker build recipe; it also records the packaged worker and DLL hashes. The script refuses a package when any licence, notice, source-record or inventory file is missing.

The [audio codec README](../native/audio-codec/README.md#distribution-boundary) and the pinned SDK file are authoritative for the approved build and its notices. Do not substitute DLLs from an unrelated FFmpeg installation.

This script packages a codec-bearing release; it is not a WAV-only mode. If a WAV-only package is intended, add an explicit mode that omits the worker and its libraries instead of deleting the completeness checks; the application must then present compressed imports and M4A export as unavailable.

The script does not sign binaries, build an installer, upload a release or qualify the codec, engine or model. Those remain separate release gates.
