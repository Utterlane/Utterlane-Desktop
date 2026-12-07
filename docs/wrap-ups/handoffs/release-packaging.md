# Handoff: Windows release packaging gate

## Verdict

Implemented on `feat/ffmpeg-lgpl-release`, created from Desktop `main` at `dec330c`. Do not merge as part of this assignment. Verified code candidate: `4635ac1` (codec, notice set, packager, tests); `070a649` records the approved policy. Later handoff commits do not change production code.

`scripts/package_windows.py` now packages a codec-bearing Windows release: the accepted application, the built worker, the four pinned FFmpeg DLLs, the witness CrispASR bundle, the GPL licence, the complete FFmpeg licence/notice/source set, a manifest and an optional ZIP. It refuses before writing anything when any runtime, licence, notice, source-record or inventory file is missing, and `--verify-only` checks every packaged byte.

## Evidence

| ID / scope | Start to action | Expected | Observed | Status |
| --- | --- | --- | --- | --- |
| P1 packaging suite | Synthetic complete tree; remove each input; verify tampering | Complete package and exact refusal per missing file | 32 passed | pass |
| P2 source-manifest suite | Updated pin | Existing manifest tests still pass | 8 passed | pass |
| P3 SDK receipt | Download pinned ZIP | Exact size and SHA-256 | 81,587,771 bytes; `f20d214787c8032f8f5427e88363e4dec0eb9d41307f34c016a1c76ac466a8fe` | pass |
| P4 worker build | CMake 4.4.3, MSVC 19.51.36248.0, SDK | Worker and matching DLLs | `utterlane-audio-codec.exe` 62,464 bytes; `5566013267d517837efbd6d438f472c3b4c44ca1a032f4b6f71b4a81079400e4` | pass |
| P5 packaged worker | Native protocol suite against the packaged worker | Real decode/encode and 3GP/AMR paths | 13 tests passed in 7.16 s | pass |
| P6 real package | Accepted 0.30.0 exe, worker, DLLs, witness CrispASR | Manifest, ZIP and verify-only | 29 files, 176.8 MiB; ZIP 77,067,143 bytes; SHA-256 `bc1f792d49fc42425da179c7c490af45e6ac09d088e7b2774db00f98a1e6a256`; verify-only passed | pass |
| P7 GUI release | Launch, sign, install, upload | Signed release | Not run; separate release gates | not run |

Package: `C:\Users\33632\AppData\Local\Temp\opencode\utterlane-release-0.30.0-lgpl-20261207\Utterlane-Desktop-0.30.0-windows-x64` (volatile temp; move to an authorized release store before cleanup).

The packaged application hash matches the accepted receipt: 27,802,624 bytes, SHA-256 `aecd007be46962ce56bd905123e373e06e29610eba8c92bcd508661c70c1b606`. The manifest records `source_commit 53a8710`, `version 0.30.0` and `source_dirty false`.

Notice set in the package: `licenses/FFmpeg-LGPL-3.0.txt`, `licenses/FFmpeg-LICENSE.md`, `licenses/FFmpeg-build.txt`, `licenses/FFmpeg-THIRD-PARTY-NOTICES.txt`, `licenses/FFmpeg-Builds-MIT.txt`, `licenses/FFmpeg-SOURCE.txt` and `licenses/FFmpeg-SOURCE-INVENTORY.json`, plus the package-level GPL `LICENSE` and `NOTICE`.

## Known limits

- The pinned SDK archive ships only the LGPL v3 text; it has no separate third-party notice file. The package's third-party notice is generated from the maintained source inventory and names every upstream project/revision; full third-party licence texts remain at those upstream revisions. This is stated in the notice itself.
- The package has not been launched from a clean directory, signed, installed or uploaded.
- The package is under `%TEMP%`; it is test evidence, not a durable release store.

## Next observation

Move the verified package to the authorized release store, launch it from a clean directory, and exercise transcription, live speaker labels, one compressed import and one M4A export. Signing, installer and publication remain separate gates.
