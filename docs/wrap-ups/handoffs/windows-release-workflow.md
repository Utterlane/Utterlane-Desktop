# Handoff: Windows release workflow

## Verdict

Implemented on `ci/windows-release-workflow`, created from `origin/main` at `eb7dbbf`. The workflow and its documentation start at commit `86f8fb2`, with follow-ups for portable Cargo cache paths (`004a9dc`), checkout normalization (`a80a1b7`) and the Cargo target location (`b652d96`); this handoff adds the evidence record. The change adds `.github/workflows/desktop-release.yml` and documents it in `docs/release-packaging.md`; no product code changes. The workflow cannot execute on GitHub until the branch is pushed and a tag or manual dispatch selects it.

## What it does

The workflow runs on a `v*` tag push and on `workflow_dispatch`. It derives the product version from `crates/desktop/Cargo.toml`, requires a tag run to match that version exactly, runs the existing Windows CI gates, builds the release application and the three native helpers, builds the pinned FFmpeg codec worker and the pinned CrispASR engine, packages with `scripts/package_windows.py`, verifies the assembled folder and the extracted ZIP, records the ZIP SHA-256, and uploads the ZIP as a workflow artifact.

Publication is a separate opt-in gate. The `publish` job runs only when the ref is a tag and the repository variable `UTTERLANE_DESKTOP_RELEASE` is exactly `true`. It attaches the ZIP to an existing GitHub release with `gh release upload --clobber`; it does not create or move tags, create a release, or change a draft or prerelease to published. The default, when the variable is unset or any other value, is to build and upload the artifact without publishing.

| Event | Ref | Build and artifact | Publish |
| --- | --- | --- | --- |
| `v*` tag push | Tag | Yes | Only when the variable is exactly `true` |
| Manual dispatch | Tag | Yes | Only when the variable is exactly `true` |
| Manual dispatch | Branch | Yes | Never |

## Evidence

| ID / scope | Start to action | Expected | Observed | Status |
| --- | --- | --- | --- | --- |
| W1 YAML | Parse `.github/workflows/desktop-release.yml` with PyYAML 6.0.3 | Valid mapping, both triggers, two jobs | Parsed; `push.tags` is `v*`; `workflow_dispatch` present; `build` and `publish` present | pass |
| W2 shell syntax | Parse all workflow `run` blocks | No shell syntax errors | 19 PowerShell blocks: 0 parser errors; 5 Bash blocks: 0 `bash -n` errors | pass |
| W3 action pins | Inspect every `uses:` | Full 40-hex SHA, no floating tag | `actions/checkout@d23441a...`, `actions/cache@caa2961...`, `actions/upload-artifact@cf430e0...`, `actions/download-artifact@9000827...` | pass |
| W4 version derivation | Run the exact version step for three cases | Tag match succeeds; mismatch fails; branch uses Cargo version | `v0.31.0` gives 0.31.0; `v0.30.0` fails against 0.31.0; branch gives 0.31.0 | pass |
| W5 publish matrix | Evaluate the parsed publish condition | Publish only for tag plus exactly `true` | tag/false, tag/unset, branch/true and branch/unset are false; tag/true is true | pass |
| W6 packaging suite | `python -m pytest -q tests/test_package_windows.py` | Existing packager tests pass | 32 passed in 8.71 s | pass |
| W7 accepted package | `package_windows.py --verify-only` on the published 0.31.0 folder | All 29 manifest entries verify | Verified 29 files (176.7 MiB), version 0.31.0, source a5ef0af | pass |
| W8 package reproduction | Repackage the accepted 0.31.0 inputs with the documented command from a clean checkout | Same manifest except `built_utc`, and the same file set and content hashes as the 0.31.0 package | 29/29 entries, 0 size or SHA-256 mismatches; manifest identical except `built_utc`; NOTICE, README.txt and licenses/FFmpeg-SOURCE.txt byte-identical; 30 ZIP entries with identical names; ZIP 77,046,261 bytes; SHA-256 `0f0d68c636ec7c6b431f2376f8043d143a927cc0c3df86052251fd6d017037f0` | pass |
| W9 ZIP round trip | Extract the reproduced ZIP and run `--verify-only` | Extracted folder verifies and has the same 30 files | Verified 29 manifest entries; 30 folder files and 30 ZIP files, identical lists | pass |
| W10 codec build | Download the pinned SDK, verify size/hashes, configure/build with CMake and run `ctest` | SDK pin and four DLL hashes match; worker tests pass | SDK 81,587,771 bytes, SHA-256 `f20d2147...`; four DLL hashes match; 2/2 tests passed; installed worker 62,464 bytes | pass (local VS 2026; CI uses VS 2022) |
| W11 speech worker | Build with the build-scratch wrapper and Cargo 1.100.1 | `--locked --offline --release --bin utterlane-speech-worker` succeeds | 20.00 s; 322,560-byte `utterlane-speech-worker.exe`; observed peak 606,212,096 bytes; batch receipt in the build-scratch store | pass |
| W12 app release build | `cargo build --release --locked --manifest-path crates/iced-app/Cargo.toml --bin utterlane` | Release binary produced | Not built locally; the accepted 0.31.0 `utterlane.exe` (27,753,472 bytes, SHA-256 `45d9e200155522bdab81ca2031e44ed3641f77849476e544b37b6f2099103091`) was used for packaging verification; `cargo metadata` confirms the `utterlane` bin target | not run |
| W13 CrispASR engine build | Build the pinned fork and `ggml` submodule | `crispasr.exe`, `crispasr.dll`, `ggml*.dll`, runtime DLLs and notices staged | Not built locally; the workflow mirrors the pinned CrispASR Windows CI recipe and verifies both revisions before building | not run |
| W14 GitHub run | Push and run the workflow | Build, package and gate behave on a runner | Not run; the workflow cannot execute until pushed | not run |

