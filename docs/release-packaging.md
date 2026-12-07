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

## Prerequisites

Build the release executable first, for example with the repository's build-scratch workflow. Build and install the codec worker with a separately obtained, pinned FFmpeg SDK:

```text
cmake -S native/audio-codec -B <build> -DFFMPEG_ROOT=<extracted-sdk> -DBUILD_TESTING=OFF
cmake --build <build> --config Release
cmake --install <build> --config Release --prefix <codec-staging>
```

`cmake --install` stages `utterlane-audio-codec.exe` and its four matching DLLs in `<codec-staging>/bin/`. Pass that worker as `--codec`; the script finds the DLLs beside it. The repository does not fetch FFmpeg, and the packaging script does not either.

Use the CrispASR bundle that was actually exercised with the release executable. Do not assemble a folder from files chosen by name alone.

Do not use a codec worker copied from an ad hoc test staging directory. Rebuild and install the worker for the release from the pinned SDK, and record the source commit used for the binaries. Two local builds can share a filename but differ in bytes; `manifest.json` records what was shipped, but it cannot prove that the worker was qualified.

## Assemble

From the repository root:

```text
python scripts/package_windows.py `
  --exe <release>/utterlane.exe `
  --codec <codec-staging>/bin/utterlane-audio-codec.exe `
  --crispasr-dir <crispasr-bundle> `
  --version 0.30.0 `
  --out <release-output> `
  --zip
```

The script prints the package path, file count, total bytes and the ZIP SHA-256 when `--zip` is used. It records the source commit from Git `HEAD`; pass `--source-commit` when packaging binaries built from a different commit. It derives the repository URL from `origin`; pass `--source-url` when the checkout has no remote.

The script writes into a temporary sibling directory and renames it into place only after every file and `manifest.json` are complete. A preflight failure therefore leaves no partial package, and an existing package or archive is never overwritten.

## Verify an assembled folder

```text
python scripts/package_windows.py --verify-only <release-output>/Utterlane-Desktop-0.30.0-windows-x64
```

Verification checks every manifest entry for presence, byte size and SHA-256, and rejects files that are not listed in the manifest. It does not modify the folder. A release is not qualified merely because assembly succeeded: run this check on the exact folder or extracted ZIP that will be published.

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

The maintainer approved shipping the pinned FFmpeg codec worker and its four shared libraries. A package carries the SDK's LGPL v3 text, FFmpeg's licensing explanation at the pinned revision, the captured build configuration, the third-party component notices, the source record and the source inventory. The source record names the exact SDK URL, byte size and SHA-256, the upstream revisions and the worker build recipe; it also records the packaged worker and DLL hashes. The script refuses a package when any licence, notice, source-record or inventory file is missing.

The [audio codec README](../native/audio-codec/README.md#distribution-boundary) and the pinned SDK file are authoritative for the approved build and its notices. Do not substitute DLLs from an unrelated FFmpeg installation.

This script packages a codec-bearing release; it is not a WAV-only mode. If a WAV-only package is intended, add an explicit mode that omits the worker and its libraries instead of deleting the completeness checks; the application must then present compressed imports and M4A export as unavailable.

The script does not sign binaries, build an installer, upload a release or qualify the codec, engine or model. Those remain separate release gates.
