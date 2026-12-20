# Local end-to-end release build

`scripts/build_release.py` is the local release entry point for the current host. It builds, stages, packages and verifies a complete release from a clean checkout without GitHub Actions, manual repacking, publishing, tagging, signing or version bumping. It reuses the existing pinned recipes and packagers; it does not replace their licensing, digest or layout rules.

## Requirements and pinned inputs

Run from a clean checkout with Python 3.11 or later and the repository's existing pinned Rust toolchain `1.100.1`, Git and CMake. Windows x64 additionally needs Visual Studio C++ x64 build tools and their matching MSVC CRT redistributable DLLs; Linux and macOS need the native tools already required by `scripts/build_unix_release.py`. The script never installs tools. The Windows x64 path uses only existing pinned local inputs and never downloads anything; Unix host dispatch preserves the existing approved Unix recipe, including its own acquisition behavior, and is not an offline mode.

Windows x64 uses the already approved pinned inputs: the CrispASR checkout at revision `c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9` with its initialized `ggml` (`b2c04a757044b418009c9ec7b36485429f0b714e`) and `third_party/c2pa-audio` submodules, the pinned Windows codec runtime ZIP and its corresponding-source bundle. No model weights are inputs or outputs.

Resolution is offline and read-only. `--crispasr-source` selects the pinned CrispASR checkout; otherwise every `crispasr-*` directory under `--inputs-root` (default `<store parent>/build-inputs`) is checked. `--codec-runtime-zip` and `--codec-source-bundle` select archives explicitly; otherwise the script searches the established release store (`--store`) for the exact pinned filenames and verifies each candidate against its pinned byte count and SHA-256. A missing or changed input stops preflight with the expected name, size, digest and searched location; pass the explicit path to reuse a verified local copy from another location. Pins are never weakened or silently downloaded.

## Engine pin gate

The local build entry point carries the engine-pin gate: `python -B scripts/build_release.py plan` must preflight the exact current CrispASR/ggml pins and the engine build steps, and `build` must compile, bundle and verify the engine from those exact pinned revisions. A change to a bundled engine pin requires a built new-pin engine from those exact revisions on the primary native host lane (Windows x64: all three packaged CPU tiers and the speaker worker), with verified binaries, license notices and pin identity, before merge or release; a source-only or fixture-only pin bump is never ready. The release output and receipt must show that the bundled tiers came from those pins, and the release build must compile, bundle and verify the same pins for every published target before publication. Model-dependent recognition and live speaker label qualification after a model is selected or downloaded remains a separate manual gate.

## Use

Create a fresh output directory path outside the checkout, scratch and release store:

```powershell
python -B scripts/build_release.py plan --scratch C:\lr-release --output C:\release-runs\0.46.4-windows-x64
python -B scripts/build_release.py build --scratch C:\lr-release --output C:\release-runs\0.46.4-windows-x64
```

On Linux or macOS use `python3` and pass an output path on the same native host. On Windows use a short local `--scratch` root such as `C:\lr-release`: the default `%LOCALAPPDATA%` scratch root combined with the registered 64+32-character lane names can push MSVC intermediate link paths beyond the 260-character limit (`LNK1104`, recorded in `COMMON_PITFALLS.md`). `plan` is read-only: it checks the host, clean checkout, toolchain, pinned inputs, scratch admission and output paths, then prints the ordered-command plan as JSON (including a warning when the Windows scratch path is long). `build` runs the same preflight and then builds, packages and verifies. Useful options are `--scratch`, `--store`, `--inputs-root`, `--crispasr-source`, `--codec-runtime-zip`, `--codec-source-bundle`, `--source-url`, `--peak-bytes`, `--reserve-bytes`, `--jobs` and `--platform` (defaults to the detected host; a different platform is refused rather than cross-compiled).

## Build and scratch isolation

Every Windows x64 run stages the pinned codec with `scripts/windows_codec_release.py`, builds `utterlane.exe` and `utterlane-speech-worker.exe` through `scripts/build_scratch.py` lanes (which enforce `--locked --offline`, per-lane targets outside the checkout and the disk reserve), then builds all three CrispASR engine tiers and matching speaker workers with `-C native/tiers/<tier>.cmake` and the shared CPU-only options. After configure it asserts the pinned CMake cache values and the actual `ggml-cpu.vcxproj` compiler switch for every tier before building. Native builds and staging run inside a new isolated lane target under the scratch root with logs, admission, an admission peak file and a registered receipt compatible with `scripts/build_scratch.py close`; subprocess `TMP`/`TEMP` point inside that target. Packaging stays outside the checkout, and all compile logs, captured command results and receipts remain in the scratch lane for inspection. The receipt's overall exit code stays unset until the run finishes, so an interrupted or failed run cannot be closed as if it succeeded. The script does not delete or clean existing targets.

Scratch admission uses the existing 5 GiB default reserve and a conservative 12 GiB initial peak seed unless `--peak-bytes` supplies a measured or tighter budget. The measured free-space draw and any higher historical lane peak are preserved in the lane's `peak.json` for future admissions. A low-disk host is refused before any build starts, with the required bytes and shortfall reported; a Cargo-lane refusal after preflight reports its admission JSON instead of an empty log.

## Windows x64 outputs and verification

Outputs are created in the fresh `--output` directory:

- `Utterlane-Desktop-<version>-windows-x64/` contains `utterlane.exe`, the pinned FFmpeg codec worker and four DLLs, `crispasr/` plus `crispasr/avx2/` and `crispasr/avx512/` complete engine tiers with speech and speaker workers and MSVC runtime DLLs, the FFmpeg licence/notice/source record set, `LICENSE`, `NOTICE`, `README.txt` and `manifest.json`.
- `Utterlane-Desktop-<version>-windows-x64.zip` is the archive with that single top-level folder.
- `Utterlane-Desktop-<version>-windows-x64-release-receipt.json` records the exact outputs, SHA-256, manifest count, tier `ggml-cpu.dll` hashes, codec pin payload digests, verification results, toolchain and scratch receipt/log paths.

After packaging the script verifies the folder manifest byte-for-byte and its exact destination set, checks the packaged codec against `native/audio-codec/windows-release-codec.json`, extracts the ZIP and repeats folder and codec verification, runs the existing FFmpeg codec protocol suite from the extracted package (`native/audio-codec/tests/protocol.py`, including the real 3GP/AMR fixture and M4A/AAC round trip), refuses any `.gguf` in the folder, manifest or ZIP, and records the final ZIP SHA-256. The source commit and repository URL are embedded by the existing packager in `NOTICE`, `README.txt` and `manifest.json`; codec corresponding-source records and notices are carried inside the package.

## Unix host dispatch

On a matching Linux x64, macOS arm64 or macOS x64 host the same entry point dispatches to the existing `scripts/build_unix_release.py build` recipe and `scripts/verify_unix_runtime.py` inside the same registered scratch lane/admission/evidence model, preserving their approved codec admission, package layout, corresponding-source archive and runtime verification semantics. It reports the runtime archive, source archive, release manifest, lane receipt and logs. Those native Unix paths are dispatched, not reimplemented, and are not exercised by Windows-host tests. The existing Unix recipe may acquire its approved inputs on its native host; the Windows x64 path is the offline local path.

## Limits

The script does not create or move tags, publish or upload assets, sign binaries, build an installer, or qualify model-dependent recognition and live speaker labels. Those remain separate release gates, including the manual clean-location Windows journey after the user selects or downloads a model. The Windows local path acquires no network inputs; Unix dispatch retains the existing recipe's approved acquisition behavior.