The accepted 0.31.0 ZIP is 77,046,261 bytes with SHA-256 `2ab0472b985bde2dd9beec371f4a4a833bda1b25c0c2e2b0440e563d803db589`. The clean reproduction has the same 30 entries, the same 77,046,261 bytes, and a manifest identical to the published one except `built_utc`; its ZIP SHA-256 is `0f0d68c636ec7c6b431f2376f8043d143a927cc0c3df86052251fd6d017037f0`. The package's `manifest.json` is excluded from its own `files` list, which is why the published ZIP has 30 entries while the release note says 29 files.

## What remains manual

- Bump `crates/desktop/Cargo.toml` (and the other affected packages) before tagging; create and push the `v<version>` tag. The workflow does not create or move tags.
- Create the GitHub release for that tag, draft or published, before enabling publication. The workflow fails the publish job if the release is missing.
- Set `UTTERLANE_DESKTOP_RELEASE` to exactly `true` only for the intended run; leave it unset or `false` otherwise.
- Sign the binaries if a signed release is intended. The workflow does not sign.
- Qualify the exact package with real speech, live speaker labels, one compressed import and one M4A export, and launch it from a clean directory. The workflow runs the gated tests, the codec protocol tests and a CrispASR `--list-backends` smoke test, but it does not exercise a speech model or the speaker model.
- Run the speaker worker's model-dependent protocol test separately; the workflow builds the worker but has no model or fixture for that test.

## Known limits and risks

- The CrispASR source build is the longest and most fragile step. It depends on the fork revision, the `ggml` submodule revision and a source build that can take a substantial part of the 90-minute budget. The workflow checks both revisions before building.
- The FFmpeg SDK is a dated upstream asset. If it disappears, the workflow fails closed; qualify a replacement and update `native/audio-codec/ffmpeg-windows-x64.toml` rather than substituting DLLs.
- MSVC redistributable discovery depends on the runner image. The workflow searches the latest numeric redist directory and requires `Microsoft.VC*.CRT`; the Windows engine tier file disables OpenMP, so the workflow no longer discovers or stages the OpenMP runtime. A future image layout change must be reviewed.
- The build is not bit-for-bit reproducible. Compiler version, build paths, timestamps and the manifest's `built_utc` change the hashes; the workflow records the exact hashes in the artifact but does not reproduce the 0.31.0 ZIP hash.
- `gh release upload --clobber` replaces the same-named asset on a rerun. This is intentional under the opt-in gate, but the operator should know that a rerun can replace a previously attached package.
- The workflow uses `actions/upload-artifact@v7.0.2` and `actions/download-artifact@v8.0.2` by full SHA. If GitHub retires those action majors, update the pins and re-verify the artifact round trip.

## Local verification artifacts

The speech-worker build batch is `7e1d1b67c29b465591bb28eb91d3f133`; its receipt is `%LOCALAPPDATA%\UtterlaneDesktop\build-scratch\lanes\5e03e10b8cdc9ed48362935d8e516c5e3dde35fee19c588aaf2dcca22484e8c4\7e1d1b67c29b465591bb28eb91d3f133.json`. It is retained intentionally (owner: maintainer; review 2026-12-15) and was not deleted. The packaging and codec verification roots remain under `%TEMP%` (`utterlane-release-0.31.0.zip`, `utterlane-release-0.31.0-extract`, `utterlane-repro-0.31.0`, `utterlane-repro-clean-0.31.0`, `utterlane-repro-clean-0.31.0-extract`, `utterlane-codec-verify`) for manual cleanup; the committed workflow does not depend on them, and the durable hashes are recorded above.

## Next observation

Push the branch, open the workflow in Actions, and run it by manual dispatch from `main` first. Confirm the artifact is produced with the expected 29 manifest entries and 30 ZIP entries, and that the publish job is skipped with the repository variable unset. Then run a tag build with the variable still unset; confirm the artifact and the skipped publish job. Only after those two runs should the maintainer create the release and set the variable to `true` for the real publication.
