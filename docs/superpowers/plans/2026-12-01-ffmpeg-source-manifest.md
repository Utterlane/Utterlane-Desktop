# FFmpeg Source Manifest Implementation Plan

> **For agentic workers:** Use `executing-plans` to implement and verify the steps below.

**Goal:** Generate a compact, version-pinned source manifest for the four FFmpeg DLLs previously distributed with Utterlane.

**Architecture:** Keep upstream provenance in a versioned inventory beside the SDK pin. A Python script checks the inputs and emits a portable document; the optional codec build calls that same script.

**Tech stack:** Python 3.11+ standard library and CMake 3.18+.

**Spec:** [FFmpeg source manifest design](../specs/2026-12-01-ffmpeg-source-manifest-design.md)

## Generator and build entry point

- [x] Establish red tests for the shipped DLL file names and SHA-256 checks, deterministic generation, and rejection of an ambiguous DLL in a Windows ZIP. Use synthetic byte fixtures to corrupt the DLL without touching a real build.
- [x] Add `native/audio-codec/source_manifest.py` and `ffmpeg-windows-x64-sources.json`. Match the inventory to the SDK revisions and display snapshot checksums, upstream coordinates, and unresolved sources honestly. Accept `--dll-dir` or `--windows-zip` and an `--output` path.
- [x] Add `STAGE_FFMPEG_SOURCE_MANIFEST` to `native/audio-codec/CMakeLists.txt`. When enabled, verify DLLs and generate `FFmpeg-SOURCE.md` as a build output and install it beside the worker. Verify with the known Windows SDK and existing native protocol suite.
- [x] Re-run the generator against the unchanged 0.13.3 Windows ZIP. The sidecar matches the installed manifest byte for byte; the inventory lists 90 distributed snapshots and 135 upstream coordinates.

## Release asset check

- [ ] Compare the exact upstream build record, downloaded snapshots, and published asset receipts. Publish the manifest as a replacement and retire only the five numbered archives if all required sources are verified and reachable without the archives.
- [x] Verify the actual release state and record any remaining gap. All 90 retained snapshots match the November 29 upstream download artifact by SHA-256, covering all 84 archive mounts in the variant build log. The log reports a cached rav1e layer and does not identify the lockfile after `cargo update cc`. Exact GitHub revision checks passed for all 113 distinct GitHub coordinates; some non-GitHub endpoints returned challenge pages instead of sources. Keep the five assets pending verified coverage outside those archives.
