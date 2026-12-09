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
| `crispasr/crispasr.dll` | `--crispasr-dir` | The resident speech engine resolves this DLL beside the engine executable. |
| `crispasr/crispasr.exe` | `--crispasr-dir` | The bundled engine entry point. |
| `crispasr/utterlane-speech-worker.exe` | `--crispasr-dir` | The resident speech worker resolved by `crates/local-asr/src/resident.rs`. |
| `crispasr/utterlane-speaker-stream.exe` | `--crispasr-dir` | The live speaker-label worker launched by `crates/local-asr/src/speaker_stream.rs`. |
| `crispasr/ggml.dll`, `ggml-base.dll`, `ggml-cpu.dll` | `--crispasr-dir` | CrispASR's inference runtime. |
| `crispasr/msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`, `vcomp140.dll` | `--crispasr-dir` | The engine's MSVC and OpenMP runtime. |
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

## Prerequisites

Build the release executable first, for example with the repository's build-scratch workflow. Build and install the codec worker with a separately obtained, pinned FFmpeg SDK:

```text
cmake -S native/audio-codec -B <build> -DFFMPEG_ROOT=<extracted-sdk> -DBUILD_TESTING=OFF
cmake --build <build> --config Release
cmake --install <build> --config Release --prefix <codec-staging>
```

`cmake --install` stages `utterlane-audio-codec.exe` and its four matching DLLs in `<codec-staging>/bin/`. Pass that worker as `--codec`; the script finds the DLLs beside it. The repository does not fetch FFmpeg, and the packaging script does not either.

Use the CrispASR bundle that was actually exercised with the release executable. Do not assemble a folder from files chosen by name alone.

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

The workflow runs the existing Windows CI gates before packaging: `capture-store`, `audio-input`, `desktop` and the `iced-app` check. It then builds the release `utterlane.exe`, the resident `utterlane-speech-worker.exe`, the pinned FFmpeg codec worker, the pinned CrispASR engine and the incremental speaker worker. It downloads and verifies the two pinned model GGUFs from `native/models/windows-x64-release-models.toml`, then packages them under `models/` with their license texts and model cards. The FFmpeg URL, byte size and four DLL hashes come from [`native/audio-codec/ffmpeg-windows-x64.toml`](../native/audio-codec/ffmpeg-windows-x64.toml). The CrispASR source and `ggml` revisions are the Desktop pins recorded in [`native/speaker-stream/README.md`](../native/speaker-stream/README.md); update the workflow, the README and this page together when the engine pin changes.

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
