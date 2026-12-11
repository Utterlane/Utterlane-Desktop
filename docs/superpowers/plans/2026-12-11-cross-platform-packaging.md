# Cross-platform packaging implementation plan

> **For agentic workers:** Use `executing-plans` for inline implementation and `test-driven-development` for new package behavior.

**Goal:** Build one relocatable Linux x86_64 distribution and separate native macOS app archives from the same Desktop version and source as the Windows package.

**Architecture:** Keep the Windows packager and runtime matrix. The Unix recipes assemble a qualified staging tree; a standard-library packager constructs and verifies the archive, model pins and manifest. Native build, relocated smoke and asset staging are distinct gates.

**Constraints:** No version bump, Windows tier changes, product behavior changes, Linux audit imports, dependency acquisition, workflow runs, publication, or deletion during local implementation. Commit public-safe source only. The first checkpoint uses synthetic fixtures; it cannot establish a native ABI or OS support floor.

## Tasks

- [ ] Add failing archive tests: independently check the relocated Linux and macOS layouts, Cargo-derived version, model digest refusal, incomplete payload refusal, archive tampering and executable modes.
- [ ] Implement `scripts/package_unix.py`: accept only the defined payload and license/record paths, verify both pinned models, derive package version from the Desktop Cargo manifest, and refuse a wrong tag or incomplete archive.
- [ ] Document and wire the native jobs: use the existing source pins, qualify the Unix codec by exact source and configure flags, measure target linkage, smoke the relocated binaries and emit source/runtime manifests. Keep branch previews read-only with respect to the Release API; preserve the Windows tests, tier staging and validation.
- [ ] Run the local package fixtures and workflow contract checks; obtain one independent whole-range review. Commit only verified milestones. Record pending acquisition and native qualification separately.

**Review focus:** Declared target but wrong binary architecture; a helper or runtime built for the runner rather than the release CPU/OS floor; an archive that worked only in its build tree; a recursive library dependency that went unrecorded; a failed matrix job or manual rehearsal reaching release attachment.
