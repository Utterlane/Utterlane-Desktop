# Handoff: Windows release packaging gate

## Verdict

Implemented on `feat/windows-release-packaging`, created from Desktop `main` at `927540d`. Do not merge as part of this assignment. Verified code candidate: `a39a6ea` (script and tests); `96182ba` adds documentation only.

`scripts/package_windows.py` now preflights every file the application resolves by exact name, refuses without writing a package when one is absent, assembles in a temporary sibling and publishes by rename, records byte sizes and SHA-256 in `manifest.json`, hashes the optional ZIP, and verifies an assembled folder byte for byte. The four pinned FFmpeg DLLs are required beside the codec worker because the shared worker cannot start without them.

## Evidence

| ID / scope | Start to action | Expected | Observed | Status |
| --- | --- | --- | --- | --- |
| P1 complete fixture | Synthetic exe, codec, DLLs, 13 CrispASR files, GPL text to `--zip` | Folder, manifest, ZIP and matching hash | 25 pytest cases passed; complete tree, manifest, ZIP hash and verify-only all passed | pass |
| P2 one missing artifact | Remove each of the 19 input files, run | Refusal naming the exact relative path, no output directory | Every parametrized case returned 1, named the file and left no output | pass |
| P3 integrity checks | Tamper one packaged file; truncate another; add an unlisted file | Verify-only fails with the path and reason | Hash, size and unexpected-file cases all failed as specified | pass |
| P4 real preflight | Accepted 0.30.0 exe plus witness CrispASR, no codec | Refusal listing every absent runtime file, no output | Exit 1; listed `utterlane-audio-codec.exe` and the four FFmpeg DLLs; output path absent | pass |
| P5 codec offline build | Build from `native/audio-codec` without a download | Qualified worker and libraries | Blocked: the pinned SDK is absent; the only local ZIP is a different build | blocked |
| P6 full real package | Package, zip and launch with real artifacts | Complete hashed folder and working app | Not run: no qualified codec worker | not run |

Commands: `python -m pytest -q tests/test_package_windows.py` (25 passed, 9.79 s after the final code change); real preflight from the worktree with the accepted executable, witness `crispasr` directory and a missing codec path.

## Known limits and open decisions

- No qualified codec build is available. The pinned Windows FFmpeg ZIP (`n8.1.3-1004-g8524289d26`, 81,587,771 bytes, SHA-256 `f20d214787c8032f8f5427e88363e4dec0eb9d41307f34c016a1c76ac466a8fe`) is absent. A local `ffmpeg-n8.1-lgpl-shared-808532082.zip` is a different build and must not be used without updating and qualifying the pin.
- Three old `utterlane-audio-codec.exe` files exist under `C:\Users\33632\AppData\Local\Temp\opencode` (`import-resume-a41690de`, `phase1-native`, `phase1-e157d28-native`). They are test-stage builds from an older `resume-file-recognition` worktree, not release candidates, and the local-staging pitfall forbids copying them into a release.
- The script requires the four FFmpeg DLLs, which conflicts with the pin comment and the README statement that releases do not redistribute FFmpeg libraries. A maintainer decision is required: approve a codec-bearing package with the matching LGPL notices, or add an explicit WAV-only packaging mode that omits the worker and its libraries.
- The package has not been launched, extracted on a clean host, signed or installed. Those remain separate release gates.

## Next observation

Obtain and verify the pinned FFmpeg SDK, build and install the codec worker from the release source, then package the accepted executable and witness CrispASR bundle with `--zip`. Verify the extracted folder and launch it from a clean directory, exercising transcription, live speaker labels and one compressed import before calling the artifact a release.
