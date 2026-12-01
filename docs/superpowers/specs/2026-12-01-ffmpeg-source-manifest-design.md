# FFmpeg source manifest design

The 0.13.3 Windows prerelease shipped four FFmpeg DLLs and five large source-cache attachments. Recipients should be able to find the matching source starting from a compact manifest, and maintainers should be able to generate it automatically from an opt-in codec build. New default desktop packages still omit FFmpeg.

## Approaches

A link to the top-level FFmpeg revision is short but misses library sources and build recipes. Republishing the entire cache preserves the snapshots but includes redundant files and still does not identify resolutions made after download. Use version-pinned upstream coordinates backed by an audited inventory and clear links to the existing archives while any source-access gap remains.

## Build and release

- Add a Python 3.11+ standard-library generator that reads the Windows x64 SDK pin and a matching provenance inventory. It verifies all four DLLs in the supplied directory or Windows ZIP and emits a deterministic, self-contained Markdown manifest. It never uses the network.
- Expose generation through an opt-in CMake flag on the existing Windows shared-SDK build. The generated manifest is installed beside the worker and DLLs in private staging. Independent local builds with other SDKs, and default Utterlane builds without FFmpeg, keep their current dependency requirements.
- Anchor the inventory to the FFmpeg source and recipe revisions, preserve the origin and digest of the snapshots, and distinguish the build-time evidence from candidate upstream links. An unresolved input, unverified revision, or expiring cache link does not qualify as a replacement. Keep the 0.13.3 binary and core source ZIP intact. Only retire the five assets after recipients can obtain the exact required sources through the replacement.
