# Update center implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a complete, explicit-confirmation update center for Utterlane Desktop and its bundled CrispASR engine, covering release metadata and archives, GitHub discovery, Settings/banner/native notifications, a portable app-swap helper with rollback, a managed engine directory with fallback, and declared, backed-up, transactional user-data migrations.

**Architecture:** A new `crates/update` library owns release/update manifest and migration-notice types, strict archive verification, bounded HTTP discovery/download, update state and staging, the `AppUpdateBackend` boundary, and the portable backend's apply preparation. A new dependency-light `crates/updater` helper performs the app-directory swap, launch handshake, rollback and result record after the app exits. `crates/local-asr` owns `engine.json`, active managed-engine resolution and engine switch gating; `crates/desktop` owns the app-data migration coordinator; `crates/app` coordinates service quiescence, engine activation and readiness; `crates/platform-actions` adds isolated update notifications; `crates/iced-app` adds Settings → Updates, confirmations containing every declared migration, fixed-slot workspace banners and background tasks; Python release scripts generate and verify `engine.json`, engine archives, the update manifest and the 15-asset set. The canonical `engine.json`/active-pointer schema types live in `crates/local-asr::engine` so runtime resolution and updater verification share one parser; `crates/update` re-exports and consumes those types rather than duplicating the schema or dragging HTTP/archive dependencies into the core.

**Tech Stack:** Rust 2024, Iced 0.14, existing `reqwest =0.13.5` with rustls (existing features `blocking`, `json`, `rustls`), `serde`/`serde_json`, `semver =1.0.28`, `sha2 =0.10.9`, `zip =4.6.1` with `deflate`, `tar =0.4.46`, `flate2 =1.1.11`, `tempfile =3`, `windows-sys =0.61.2`, `libc =0.2`, `tokio` `time` feature already in the lock, and Python 3.11+ standard library.

**Spec:** [Update center for Utterlane Desktop and CrispASR](../specs/2026-12-22-update-center-design.md)

## Global Constraints

- Updates remain explicit two-step decisions: discovering is separate from applying; never download, install or relaunch silently; every Update action opens a confirmation dialog first; no downgrade, prerelease channel or automatic relaunch.
- Application and engine updates are independently selectable and confirmed; the engine target is the release manifest's engine entry even after the app updates; an external `settings.engine` is authoritative, never replaced, and has no engine update path.
- User data is preserved: no deletion or lossy replacement of settings, models, custom model catalog entries, vocabulary, transcripts, history, recovery data or audio. A migration is allowed only when declared in the target manifest's `data_migrations`, shown in full before confirmation, backed up durably under `<app-data>/backups/<timestamp>-<from-version>/`, journaled, transactional, idempotent and recoverable; backups remain after success and are never deleted automatically by the updater.
- The app-update apply layer is an `AppUpdateBackend` boundary with a portable helper backend and a fake installer backend for tests. A future installer-framework backend is allowed; no installer framework, NSIS/WiX/MSI packaging, toolchain acquisition, code signing or elevation is required or added in this change. Read-only/protected or development installations without an eligible backend fall back to **View release**.
- No engine pin changes: keep existing CrispASR/ggml revisions in every source, workflow and script; `engine.json` and engine archives are derived from the already-built pinned engines. Existing exact-pin qualification rules stay in force.
- No release archive, package, staging directory or backup may contain `.gguf` model weights; existing zero-weight guards are extended to engine archives and update-manifest verification.
- Privacy and idle cost: contact only GitHub API (`https://api.github.com/repos/Utterlane/Utterlane-Desktop/releases/latest`) and verified GitHub release downloads; use `User-Agent: Utterlane-Desktop/<version>`; send no identifiers, transcripts, audio, filenames or machine details; bound response size, timeouts, entries and expanded bytes; use ETag; fail silently outside Settings; no analytics. Updates run as one-shot delayed tasks, never constantly waking subscriptions.
- Filesystem roots (`C:\`, `D:\`, `/`) are read-only. Helpers, staging, extraction, activation and migrations reject root paths, absolute archive paths, traversal, symlinks/reparse points and deleting targets they did not stage/back up.
- Preserve transcription priority: update checks/downloads/application stay off capture/transcription paths; never quit/restart/stop engine children during active recording, import, finalization or speaker work; an app update whose staging finishes while work is active waits in **Update ready** for explicit **Restart and update**.
- Iced: update banners use fixed slots with zero-height placeholders beside existing notices; keep approved Blue Harmony palette/dialog/keyboard recipes and document new patterns in `docs/design-kit/README.md`; do not rewrite `docs/mockup-design/index.html`.
- Cross-platform capability-based behavior on Windows, Linux and macOS. Only Windows native runtime verification exists on this host; Linux/macOS native behavior is a deferred untested path with a return trigger, never a reason to omit the feature.
- New crates start at version `0.1.0` and Apache-2.0; `crates/platform-actions` keeps GPL-3.0-only. Add only cached/locked dependencies; keep `--locked --offline`; update each affected `Cargo.lock` and review it. Use `docs/build-scratch.md` isolate lanes for material Cargo batches; no live GitHub calls in automated tests; no publishing or release-build runs.

## Review Focus

- **Interrupted update or migration between durable steps (power loss, killed helper, partial publication).** A user expects the old installation and original data restored with backups retained and no live install overwritten by stale staging; tests belong to Task 5 (journal `Running` recovery restores backup and surfaces failure), Task 8/9 (pointer publish failure keeps old active engine and backup), and Task 13 (helper fault injection between renames restores old install and relaunches it).
- **Declared migrations hidden from confirmation or not actually enforced.** A user expects every `data_migrations` summary visible in the confirmation before the Update button, unimplemented declarations rejected/surfaced, and code migrations without a matching declaration refused; tests belong to Task 3 (schema rejection), Task 5 (`UnknownMigration` and undeclared-registered-migration refusal), and Task 16 (dialog ordering/exposure of every summary).
- **Symlinked, reparse-point or root paths in install, staging, backup, engine pointer, archive or migration targets.** A user expects no link followed or unrelated target deleted; tests belong to Task 1 (engine pointer/tree/root links), Task 4 (archive link/reparse/absolute/traversal), Task 5 (affected-path link/root refusal), and Task 13 (helper install/staged/backup/root links refused).
- **External CrispASR selected while a managed engine copy exists.** A user expects source **External engine**, no engine Update/replacement action, the external selection untouched, and **Use bundled engine** operating only for an active managed engine; tests belong to Task 2 (external precedence), Task 9 (service refuses pointer change for explicit external), and Task 16 (view hides Update/bundled actions for external and offers bundled only for managed).
- **Read-only/protected install, insufficient free space or cancellation during staging/extraction.** A user expects the in-place action to become **View release** or an actionable failure, partial staging removed, and the old installation and user data untouched; tests belong to Task 11/12 (storage probe, native backend eligibility, cancellation and free-space admission) and Task 13 (locked-file swap rollback).

---
### Task 1: Engine identity, inventory verification and active-pointer schema

**Files:**
- Create: `crates/local-asr/src/engine.rs`
- Modify: `crates/local-asr/src/lib.rs` (`pub mod engine;` and re-exports)
- Test: `crates/local-asr/tests/engine_identity.rs`

**Interfaces:**
- Consumes: existing `serde`, `serde_json`, `sha2` dependencies in `crates/local-asr/Cargo.toml`.
- Produces:
```rust
// crates/local-asr/src/engine.rs
pub const ENGINE_SCHEMA: u32 = 1;
pub const ENGINE_FILE: &str = "engine.json";
pub const ACTIVE_POINTER_FILE: &str = "active.json";
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineFile { pub path: String, pub bytes: u64, pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub mode: Option<u32> }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineIdentity { pub schema: u32, pub engine_id: String, pub version: String,
    pub crispasr_revision: String, pub ggml_revision: String, pub platform: String,
    pub min_app_version: String, pub files: Vec<EngineFile> }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveEnginePointer { pub schema: u32, pub engine_id: String, pub directory: String,
    pub manifest_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub previous_directory: Option<String> }
pub enum EngineError { Io(std::io::Error), Invalid(String), Busy(String), ResidentBusy(String), TargetExists(String) }
pub fn derive_engine_id(crispasr_revision: &str, ggml_revision: &str) -> Result<String, EngineError>;
pub fn current_platform() -> &'static str;
pub fn normalize_version(raw: &str) -> Result<String, EngineError>;
pub fn read_identity(engine_root: &std::path::Path) -> Result<EngineIdentity, EngineError>;
pub fn validate_identity(identity: &EngineIdentity) -> Result<(), EngineError>;
pub fn validate_inventory_path(path: &str) -> Result<(), EngineError>;
pub fn manifest_digest(engine_root: &std::path::Path) -> Result<String, EngineError>;
pub fn verify_inventory(engine_root: &std::path::Path, identity: &EngineIdentity) -> Result<(), EngineError>;
pub fn engine_id_root(engines_root: &std::path::Path, directory: &str) -> Result<std::path::PathBuf, EngineError>;
```
- `EngineIdentity` JSON keys are fixed for Python in Task 19: `schema, engine_id, version, crispasr_revision, ggml_revision, platform, min_app_version, files[{path,bytes,sha256,mode?}]`. `derive_engine_id` returns `crispasr-<first 12 lowercase hex of crispasr_revision>-ggml-<first 12 of ggml_revision>` and rejects non-hex or shorter than 12 revisions. `current_platform()` is `windows-x64`, `linux-x64`, `macos-arm64` or `macos-x64`. `normalize_version` collapses whitespace to single spaces, trims, rejects empty/control characters/over 128 characters. `read_identity` parses and validates via `validate_identity`; validation enforces `schema == 1`, `platform == current_platform()`, derivation, safe relative inventory paths (all under `crispasr/`, no `..`, root, `\`, drive prefix, duplicates case-insensitively, `.gguf`, 64 lowercase hex SHA-256, non-empty file sizes, optional mode `0..=0o7777`); `verify_inventory` requires exactly `engine.json` plus the listed regular non-link files with identical bytes/hash and Unix modes when recorded, rejecting extra files/directories and links/reparse points.

- [ ] **Step 1: Write the failing test**

Create `crates/local-asr/tests/engine_identity.rs` with local fixture helpers `sha256(bytes)` and `temp_engine()` (writes `crispasr/engine.bin` + `engine.json` using `serde_json::to_vec`):
```rust
use local_asr::engine::{derive_engine_id, manifest_digest, read_identity, validate_identity,
    validate_inventory_path, verify_inventory, EngineError, EngineFile, EngineIdentity};

#[test]
fn engine_identity_roundtrips_and_verifies_inventory() {
    let fixture = temp_engine(EngineIdentity {
        schema: 1, engine_id: derive_engine_id(&"a".repeat(40), &"b".repeat(40)).unwrap(),
        version: "CrispASR 1.2.3".into(), crispasr_revision: "a".repeat(40),
        ggml_revision: "b".repeat(40), platform: local_asr::engine::current_platform().into(),
        min_app_version: "0.50.0".into(), files: vec![EngineFile { path: "crispasr/engine.bin".into(),
            bytes: 12, sha256: sha256(b"engine bytes"), mode: None }],
    });
    let id = read_identity(&fixture.root).unwrap();
    assert_eq!(manifest_digest(&fixture.root).unwrap(),
        sha256(&std::fs::read(fixture.root.join("engine.json")).unwrap()));
    verify_inventory(&fixture.root, &id).unwrap();
}

#[test]
fn engine_identity_rejects_bad_schema_paths_weights_and_modified_files() {
    assert!(derive_engine_id("short", &"b".repeat(40)).is_err());
    assert!(local_asr::engine::normalize_version("a\nb").is_err());
    for path in ["/abs", "../x", "crispasr/../x", "crispasr/C:/x", "crispasr/a.gguf", "other/a"] {
        assert!(validate_inventory_path(path).is_err(), "{path}");
    }
    let fixture = temp_engine(valid_identity());
    let mut bad = valid_identity();
    bad.schema = 2;
    assert!(matches!(validate_identity(&bad), Err(EngineError::Invalid(_))));
    let mut bad_path = valid_identity();
    bad_path.files[0].path = "../escape".into();
    assert!(validate_identity(&bad_path).is_err());
    let mut duplicate = valid_identity();
    duplicate.files.push(duplicate.files[0].clone());
    assert!(validate_identity(&duplicate).is_err());
    std::fs::write(fixture.root.join("crispasr/engine.bin"), b"changed").unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    std::fs::write(fixture.root.join("crispasr/extra.bin"), b"extra").unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    std::fs::write(fixture.root.join("crispasr/extra.gguf"), b"x").unwrap();
    assert!(verify_inventory(&fixture.root, &valid_identity()).is_err());
    #[cfg(unix)] { /* replace engine.bin or engine.json with symlink and assert rejection */ }
}
```
Add focused cases for: schema != 1 rejection, `read_identity` malformed/missing/extra JSON field rejection, symlink/reparse rejection for `engine.json`/inventory/engine directory, mode mismatch on Unix, and `engine_id_root` rejecting `..`, separators, absolute and linked directories.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/local-asr/Cargo.toml --test engine_identity`
Expected: FAIL to compile with missing `local_asr::engine` module/functions.

- [ ] **Step 3: Implement the module and exports**

Create `crates/local-asr/src/engine.rs` with the types and functions above, `Display`/`Error` for `EngineError`, path/link checks using `symlink_metadata` (`FileType::is_symlink`, Unix `mode & 0o170000` only regular file for inventory files, no directory links), and `read_identity`/`verify_inventory` limits. Update `crates/local-asr/src/lib.rs` to expose `pub mod engine;` and the five public schema types/functions. Reuse `sha2::Sha256` with bounded streaming reads.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/local-asr/Cargo.toml --test engine_identity`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/local-asr/src/engine.rs crates/local-asr/src/lib.rs crates/local-asr/tests/engine_identity.rs
git commit -m "feat(local-asr): verify engine identity and inventory"
```

---

### Task 2: Active managed-engine resolution, fallback and diagnostics

**Files:**
- Modify: `crates/local-asr/src/engine.rs` (managed resolver/types)
- Modify: `crates/local-asr/src/cpu.rs`, `crates/local-asr/src/lib.rs`, `crates/local-asr/src/resident.rs`, `crates/local-asr/src/speaker_stream.rs`
- Modify: `crates/desktop/src/settings.rs`, `crates/desktop/src/main.rs`, `crates/desktop/src/transcription.rs`, `crates/desktop/src/live_speakers/backend.rs`
- Modify: `crates/app/src/service.rs`, `crates/iced-app/src/preferences/mod.rs`
- Test: `crates/local-asr/tests/engine_resolution.rs`, existing `crates/local-asr/src/cpu.rs` tests, `crates/desktop/src/main.rs` or new pure diagnostic test, `crates/iced-app/src/preferences/tests.rs`

**Interfaces:**
- Consumes: Task 1 schema/identity/pointer functions; existing `CpuFeatures`, `CpuTier`, `BundledEngine`, `fallback_engines`, `CrispAsr`, `resident::{available,Lease}`, `speaker_stream`.
- Produces:
```rust
// crates/local-asr/src/engine.rs
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineSource { Bundled, Managed { engine_id: String }, External }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedEngine { pub source: EngineSource, pub root: PathBuf, pub executable: PathBuf,
    pub tier: CpuTier, pub identity: Option<EngineIdentity> }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveEngineStatus { pub source: EngineSource, pub identity: Option<EngineIdentity>,
    pub root: Option<PathBuf>, pub executable: Option<PathBuf> }
pub fn configure_managed_root(engines_root: Option<&std::path::Path>);
pub fn configured_managed_root() -> Option<std::path::PathBuf>;
pub fn resolve_engine(package_executable: &Path, explicit: Option<&Path>, managed_engines_root: Option<&Path>, features: CpuFeatures) -> Option<ResolvedEngine>;
pub fn active_engine() -> Option<ResolvedEngine>;
pub fn active_executable() -> Option<PathBuf>;
pub fn active_engine_status(explicit: Option<&Path>) -> ActiveEngineStatus;
pub fn fallback_engines_for(failed: &Path, package_executable: Option<&Path>, managed_engines_root: Option<&Path>) -> Vec<BundledEngine>;
pub fn is_packaged_or_managed_executable(path: &Path) -> bool;
// crates/local-asr/src/cpu.rs additions
pub fn engine_in_root(engine_root: &Path, features: CpuFeatures) -> Option<BundledEngine>;
pub fn fallback_in_root(engine_root: &Path, failed: &Path) -> Vec<BundledEngine>;
// crates/local-asr/src/speaker_stream.rs
pub fn active_speaker_stream() -> Option<PathBuf>;
```
- `resolve_engine` order: explicit `Some(path)` → `External` (never managed/bundled replacement); else valid managed pointer (`active.json` pointer schema 1, directory safe and equal to `engine_id`, engine root under configured `engines_root`, `manifest_digest` matches `engine.json`, identity read/validated, platform matches, canonical containment, CPU tier selected by `engine_in_root`) → `Managed`; else package engine via `engine_in_root(package_executable.parent()? , features)` → `Bundled`. Malformed/missing/redirected/incompatible managed entries fall back to `Bundled` without deleting managed files.
- `active_engine_status(explicit)` returns `External` with `identity: None` for explicit paths; `Managed` with identity for active managed; `Bundled` with optional identity read from package root (`engine.json` beside `crispasr/`), missing/invalid identity => `None` but still `Bundled` if executable resolves.
- `fallback_engines_for` returns lower tiers within the failed engine root first (existing `fallback_in_root`), then for a failed executable inside a managed engine root returns CPU-supported package engine tiers most-capable first; external paths return empty. `CrispAsr::new_with_cancellation` uses this chain, treats packaged/managed candidates as supporting `--print-progress` without external probe, and retains existing refusal fallback behavior. `resident::available/Lease::for_engine/bundle_paths` and `speaker_stream::active_speaker_stream` use active engine paths; `Lease::for_engine` accepts packaged/managed candidates including retained previous managed directories via `is_packaged_or_managed_executable`.
- `Settings::speech_engine` returns `self.engine.clone().or_else(local_asr::active_executable)`; `desktop/src/main.rs` `engine` diagnostic prints `Active engine: bundled|managed|external`, `Engine version`, `Engine ID`, `Source path`, `Executable` plus existing detected sets/tier. `Preferences::load` uses active engine availability instead of only package boolean; `Preferences::has_speech_engine` uses active executable. Update all callers of `bundled_executable()` that mean runtime engine (list from grep: app/service, desktop settings/main/live/transcription, local-asr lib/resident/speaker_stream, iced-app preferences) to `active_executable()` while keeping `bundled_engine`/`bundled_engine_choice` package-only.

- [ ] **Step 1: Write the failing test**

Create `crates/local-asr/tests/engine_resolution.rs` with tests asserting:
```rust
#[test]
fn valid_managed_engine_is_active_and_invalid_entries_fall_back_to_package() {
    let fixture = two_engines_and_package(); // temp package exe + crispasr/crispasr; managed engines/<id> tree + active.json
    let resolved = resolve_engine(&fixture.package_exe, None, Some(&fixture.engines), CpuFeatures::default()).unwrap();
    assert_eq!(resolved.source, EngineSource::Managed { engine_id: fixture.id.clone() });
    assert!(resolved.executable.starts_with(fixture.engines.join(&fixture.id)));
    for corrupt in [Corruption::MissingPointer, Corruption::WrongDigest, Corruption::WrongPlatform,
                    Corruption::DirectoryEscape, Corruption::LinkedEngine, Corruption::MissingExecutable] {
        fixture.corrupt(corrupt);
        assert_eq!(resolve_engine(&fixture.package_exe, None, Some(&fixture.engines), CpuFeatures::default()).unwrap().source, EngineSource::Bundled);
    }
}

#[test]
fn external_engine_is_authoritative_and_fallbacks_stay_in_engine_then_package() {
    let fixture = two_engines_and_package();
    let external = fixture.root.path().join("custom-crispasr");
    std::fs::write(&external, b"x").unwrap();
    let chosen = resolve_engine(&fixture.package_exe, Some(&external), Some(&fixture.engines), CpuFeatures::default()).unwrap();
    assert_eq!(chosen.source, EngineSource::External);
    assert_eq!(chosen.executable, external);
    assert_eq!(active_engine_status(Some(&external)).source, EngineSource::External);
    let managed = fixture.managed_executable();
    let chain = fallback_engines_for(&managed, Some(&fixture.package_exe), Some(&fixture.engines));
    assert!(chain.iter().any(|e| e.executable.starts_with(&fixture.engines)));
    assert!(chain.iter().any(|e| e.executable.starts_with(&fixture.package_exe.parent().unwrap())));
    assert!(fallback_engines_for(&external, Some(&fixture.package_exe), Some(&fixture.engines)).is_empty());
}
```
Add cases: missing/malformed `active.json`, wrong digest, wrong platform, directory traversal, symlinked pointer/engine root/file, missing package baseline, active status version/source for all three sources, `active_speaker_stream` and resident bundle path beside active tier, `cpu::engine_in_root` tier preference and fallback, `active_engine_status` with missing identity, Task-13-relevant retained previous managed path accepted by `is_packaged_or_managed_executable` and `fallback_engines_for`; a process-global test touching `configure_managed_root` serializes via a test `Mutex`. Update existing diagnostics/Preferences tests to assert new labels and active resolution.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/local-asr/Cargo.toml --test engine_resolution`
Expected: FAIL to compile with missing resolver types/functions.

- [ ] **Step 3: Implement resolver and update consumers**

Implement `engine.rs` resolver/status/fallback helpers and `cpu.rs` `engine_in_root`/`fallback_in_root`; keep `bundled_engine`/`fallback_engines` behavior for package roots. Update `resident.rs` (`available`, `Lease::for_engine`, `select` callers unchanged), `speaker_stream.rs`, `lib.rs` `CrispAsr::new_with_cancellation`, desktop settings/main/transcription/live speaker backend, app `selection`/`configure_speech`/`recording_setup`, and Iced preferences. Format diagnostic lines exactly as above. Existing job manifests keep absolute `EngineSelection.executable`; do not rewrite them.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/local-asr/Cargo.toml --test engine_resolution`
Run: `cargo test --locked --offline --manifest-path crates/local-asr/Cargo.toml --lib cpu::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/local-asr/src crates/local-asr/tests/engine_resolution.rs crates/desktop/src crates/app/src/service.rs crates/iced-app/src/preferences
git commit -m "feat(local-asr): resolve active managed engine with bundled fallback"
```

---

### Task 3: Update manifest, migration notices, SemVer and strict schema validation

**Files:**
- Create: `crates/update/Cargo.toml`, `crates/update/Cargo.lock`, `crates/update/src/lib.rs`, `crates/update/src/error.rs`, `crates/update/src/model.rs`, `crates/update/src/cancel.rs`
- Test: `crates/update/tests/model.rs`

**Interfaces:**
- Consumes: `local-asr` path dependency; cached crates `serde =1`, `serde_json =1`, `semver =1.0.28`, `sha2 =0.10.9`, `zip =4.6.1` (`default-features = false, features = ["deflate"]`), `tar =0.4.46`, `flate2 =1.1.11`, `tempfile =3`, `reqwest =0.13.5` (`default-features = false, features = ["blocking","json","rustls"]`); `[target.'cfg(windows)'.dependencies] windows-sys =0.61.2` feature `Win32_Storage_FileSystem`; `[target.'cfg(unix)'.dependencies] libc =0.2`.
- Produces:
```rust
// crates/update/src/error.rs
#[derive(Debug)]
pub enum BackendFallback { DevelopmentBuild, UnsupportedLayout, MissingPackageManifest, MissingHelper,
    ReadOnlyInstall, InsufficientSpace, UnsupportedInstaller, Unavailable(String) }
impl BackendFallback { pub fn message(&self) -> String; }
#[derive(Debug)]
pub enum UpdateError { Io(std::io::Error), Network(String), RateLimited, HttpStatus(u16), TooLarge,
    Invalid(String), InsecureOrigin(String), Verification(String), Cancelled, Archive(String),
    Ineligible(BackendFallback), Helper(String) }
impl UpdateError { pub fn is_cancelled(&self) -> bool; pub fn user_message(&self) -> String; }
// crates/update/src/cancel.rs
#[derive(Clone, Default)] pub struct CancelToken(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl CancelToken { pub fn new() -> Self; pub fn cancel(&self); pub fn is_cancelled(&self) -> bool;
    pub fn check(&self) -> Result<(), UpdateError>; }
// crates/update/src/model.rs
pub const UPDATE_MANIFEST_SCHEMA: u32 = 1;
pub const PLATFORMS: [&str; 4] = ["windows-x64", "linux-x64", "macos-arm64", "macos-x64"];
pub use local_asr::engine::{EngineFile, EngineIdentity};
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")] pub enum ArchiveFormat { Zip, TarGz } // JSON "zip" / "tar.gz"
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)] pub struct DataMigration { pub id: String, pub summary: String }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)] pub struct InstallerArtifact { pub backend: String, pub asset: String, pub bytes: u64, pub sha256: String }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)] pub struct AppRelease { pub asset: String, pub bytes: u64, pub sha256: String,
    pub format: ArchiveFormat, #[serde(default, skip_serializing_if = "Option::is_none")] pub installer: Option<InstallerArtifact>,
    #[serde(default)] pub data_migrations: Vec<DataMigration> }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)] pub struct EngineRelease { pub engine_id: String, pub version: String,
    pub crispasr_revision: String, pub ggml_revision: String, pub asset: String, pub bytes: u64, pub sha256: String,
    pub format: ArchiveFormat, pub min_app_version: String, #[serde(default)] pub data_migrations: Vec<DataMigration> }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)] pub struct UpdateManifest { pub schema: u32, pub version: String, pub tag: String,
    pub release_url: String, pub platforms: std::collections::BTreeMap<String, AppRelease>,
    pub engines: std::collections::BTreeMap<String, EngineRelease> }
pub fn parse_release_tag(tag: &str) -> Option<semver::Version>; // accepts vX.Y.Z without pre-release/build metadata
pub fn is_newer(installed: &semver::Version, release: &semver::Version) -> bool;
pub fn canonical_release_url(version: &str) -> String; // https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v<version>
pub fn app_asset_name(version: &str, platform: &str, format: ArchiveFormat) -> String;
pub fn engine_asset_name(engine_id: &str, platform: &str, format: ArchiveFormat) -> String; // Utterlane-CrispASR-<id>-<platform>.zip|.tar.gz
pub fn validate_data_migrations(list: &[DataMigration]) -> Result<(), UpdateError>;
pub fn parse_manifest(bytes: &[u8], expected_version: &str, expected_tag: &str) -> Result<UpdateManifest, UpdateError>;
```
- Manifest JSON keys are fixed for Python in Task 19: top-level `schema, version, tag, release_url, platforms, engines`; `AppRelease` has `asset, bytes, sha256, format, installer?, data_migrations`; `EngineRelease` adds `engine_id, version, crispasr_revision, ggml_revision, min_app_version`. `parse_manifest` requires schema 1, valid SemVer version, `tag == v<version>`, exact canonical `release_url`, the four platform keys in both maps (no extra/unknown platform keys), safe basename asset names matching the exact formulas for the format (`windows-x64` zip; Unix `tar.gz`), positive bytes, lowercase 64-hex SHA-256, engine `engine_id == derive_engine_id(...)`, valid `min_app_version` SemVer, valid migration ids (`[a-z0-9][a-z0-9._-]{0,63}`) with unique ids and non-empty single-line summaries <= 200 chars with no control characters. Installer metadata backend matches `[a-z0-9][a-z0-9-]{0,63}`, safe asset basename, positive size/hash. Unknown fields and schema >1 are rejected with `UpdateError::Invalid` or `Verification`; never accepted as installable metadata.
- `lib.rs` re-exports the public types/functions; all later tasks import from `update::...` and `update::model::...`. Generate `crates/update/Cargo.lock` offline and verify with `--locked --offline`.

- [ ] **Step 1: Write the failing test**

Create `crates/update/tests/model.rs`:
```rust
fn valid_manifest() -> serde_json::Value { /* fixture with version 0.51.0, tag v0.51.0, canonical release_url,
  all four platform entries, engine entries derived from 40-char revisions, empty migrations */ }

#[test]
fn manifest_requires_exact_platforms_assets_migrations_and_engine_identity() {
    let bytes = serde_json::to_vec(&valid_manifest()).unwrap();
    let parsed = update::parse_manifest(&bytes, "0.51.0", "v0.51.0").unwrap();
    assert_eq!(parsed.version, "0.51.0");
    for mutate in [
        |v: &mut serde_json::Value| { v["schema"] = 2.into(); },
        |v: &mut serde_json::Value| { v["tag"] = "v0.51.1".into(); },
        |v: &mut serde_json::Value| { v["release_url"] = "https://example.invalid/v0.51.0".into(); },
        |v: &mut serde_json::Value| { v["platforms"].as_object_mut().unwrap().remove("macos-x64"); },
        |v: &mut serde_json::Value| { v["platforms"]["windows-x64"]["asset"] = "Utterlane-Desktop-0.51.0-windows-x64.tar.gz".into(); },
        |v: &mut serde_json::Value| { v["engines"]["windows-x64"]["engine_id"] = "wrong".into(); },
        |v: &mut serde_json::Value| { v["engines"]["windows-x64"]["data_migrations"] = serde_json::json!([
            {"id":"same","summary":"one"},{"id":"same","summary":"two"}]); },
        |v: &mut serde_json::Value| { v["platforms"]["linux-x64"]["data_migrations"] = serde_json::json!([
            {"id":"m","summary":"line\u0007break"}]); },
    ] {
        let mut v = valid_manifest(); mutate(&mut v);
        assert!(update::parse_manifest(&serde_json::to_vec(&v).unwrap(), "0.51.0", "v0.51.0").is_err());
    }
    assert!(update::parse_release_tag("v0.51.0-rc.1").is_none());
    assert!(update::is_newer(&semver::Version::new(0, 50, 0), &semver::Version::new(0, 51, 0)));
    assert_eq!(update::app_asset_name("0.51.0", "macos-arm64", update::ArchiveFormat::TarGz),
        "Utterlane-Desktop-0.51.0-macos-arm64.tar.gz");
    assert_eq!(update::engine_asset_name("crispasr-aaaaaaaaaaaa-ggml-bbbbbbbbbbbb", "windows-x64", update::ArchiveFormat::Zip),
        "Utterlane-CrispASR-crispasr-aaaaaaaaaaaa-ggml-bbbbbbbbbbbb-windows-x64.zip");
}
```
Also cover data-migration parsing (empty allowed; invalid id/summary/newline rejected), optional installer artifact valid/invalid, SemVer ordering including pre-release installed versions, `parse_manifest` mismatch with expected version/tag, and unknown field rejection.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test model`
Expected: FAIL with missing crate/module/types.

- [ ] **Step 3: Implement crate scaffold and manifest validation**

Create the crate with the exact dependencies and modules; add `crates/update/Cargo.lock` using `cargo generate-lockfile --offline --manifest-path crates/update/Cargo.toml`; implement types, asset/tag/url formulas and validation. Re-export `local_asr::engine::{EngineFile, EngineIdentity}` rather than redefining them.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test model`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/update
git commit -m "feat(update): add release manifest and migration metadata model"
```

---

### Task 4: Strict archive plan, extraction, verification and free-space admission

**Files:**
- Create: `crates/update/src/archive.rs`, `crates/update/src/storage.rs`
- Modify: `crates/update/src/lib.rs`
- Test: `crates/update/tests/archive.rs`

**Interfaces:**
- Consumes: Task 1 `EngineIdentity`/`verify_inventory`; Task 3 `ArchiveFormat`, `AppRelease`, `EngineRelease`, `UpdateError`; `zip`, `tar`, `flate2`, `sha2`, `tempfile`; platform `statvfs`/`GetDiskFreeSpaceExW` via `libc`/`windows-sys`.
- Produces:
```rust
// crates/update/src/archive.rs
#[derive(Clone, Copy, Debug)]
pub struct ArchiveLimits { pub max_entries: usize, pub max_expanded_bytes: u64, pub max_single_file_bytes: u64 }
impl Default for ArchiveLimits { /* 20_000 entries, 8 GiB expanded, 4 GiB per file */ }
pub struct Extractor { pub limits: ArchiveLimits }
impl Extractor {
    pub fn new() -> Self;
    pub fn extract_app(&self, archive: &Path, format: ArchiveFormat, platform: &str, version: &str,
        destination: &Path, progress: &mut dyn FnMut(u64, u64), cancel: &CancelToken) -> Result<ExtractedApp, UpdateError>;
    pub fn extract_engine(&self, archive: &Path, format: ArchiveFormat, platform: &str,
        destination: &Path, progress: &mut dyn FnMut(u64, u64), cancel: &CancelToken) -> Result<ExtractedEngine, UpdateError>;
}
pub struct ExtractedApp { pub payload_root: PathBuf, pub executable_rel: PathBuf, pub package_manifest: PathBuf }
pub struct ExtractedEngine { pub engine_root: PathBuf, pub identity: EngineIdentity }
pub fn verify_app_payload(app: &ExtractedApp, platform: &str, version: &str) -> Result<(), UpdateError>;
pub fn verify_engine_payload(engine: &ExtractedEngine, manifest_entry: &EngineRelease, platform: &str) -> Result<(), UpdateError>;
// crates/update/src/storage.rs
pub fn ensure_free_space(directory: &Path, required_bytes: u64) -> Result<u64, UpdateError>; // returns available bytes
```
- Archive layout rules: every entry begins with one expected top-level root: app root `Utterlane-Desktop-<version>-<platform>` (macOS contains `Utterlane.app/Contents/...`; Windows/Linux flat payload), engine root `Utterlane-CrispASR-<engine_id>-<platform>` containing `engine.json` and `crispasr/`. Reject absolute paths, drive/UNC prefixes, `\`, NUL, `.`/`..` segments, duplicate or case-insensitively colliding names, entries outside the root, unexpected top-level entries/files not present in the verified layout, symlink/hardlink/device/FIFO/special entries, reparse points (post-extract `symlink_metadata` check), `.gguf` anywhere, entry counts, single-file size and expanded total limits before/while writing. Do not follow links when creating directories; create directories with unix `0o700` and files with `create_new`; on Unix set recorded/expected modes (`0o755` executable, `0o644` otherwise for app packages; engine archive mode must match `engine.json`), on Windows reject files whose DOS attributes include reparse point/symlink. On any error/cancel remove only the new staging content created by this call (caller owns a unique destination temp directory) and leave nothing outside it.
- `extract_app` validates package `manifest.json`: Windows format `{"version","files":[{"path","bytes","sha256"}]}` and Unix format `{"version","files":{path:{"mode","bytes","sha256"}}}` as already produced by the packagers; `verify_app_payload` checks every manifest-listed file exists with exact size/hash/mode and no extra files exist; requires executable and `utterlane-updater(.exe)` plus `engine.json` at the platform engine root for the current platforms. Top-level layout allowlist per platform matches packager outputs (payload files, `crispasr/`, `licenses/`, optional HUD directories, `manifest.json`, notices). `verify_engine_payload` requires `identity` fields equal `manifest_entry` (`engine_id`, version, revisions, min_app_version, platform) and complete inventory verified by `local_asr::engine::verify_inventory` with no `.gguf`/extra files. `ensure_free_space` rejects non-existing directories and returns available bytes; callers compare against archive + expanded + configurable reserve.

- [ ] **Step 1: Write the failing test**

Create `crates/update/tests/archive.rs` with fixture builders making both ZIP and tar.gz app/engine archives, then:
```rust
#[test]
fn valid_windows_zip_and_unix_tar_roundtrip_with_modes_and_inventory() {
    for kind in [FixtureKind::WindowsZip, FixtureKind::LinuxTarGz, FixtureKind::MacosTarGz] {
        let fixture = valid_app_archive(kind);
        let dest = tempfile::tempdir().unwrap();
        let extracted = Extractor::new().extract_app(&fixture.path, fixture.format, fixture.platform,
            "0.51.0", dest.path(), &mut |_, _| {}, &CancelToken::new()).unwrap();
        verify_app_payload(&extracted, fixture.platform, "0.51.0").unwrap();
        let engine = valid_engine_archive(kind.platform);
        let edest = tempfile::tempdir().unwrap();
        let extracted_engine = Extractor::new().extract_engine(&engine.path, engine.format, kind.platform,
            edest.path(), &mut |_, _| {}, &CancelToken::new()).unwrap();
        verify_engine_payload(&extracted_engine, &engine.entry, kind.platform).unwrap();
    }
}

#[test]
fn archive_rejects_unsafe_entries_bounds_weights_and_corruption() {
    for case in [Case::Traversal, Case::Absolute, Case::BackslashDrive, Case::Duplicate,
                 Case::CaseCollision, Case::Symlink, Case::Hardlink, Case::ReparseFlag, Case::UnexpectedTopLevel,
                 Case::ExtraPayloadFile, Case::Gguf, Case::TooManyEntries, Case::TooLargeExpanded,
                 Case::SingleFileTooLarge, Case::PerFileHashMismatch, Case::PackageManifestMismatch,
                 Case::WrongEngineIdentity] {
        assert!(run_bad_archive(case).is_err(), "{case:?}");
        assert_no_partial_escape(case);
    }
    let mut cancelled = CancelToken::new(); cancelled.cancel();
    assert!(matches!(run_valid_archive_with(&cancelled), Err(UpdateError::Cancelled)));
    assert!(ensure_free_space(Path::new("Z:/definitely/missing"), 1).is_err());
    assert!(ensure_free_space(&tempfile::tempdir().unwrap().path(), u64::MAX).is_err());
}
```
Include explicit Windows ZIP tests and Unix `.tar.gz` tests including executable mode preservation and `.gguf` refusal in both; case-colliding names like `Crispasr/a` vs `crispasr/a`; `run_bad_archive` asserts nothing was written outside destination and destination temp removal leaves no partial install.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test archive`
Expected: FAIL with missing `Extractor`/`verify_*`/`ensure_free_space`.

- [ ] **Step 3: Implement extraction, verification and storage probes**

Implement two-pass plan (validate names/count/sizes and compute expanded total before writing; for tar.gz scan the compressed stream once for planning, then again for extraction). Use `zip`/`tar` with only `deflate`/existing flate2 features; never use `extractall` or link creation. Implement platform free-space query and tests.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test archive`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/update/src/archive.rs crates/update/src/storage.rs crates/update/src/lib.rs crates/update/tests/archive.rs
git commit -m "feat(update): verify and safely extract release archives"
```

---

### Task 5: Data migration coordinator with durable backups, journal, rollback and idempotence

**Files:**
- Create: `crates/desktop/src/migration.rs`
- Modify: `crates/desktop/src/lib.rs` (`pub mod migration;`), `crates/desktop/src/app_data.rs` (helper path checks if shared)
- Test: `crates/desktop/tests/migration.rs`

**Interfaces:**
- Consumes: existing `serde`, `serde_json`, `sha2`, `tempfile`, `chrono` in `crates/desktop/Cargo.toml`; Task 3's update manifest JSON contract for pending declarations (fields identical; desktop defines its own serializable mirror so it does not depend on `crates/update`).
- Produces:
```rust
// crates/desktop/src/migration.rs
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MigrationNotice { pub id: String, pub summary: String }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingMigrations { pub schema: u32, pub from_version: String, pub to_version: String,
    #[serde(default)] pub app: Vec<MigrationNotice>, #[serde(default)] pub engine: Vec<MigrationNotice> }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MigrationFailure { pub schema: u32, pub from_version: String, pub to_version: String,
    pub migration_id: Option<String>, pub message: String }
pub struct Migration {
    pub id: &'static str,
    pub introduced_in: &'static str, // app version or engine target version that owns this migration
    pub affected: fn(&Path) -> Vec<PathBuf>, // relative to app-data; safe regular files/dirs only
    pub apply: fn(&MigrationWorkspace) -> Result<(), String>,
}
pub const APP_MIGRATIONS: &[Migration] = &[]; // add only with a matching manifest declaration
pub const ENGINE_MIGRATIONS: &[Migration] = &[];
pub struct MigrationWorkspace { /* private root of copied affected paths */ }
impl MigrationWorkspace {
    pub fn root(&self) -> &Path;
    pub fn path(&self, relative: &Path) -> Result<PathBuf, String>;
    pub fn read(&self, relative: &Path) -> Result<Vec<u8>, String>;
    pub fn write(&self, relative: &Path, bytes: &[u8]) -> Result<(), String>;
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationReport { pub completed: Vec<String>, pub backup_dir: Option<PathBuf> }
#[derive(Debug)]
pub enum MigrationError { Io(io::Error), Invalid(String), UnknownMigration(String), UndeclaredMigration(String),
    Apply { id: String, message: String }, Recovery(String) }
pub fn pending_migrations_path(root: &Path) -> PathBuf; // <root>/updates/pending-migrations.json
pub fn migration_failure_path(root: &Path) -> PathBuf; // <root>/updates/migration-failure.json
pub fn timestamp_now() -> String; // UTC %Y%m%dT%H%M%SZ
pub fn read_migration_failure(root: &Path) -> Option<MigrationFailure>;
pub fn run_pending_app_migrations(root: &Path, current_version: &str, timestamp: &str, registry: &[Migration])
    -> Result<MigrationReport, MigrationError>;
pub fn run_engine_migrations(root: &Path, target_version: &str, declared: &[MigrationNotice], timestamp: &str,
    registry: &[Migration]) -> Result<MigrationReport, MigrationError>;
```
- `pending-migrations.json` JSON keys are fixed: `{"schema":1,"from_version":"...","to_version":"...","app":[{"id":"...","summary":"..."}],"engine":[]}`. `run_pending_app_migrations` no-ops when the file is missing or `to_version != current_version` (old app after rollback); corrupt pending file is `Invalid` surfaced. For a matching target, build the relevant registry set (`introduced_in == current_version`): if a registered migration is absent from pending `app` → `UndeclaredMigration`; if a declared id has no registered migration → `UnknownMigration`; both fail before changing data. Process declared entries in declared order. `run_engine_migrations` takes `declared` from the engine release entry and applies the same declared-vs-registered rule for `introduced_in == target_version`. Empty declared list with no registered migrations succeeds; a release with an unknown declaration is rejected and surfaced, never treated as done.
- Coordinator persistence and transaction: journal at `<root>/migrations/journal.json` with entries `{id, introduced_in, from_version, to_version, status: running|completed|failed, backup_dir, error?}`. For each migration: if a completed entry exists for the same id + target version, skip (idempotent); if a `running` entry exists from an interrupted run, restore its backup using the backup manifest, record `failed`, and return `MigrationError::Recovery` (surfaced); create backup directory uniquely at `<root>/backups/<timestamp>-<from_version>/` (append `-2`, `-3` if needed, never reuse/overwrite), copy every existing affected path (files or directory trees, rejecting symlinks/reparse points and any path outside app-data, inside `backups/`, `updates/`, `engines/` or `migrations/`) into `backup data/<relative>` with `backup.json` manifest of `{path, kind: file|missing, bytes, sha256}` (missing original recorded as `kind: missing`), fsync files and manifest, write+sync journal `running` before mutation. Copy affected paths into a private temp directory from backup/current files; run `apply` only against the workspace copy. On success verify every original file is still present in the workspace (no user-data deletion), publish each affected file atomically (`create_new`/temp in destination parent, set mode, sync, rename; directories keep original extra files), mark journal `completed`; backup remains forever. On any apply/publish error restore every affected path from the backup (remove only files the journal recorded as created by this migration, restore originals atomically), mark `failed`, write `migration-failure.json` bounded/privacy-safe, leave backup, and return `Apply`/`Recovery` error. On success of all pending migrations remove only `updates/pending-migrations.json` and keep all backups. `migration-failure.json` stores no user paths/transcript text beyond the fixed failure text and id.

- [ ] **Step 1: Write the failing test**

Create `crates/desktop/tests/migration.rs`:
```rust
fn write_pending(root: &Path, app: serde_json::Value) { /* write updates/pending-migrations.json with from 0.50.0 to 0.51.0 */ }
fn migration(id: &'static str, introduced_in: &'static str, affected: fn(&Path) -> Vec<PathBuf>, apply: fn(&MigrationWorkspace) -> Result<(), String>) -> Migration { /* ... */ }

#[test]
fn declared_migration_backs_up_publishes_keeps_backup_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("settings.json"), b"old-settings").unwrap();
    std::fs::create_dir(dir.path().join("models")).unwrap();
    std::fs::write(dir.path().join("models/custom.gguf"), b"user-model").unwrap(); // filename fixture only; never packaged
    write_pending(dir.path(), serde_json::json!([{"id":"settings-v2","summary":"Update settings layout"}]));
    let report = run_pending_app_migrations(dir.path(), "0.51.0", "20261222T120000Z", &[migration("settings-v2", "0.51.0", affected_settings, apply_settings_v2)]).unwrap();
    assert_eq!(report.completed, ["settings-v2"]);
    let backup = report.backup_dir.unwrap();
    assert!(backup.join("backup.json").is_file());
    assert_eq!(std::fs::read(dir.path().join("settings.json")).unwrap(), b"new-settings");
    assert_eq!(std::fs::read(dir.path().join("models/custom.gguf")).unwrap(), b"user-model");
    assert!(backup.exists(), "backup remains after success");
    assert!(!pending_migrations_path(dir.path()).exists());
    // Re-run is a no-op, and data is not duplicated or replaced.
    assert!(run_pending_app_migrations(dir.path(), "0.51.0", "20261222T120001Z", &[migration("settings-v2", "0.51.0", affected_settings, apply_settings_v2)]).unwrap().completed.is_empty());
}
```
Add tests: backup manifest hashes/sizes verify; `UnknownMigration` (declared id not registered) and `UndeclaredMigration` (registered introduced_in current but absent from pending) fail with original bytes untouched; apply failure leaves originals untouched and writes failure record; simulated journal `running` with partially modified `settings.json` restores exact original bytes from backup and returns `Recovery`; publish failure/created-file rollback restores original bytes and keeps backup; affected path traversal/root/symlink/reserved-dir rejected; duplicate declared ids rejected; backup directory collision suffix; engine declaration unknown rejected and registered missing declaration rejected; old app with pending `to_version` mismatch does nothing; corrupt pending fails surfaced.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/desktop/Cargo.toml --test migration`
Expected: FAIL to compile with missing `utterlane_desktop::migration`.

- [ ] **Step 3: Implement the coordinator**

Implement `crates/desktop/src/migration.rs` and export it in `lib.rs`; use streaming SHA-256, `tempfile` for workspace/staging, atomic write/rename helpers, and `fs::File::sync_all` plus directory sync where supported. Keep `APP_MIGRATIONS`/`ENGINE_MIGRATIONS` empty in this change (the mechanism is exercised by synthetic registry tests); never add a production migration without declaring it in `native/release-update.json` (Task 19). Add tests for fault injection through a cfg(test)-visible helper or public recovery entry point used by the tests.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/desktop/Cargo.toml --test migration`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/desktop/src/migration.rs crates/desktop/src/lib.rs crates/desktop/tests/migration.rs
git commit -m "feat(desktop): add backed-up transactional data migration coordinator"
```

---

### Task 6: Bounded GitHub release client and verified downloader

**Files:**
- Create: `crates/update/src/client.rs`, `crates/update/src/transport.rs`
- Modify: `crates/update/src/lib.rs`
- Test: `crates/update/tests/client.rs`, `crates/update/tests/support/mod.rs`

**Interfaces:**
- Consumes: Task 3 `UpdateManifest`, `parse_manifest`, `ArchiveFormat`, `UpdateError`, `CancelToken`; existing `reqwest` blocking/rustls; local `std::net::TcpListener` fixtures.
- Produces:
```rust
// crates/update/src/transport.rs
pub struct TransportRequest { pub url: String, pub headers: Vec<(String, String)>, pub max_bytes: u64 }
pub struct TransportResponse { pub status: u16, pub headers: Vec<(String, String)>, pub body: Vec<u8> }
pub trait ReleaseTransport: Send + Sync {
    fn get(&self, request: TransportRequest) -> Result<TransportResponse, UpdateError>;
    fn download(&self, request: TransportRequest, sink: &mut dyn std::io::Write,
        progress: &mut dyn FnMut(u64, u64), cancel: &CancelToken) -> Result<u64, UpdateError>;
}
pub struct ReqwestTransport { /* client and allowed origins */ }
impl ReqwestTransport {
    pub fn new() -> Result<Self, UpdateError>; // GitHub HTTPS origins only, system proxy, rustls, bounded connect/read timeouts, max redirects 5
    #[doc(hidden)] pub fn for_loopback() -> Result<Self, UpdateError>; // tests only: http://127.0.0.1 and http://localhost
}
// crates/update/src/client.rs
pub const RELEASES_LATEST_PATH: &str = "repos/Utterlane/Utterlane-Desktop/releases/latest";
pub const USER_AGENT_PREFIX: &str = "Utterlane-Desktop/";
pub const MAX_LATEST_BYTES: u64 = 1024 * 1024;
pub const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
#[derive(Clone, Debug)]
pub struct ReleaseAsset { pub name: String, pub bytes: u64, pub digest: Option<String>, pub download_url: String }
#[derive(Clone, Debug)]
pub struct ReleaseInfo { pub version: String, pub tag: String, pub release_url: String, pub assets: Vec<ReleaseAsset> }
pub enum LatestFetch { NotModified, Release { etag: Option<String>, release: ReleaseInfo } }
#[derive(Clone, Debug)]
pub struct ReleaseDownload { pub asset_name: String, pub bytes: u64, pub sha256: String, pub download_url: String }
pub struct ReleaseClient { /* transport, app_version, api_base */ }
impl ReleaseClient {
    pub fn github(app_version: &str) -> Result<Self, UpdateError>;
    pub fn new(transport: Box<dyn ReleaseTransport>, app_version: &str, api_base: &str) -> Result<Self, UpdateError>;
    pub fn fetch_latest(&self, etag: Option<&str>) -> Result<LatestFetch, UpdateError>;
    pub fn fetch_manifest(&self, release: &ReleaseInfo) -> Result<Option<UpdateManifest>, UpdateError>;
    pub fn download_verified(&self, download: &ReleaseDownload, destination: &Path,
        progress: &mut dyn FnMut(u64, u64), cancel: &CancelToken) -> Result<(), UpdateError>;
}
pub fn manifest_download(release: &ReleaseInfo) -> Option<ReleaseDownload>; // finds Utterlane-Desktop-<version>-update.json asset
```
- Request behavior: GET only; `User-Agent: Utterlane-Desktop/<app_version>` exactly and no cookies/auth/identifiers; metadata `Accept: application/vnd.github+json`; sends `If-None-Match: <etag>` when present; 304 → `NotModified`; accepts HTTP 200 only; 403/429 with rate-limit semantics → `RateLimited`, other non-200 → `HttpStatus`; malformed JSON/missing fields → `UpdateError::Invalid`; reads at most `max_bytes` (including streamed/chunked) and returns `TooLarge`; enforces connect timeout 10 s and request timeout 30 s for metadata; downloads stream in <=64 KiB chunks with read timeout, cancellation check each chunk, max_bytes = declared archive bytes (and hard cap e.g. 8 GiB), rejects truncated/overlong streams, computes SHA-256 while streaming after exact size, writes only `create_new` file inside caller's private directory. Redirects: max 5, HTTPS only in production, every redirect target must be allowlisted GitHub hosts (`github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`) and same repository download path when host is `github.com`; reject downgrade/off-origin with `InsecureOrigin`. Loopback test transport fixes requests to loopback test server only. `fetch_latest` parses GitHub release JSON: requires `draft == false`, `prerelease == false`, non-empty `tag_name`, `html_url == canonical_release_url(version)`, `tag == v<version>`, parses SemVer, ignores assets with unsafe names; `fetch_manifest`: if manifest asset missing → `Ok(None)` (legacy release); if present requires asset download URL/allowlist, downloads bytes bounded at `MAX_MANIFEST_BYTES`, checks exact asset `size` and optional GitHub `digest` (`sha256:<hex>`) when present, parses `parse_manifest` with expected version/tag; any mismatch/error returns `Err(UpdateError::Verification/Invalid)`. Release HTML URL is constructed/validated canonical; never accept arbitrary `html_url`.

- [ ] **Step 1: Write the failing test**

Create local HTTP fixture server in `tests/support/mod.rs` (`TcpListener` on `127.0.0.1:0`, records request lines/headers, handler closure with status/headers/body/redirect/partial close). In `tests/client.rs` write tests:
```rust
#[test]
fn client_sends_only_version_user_agent_and_handles_etag_304() {
    let server = FixtureServer::new(|req| { assert_eq!(req.header("user-agent"), Some("Utterlane-Desktop/0.51.0"));
        assert!(req.header("authorization").is_none()); assert!(req.header("cookie").is_none());
        if req.header("if-none-match") == Some("\"v1\"") { Response::new(304, vec![], vec![]) }
        else { Response::json(200, r#"{"draft":false,"prerelease":false,"tag_name":"v0.52.0","html_url":"https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.52.0","assets":[]}"#).header("etag", "\"v1\"") } });
    let client = test_client(&server, "0.51.0");
    let LatestFetch::Release { etag, release } = client.fetch_latest(None).unwrap() else { panic!() };
    assert_eq!(release.version, "0.52.0"); assert_eq!(etag.as_deref(), Some("\"v1\""));
    assert!(matches!(client.fetch_latest(Some("\"v1\"")).unwrap(), LatestFetch::NotModified));
    assert_eq!(server.requests().len(), 2);
}
```
Add tests: oversized metadata body (Content-Length and chunked > cap) `TooLarge`; rate-limit 403/429 → `RateLimited`; connection refused → `Network`; malformed JSON → `Invalid`; draft/prerelease/wrong repo `html_url`/prerelease tag rejected; manifest missing → `Ok(None)`; manifest size/digest mismatch → `Verification`; manifest parse failure; redirect to allowed HTTP path vs off-origin `InsecureOrigin`; download exact size/hash success and progress monotonic; truncated transfer, overlong body, wrong hash/size → error and destination file not committed as complete; cancellation mid-download → `Cancelled` and partial file removed; legacy release flagged for check-only by caller; release URL handling rejects `javascript:`/other hosts; rate-limit response body bounded. Ensure no test contacts live GitHub.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test client`
Expected: FAIL with missing client/transport.

- [ ] **Step 3: Implement transport and client**

Implement `ReqwestTransport` using `reqwest::blocking::Client::builder` with rustls, system proxy enabled, bounded timeouts and redirect policy; validate URLs/origins; implement client parsing with `serde_json::Value`/serde structs; implement download verification with streaming SHA-256 and atomic destination publication only after full size/hash success. Update `lib.rs` re-exports.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test client`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/update/src/client.rs crates/update/src/transport.rs crates/update/src/lib.rs crates/update/tests/client.rs crates/update/tests/support/mod.rs
git commit -m "feat(update): add bounded GitHub client and verified downloader"
```

---

### Task 7: Update state, availability, dismissal/notification deduplication and 24-hour scheduling

**Files:**
- Create: `crates/update/src/state.rs`, `crates/update/src/availability.rs`
- Modify: `crates/update/src/lib.rs`
- Test: `crates/update/tests/state.rs`

**Interfaces:**
- Consumes: Task 2 `ActiveEngineStatus`, `EngineSource`, `EngineIdentity`; Task 3 `UpdateManifest`, `EngineRelease`, `AppRelease`, `is_newer`, canonical URL; Task 6 `ReleaseClient`, `LatestFetch`, `ReleaseInfo`, `fetch_latest`, `fetch_manifest`, `manifest_download`; local-asr engine source.
- Produces:
```rust
// crates/update/src/state.rs
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
pub const STARTUP_CHECK_DELAY_SECS: u64 = 5;
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)] pub struct StoredLatest { pub version: String, pub tag: String,
    pub release_url: String, #[serde(default)] pub manifest: Option<UpdateManifest> }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LastCheckResult { Ok, Failed { message: String } }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateState { pub schema: u32, pub last_checked_unix: Option<u64>,
    pub last_result: Option<LastCheckResult>, pub etag: Option<String>, pub latest: Option<StoredLatest>,
    pub notified_app_version: Option<String>, pub notified_engine_id: Option<String>,
    pub dismissed_app_version: Option<String>, pub dismissed_engine_id: Option<String> }
impl UpdateState {
    pub fn load(app_data: &Path) -> Self; // corrupt/missing -> default empty; valid schema 1
    pub fn save(&self, app_data: &Path) -> io::Result<()>; // atomic temp+persist+sync in app_data
    pub fn apply_check(&mut self, outcome: &CheckOutcome, installed_app: &Version, engine: &ActiveEngineStatus);
    pub fn dismiss(&mut self, component: UpdateComponent, key: &str);
    pub fn banners(&self, availability: &Availability) -> Banners;
    pub fn take_pending_notifications(&mut self, availability: &Availability) -> Option<PendingNotification>;
    pub fn next_check_delay(&self, automatic: bool, now_unix: u64) -> Option<Duration>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum UpdateComponent { App, Engine }
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct Banners { pub app: bool, pub engine: bool }
#[derive(Clone, Debug, PartialEq, Eq)] pub struct PendingNotification { pub app_version: Option<String>, pub engine_version: Option<String> }
#[derive(Clone, Debug)] pub struct StoredCheckOutcome { pub etag: Option<String>, pub latest: Option<StoredLatest>,
    pub failed_message: Option<String> }
pub enum CheckOutcome { NotModified { at_unix: u64 }, Updated { at_unix: u64, etag: Option<String>,
    latest: Option<StoredLatest> }, Failed { at_unix: u64, message: String } }
pub fn run_check(client: &ReleaseClient, state: &UpdateState, installed_app: &Version, now_unix: u64) -> CheckOutcome;
// crates/update/src/availability.rs
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppAvailability { None, CheckOnly { version: String, release_url: String },
    Available { version: String, release_url: String, package: AppRelease } }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineAvailability { None, Unavailable, External, Available { target: EngineRelease, release_url: String } }
#[derive(Clone, Debug, PartialEq, Eq)] pub struct Availability { pub app: AppAvailability, pub engine: EngineAvailability }
impl Availability { pub fn app_version(&self) -> Option<&str>; pub fn engine_target(&self) -> Option<&EngineRelease>; }
pub fn compute_availability(latest: Option<&StoredLatest>, installed_app: &Version, engine: &ActiveEngineStatus) -> Availability;
```
- State file `<app-data>/update-state.json` schema 1; missing/corrupt/unsupported schema loads empty without touching user work; save creates/updates atomically and fsyncs. `apply_check`: `NotModified` updates `last_checked_unix`, `last_result = Ok`, keeps latest/etag; `Updated` stores etag, last check Ok, replaces `latest`; if latest version changed, clears `dismissed_app_version`, `notified_app_version`, `dismissed_engine_id`, `notified_engine_id` where the key/identity changed (a newer version or different engine_id clears matching markers); `Failed` records bounded `message` (`UpdateError::user_message`, <=160 chars, no paths/transcripts), updates last_checked, preserves existing `latest`/availability/etag. `run_check`: fetch latest with stored etag; `NotModified`; if release not newer than installed app → `Updated { latest: None }` (clear old latest) and store etag; if newer, fetch manifest: `Ok(Some(manifest))` → latest with manifest; `Ok(None)` or manifest error → legacy `StoredLatest { manifest: None }` check-only (non-fatal); network/status/malformed latest errors → `Failed`. `run_check` never downloads archives.
- `compute_availability`: latest version must be `>= installed_app` (SemVer); app is `None` if not newer, `Available` with manifest package if newer and manifest present, `CheckOnly` if newer and manifest absent. Engine: `Unavailable` for no manifest; `External` when active source External; for Bundled/Managed only when manifest engine entry for current platform exists, release version `>= installed_app`, `min_app_version <= installed_app`, active identity is `Some`, and active `engine_id != manifest entry.engine_id`; otherwise `None` (up to date) or `Unavailable` if active identity cannot be read; `Available` target is manifest engine entry even when release version equals installed app (after app update). `take_pending_notifications`: app version available (Available or CheckOnly) if `notified_app_version != version`; engine if `EngineAvailability::Available` and `notified_engine_id != engine_id`; marks markers; returns both Some for combined notification; second call returns None; turning notification pref off does not call this and leaves markers? The caller calls it on discovery regardless so handles once; document tests. `banners`: app visible if app availability not None and `dismissed_app_version != app version`; engine visible if Available and `dismissed_engine_id != engine_id`. `dismiss(component, key)` sets marker; saved by caller. `next_check_delay(auto, now)`: None if auto false; `None`/0 last → `Some(Duration::ZERO)`; else `last + 86400 - now` if future; when clock moves backwards, `now < last` still returns >24h (not due). Startup uses `STARTUP_CHECK_DELAY_SECS` separately.

- [ ] **Step 1: Write the failing test**

Create `crates/update/tests/state.rs`:
```rust
#[test]
fn state_persists_atomically_and_clears_dismissal_and_notification_only_for_new_identity() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = UpdateState::default();
    let latest = stored_latest_with_manifest("0.52.0", "engine-a");
    let engine = bundled_engine_status();
    let outcome = CheckOutcome::Updated { at_unix: 1000, etag: Some("\"e1\"".into()), latest: Some(latest.clone()) };
    state.apply_check(&outcome, &Version::new(0, 51, 0), &engine);
    state.save(dir.path()).unwrap();
    let mut reopened = UpdateState::load(dir.path());
    assert_eq!(reopened.latest.as_ref().unwrap().version, "0.52.0");
    let avail = compute_availability(reopened.latest.as_ref(), &Version::new(0, 51, 0), &engine);
    let notice = reopened.take_pending_notifications(&avail).unwrap();
    assert_eq!(notice.app_version.as_deref(), Some("0.52.0"));
    assert_eq!(notice.engine_version.as_deref(), Some("CrispASR 2.0"));
    assert!(reopened.take_pending_notifications(&avail).is_none());
    reopened.dismiss(UpdateComponent::App, "0.52.0");
    reopened.dismiss(UpdateComponent::Engine, "engine-b");
    assert!(!reopened.banners(&avail).app && !reopened.banners(&avail).engine);
    reopened.apply_check(&CheckOutcome::Updated { at_unix: 2000, etag: None,
        latest: Some(stored_latest_with_manifest("0.53.0", "engine-b")) }, &Version::new(0, 51, 0), &engine);
    assert!(reopened.dismissed_app_version.is_none() && reopened.dismissed_engine_id.is_none());
    assert!(reopened.notified_app_version.is_none() && reopened.notified_engine_id.is_none());
}

#[test]
fn schedule_enforces_24_hours_even_after_clock_rollback_and_manual_is_outside_it() {
    let state = UpdateState { last_checked_unix: Some(1_000_000), ..Default::default() };
    assert!(state.next_check_delay(false, 1_000_100).is_none());
    assert_eq!(state.next_check_delay(true, 1_000_100), Some(Duration::from_secs(86_300)));
    assert_eq!(state.next_check_delay(true, 1_000_000 + CHECK_INTERVAL_SECS), Some(Duration::ZERO));
    assert!(state.next_check_delay(true, 999_000).unwrap() > Duration::from_secs(CHECK_INTERVAL_SECS));
}
```
Add tests: corrupt/missing/unsupported schema loads empty; `Failed` preserves latest/etag and bounded message; `NotModified` updates time/result; legacy release check-only app and engine unavailable; external engine availability `External`; managed engine active with target same engine_id → `None`, different → `Available`; min_app_version greater than installed → `Unavailable`; release older than installed → `None`; engine target remains available after installed app equals release version; identity `None` → `Unavailable`; combined vs single notifications; dismissal per engine id/version; `run_check` with local fixture client (304, newer manifest, legacy release, non-newer ignore, malformed manifest -> check-only, network fail); state save atomic no temp leftovers.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test state`
Expected: FAIL with missing state/availability.

- [ ] **Step 3: Implement state, availability and schedule**

Implement serde defaults/schema validation, atomic save via `tempfile::NamedTempFile::new_in(app_data)` + `persist`, availability rules and `run_check`; update `lib.rs` exports. Tests construct fixture `ActiveEngineStatus` directly (Task 2 type) and local HTTP fixture from Task 6 support.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test state`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/update/src/state.rs crates/update/src/availability.rs crates/update/src/lib.rs crates/update/tests/state.rs
git commit -m "feat(update): persist update state and compute per-component availability"
```

---
### Task 8: Managed engine store activation, engine switch gate and staged engine probe

**Files:**
- Modify: `crates/local-asr/src/engine.rs`, `crates/local-asr/src/lib.rs` (`AsrError::Busy`), `crates/local-asr/src/resident.rs`, `crates/local-asr/src/speaker_stream.rs`
- Test: `crates/local-asr/tests/engine_activation.rs`, existing `crates/local-asr/src/tests.rs` or new probe unit tests

**Interfaces:**
- Consumes: Task 1 `EngineIdentity`, `ActiveEnginePointer`, `verify_inventory`, `manifest_digest`, `engine_id_root`; Task 2 resolver/status and `CrispAsr`/`SpeakerStream`/resident paths.
- Produces:
```rust
// crates/local-asr/src/engine.rs
pub struct ManagedEngines { /* root = <app-data>/engines */ }
impl ManagedEngines {
    pub fn new(app_data: &Path) -> Self;
    pub fn at(engines_root: &Path) -> Self;
    pub fn root(&self) -> &Path;
    pub fn active_pointer(&self) -> Result<ActiveEnginePointer, EngineError>;
    pub fn active(&self) -> Option<ResolvedManagedEngine>;
    pub fn install(&self, staged_root: &Path, identity: &EngineIdentity) -> Result<ActiveEnginePointer, EngineError>;
    pub fn use_bundled(&self) -> Result<(), EngineError>;
    pub fn cleanup_unreferenced(&self, referenced: &std::collections::BTreeSet<PathBuf>) -> Result<(), EngineError>;
}
pub struct ResolvedManagedEngine { pub pointer: ActiveEnginePointer, pub identity: EngineIdentity, pub root: PathBuf }
pub fn begin_engine_switch() -> Result<EngineSwitchGuard, EngineError>;
pub struct EngineSwitchGuard { /* holds exclusive engine-use gate; Drop releases it */ }
impl EngineSwitchGuard {
    pub fn stop_resident(&mut self) -> Result<(), EngineError>;
    pub fn activate(&mut self, store: &ManagedEngines, staged_root: &Path, identity: &EngineIdentity) -> Result<ActiveEnginePointer, EngineError>;
    pub fn use_bundled(&mut self, store: &ManagedEngines) -> Result<(), EngineError>;
}
pub fn probe_engine_executable(executable: &Path, model: Option<&Path>, cancellation: &Cancellation) -> Result<String, AsrError>;
// crates/local-asr/src/lib.rs
pub enum AsrError { /* existing variants */ Busy(&'static str) }
```
- `EngineSwitchGuard` gate integration: add `AsrError::Busy` and `Display` handling; a process-wide `RwLock<()>`; normal engine starts (`CrispAsr::new_with_cancellation`, resident worker spawn, `SpeakerStream::open`) take a short/read guard and return `AsrError::Busy("The CrispASR engine is being updated.")` (or an io error with the same message for `SpeakerStream::open`) if a switch write guard is held; `begin_engine_switch()` acquires the write guard (or returns `EngineError::Busy` if already held), preventing all new engine use until `EngineSwitchGuard` drops. `stop_resident()` calls a checked resident stop that interrupts/reaps the resident worker through the existing `OwnedChild` control, takes the session, verifies the child is reaped and returns `EngineError::ResidentBusy`/`Io` on failure; it does not permanently disable `Admission` or lose the selected model. `probe_engine_executable` runs `--version` with a 10 s bound and, when `model` is `Some(existing file)`, the existing bounded `--dry-run-resolve` compatibility probe with 15 s bound; returns `normalize_version` of stdout (version probe) and rejects nonzero, timeout, cancellation or empty/invalid output with `AsrError` (`Busy` if gate active). It never uses a shell and never loads model weights into memory.
- `ManagedEngines::install`: require `staged_root` canonical path inside `store.root()`, regular directory without symlinked components; `read_identity(staged_root)` equals supplied identity and `verify_inventory` passes; target `<root>/<engine_id>` safe component; if target exists verify identity+inventory matches and reuse it, otherwise reject differing target (`TargetExists`, never overwrite/delete); rename staged root to target (same volume), fsync; atomically write `active.json` (`temp` in root, write/sync, `persist`) with `previous_directory` set to the prior active directory when different; on pointer failure old pointer remains and old engine stays active (new target left for cleanup, never active); directory sync. `use_bundled`: if pointer exists and is a regular non-link file, remove it and sync directory (never follow links, never touch engine directories). `cleanup_unreferenced`: inspect only direct subdirectories whose name is a safe component and whose `engine.json` identity matches directory name; preserve active directory, `previous_directory`, any directory whose canonical path is an ancestor of a referenced path in `referenced`, and unknown/non-matching/staging entries; remove only updater-owned verified managed directories with canonical containment checks and never root.

- [ ] **Step 1: Write the failing test**

Create `crates/local-asr/tests/engine_activation.rs`:
```rust
#[test]
fn install_swaps_pointer_atomically_retains_previous_and_cleans_only_unreferenced_engines() {
    let dir = tempfile::tempdir().unwrap();
    let store = ManagedEngines::new(dir.path());
    let a = staged_engine(&store, "engine-a");
    let p1 = store.install(&a.root, &a.identity).unwrap();
    assert_eq!(p1.previous_directory, None);
    let b = staged_engine(&store, "engine-b");
    let p2 = store.install(&b.root, &b.identity).unwrap();
    assert_eq!(p2.previous_directory.as_deref(), Some("engine-a"));
    assert!(store.root().join("engine-a/engine.json").is_file());
    let c = staged_engine(&store, "engine-c");
    store.install(&c.root, &c.identity).unwrap();
    let mut referenced = BTreeSet::new(); referenced.insert(store.root().join("engine-a/crispasr/crispasr").to_path_buf());
    store.cleanup_unreferenced(&referenced).unwrap();
    assert!(store.root().join("engine-a").is_dir()); // referenced by old job
    assert!(store.root().join("engine-b").is_dir()); // previous rollback copy
    assert!(store.root().join("engine-c").is_dir()); // active remains
}

#[test]
fn engine_switch_blocks_new_use_and_busy_or_unreaped_resident_aborts_without_pointer_change() {
    let mut guard = begin_engine_switch().unwrap();
    let blocked = SpeakerStream::open(&fixture.worker, &fixture.model, Cancellation::default()).unwrap_err();
    assert!(blocked.to_string().contains("being updated"), "{blocked}");
    // A fake resident child fixture holding its lock: stop_resident returns an error and pointer remains old.
    // After the fixture exits, stop_resident succeeds; activate publishes the new pointer; drop releases gate.
}
```
Add tests (serialize gate tests with a local mutex): pointer write failure leaves old active pointer/engine (inject failure through a test hook or read-only pointer parent), symlink/redirect pointer or engine dir refused, root/escape paths refused, `use_bundled` removes only pointer and leaves directories, `TargetExists` with different identity refuses without overwriting, `cleanup_unreferenced` keeps unknown/staging dirs and refuses linked dirs, gate rejects `CrispAsr::new_with_cancellation`/resident spawn/speaker spawn while held and accepts after drop, `probe_engine_executable` using a `rustc`-compiled fixture executable for normalized version, non-zero exit, timeout, cancellation and dry-run model invocation. Native Windows locked worker test uses the existing supervised fixture pattern.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/local-asr/Cargo.toml --test engine_activation`
Expected: FAIL with missing managed store/gate/probe.

- [ ] **Step 3: Implement store, gate, checked resident stop and probe**

Implement in `crates/local-asr/src/engine.rs`; add `resident::stop_for_switch()` (checked interrupt/reap without permanent shutdown, re-exported through guard), `AsrError::Busy` display/error handling including exhaustive matches in desktop/app, gate checks in `lib.rs` `CrispAsr::new_with_cancellation`, `speaker_stream.rs` `SpeakerStream::open`, and resident worker spawn; `probe_engine_executable` reuses existing bounded command/watchdog helpers. Do not follow symlinks while installing/cleaning; fsync temp pointer and directory where supported.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/local-asr/Cargo.toml --test engine_activation`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/local-asr/src crates/local-asr/tests/engine_activation.rs
git commit -m "feat(local-asr): gate engine switches and install managed engines"
```

---

### Task 9: Service update readiness, engine activation and engine status

**Files:**
- Modify: `crates/app/src/service.rs`
- Modify: `crates/desktop/src/main.rs` only if engine diagnostic glue needs service fields
- Test: `crates/app/src/service/update_tests.rs` (add `#[cfg(test)] mod update_tests;`), `crates/app/src/service/shutdown_tests.rs` additions

**Interfaces:**
- Consumes: Task 2 active status/executable; Task 5 `run_engine_migrations`, `MigrationNotice`, `ENGINE_MIGRATIONS`, `MigrationError`; Task 8 `ManagedEngines`, `begin_engine_switch`, `EngineSwitchGuard`, `probe_engine_executable`; existing service fields/request loop/shutdown.
- Produces (public in `utterlane_controller::service`):
```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateBusyReason { Recording, Finalization, Speaker, Import }
impl UpdateBusyReason { pub fn message(self) -> &'static str; }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateReadiness { pub busy: bool, pub reason: Option<UpdateBusyReason> }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineSummary { pub status: local_asr::engine::ActiveEngineStatus }
impl EngineSummary {
    pub fn active(explicit_engine: Option<&Path>) -> Self;
    pub fn source(&self) -> &local_asr::engine::EngineSource;
    pub fn version(&self) -> Option<&str>;
    pub fn engine_id(&self) -> Option<&str>;
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineOperationError { Busy(UpdateBusyReason), Failed(String) }
// Request additions
Request::InstallEngine { request_id: u64, staged_root: PathBuf, identity: local_asr::engine::EngineIdentity,
    migrations: Vec<utterlane_desktop::migration::MigrationNotice> }
Request::UseBundledEngine { request_id: u64 }
// Update additions
Update::UpdateReadiness(UpdateReadiness)
Update::EngineSummary(EngineSummary)
Update::EngineInstallFinished { request_id: u64, result: Result<EngineSummary, EngineOperationError> }
```
- `service::run` calls `local_asr::engine::configure_managed_root(Some(&data.root.join("engines")))` before `service.startup()`; App::boot also configures after resolving root before Preferences load. `Service` tracks `reported_readiness: Option<UpdateReadiness>`; `update_readiness()` maps active state in priority order: `Recording` when `capture.is_some() || releasing_input || stop_tail.is_some()`; `Finalization` when `finalizing != 0 || !saved_audio_drains.is_empty() || !archiving.is_empty() || !releasing.is_empty() || !release_keys.is_empty()`; `Speaker` when `label_worker.is_some() || !label_queue.is_empty() || !job_speakers.is_empty() || !speakers_running.is_empty()`; `Import` when `importing.is_some() || !running.is_empty() || !waiting.is_empty() || !import_runs.is_empty() || pending import selection nonempty`; otherwise idle. A `sync_update_readiness()` called after startup, each handled request and each tick sends `Update::UpdateReadiness` only on change. `EngineSummary::active` wraps `local_asr::engine::active_engine_status(explicit_engine)`; `source/version/engine_id` read from that status/identity.
- `InstallEngine`: verify `staged_root` is under canonical `<root>/engines` and not symlink; read identity from staged root and require equals supplied identity + `verify_inventory` (errors -> `Failed` without touching engine); recheck `update_readiness()`: busy -> `Err(Busy(reason))` no mutations/staging retained for caller cleanup; acquire `begin_engine_switch()` -> `stop_resident()` (failure -> `Failed`, old engine active); run `run_engine_migrations(self.root(), &identity.version, &migrations, utc_timestamp(), &ENGINE_MIGRATIONS)` (failure -> `Failed`, old pointer/engine active, data restored by coordinator); `guard.activate(&store, &staged_root, &identity)` (failure -> `Failed`, old pointer/engine active); drop guard; republish `local_asr::resident::select(...)` selection, publish `Update::EngineSummary(EngineSummary::active(self.settings.engine.as_deref()))`, send `EngineInstallFinished Ok(summary)`. Never touch `settings.engine` (external remains authoritative). On failure do not delete caller's staging directory; caller owns cleanup.
- `UseBundledEngine`: recheck readiness; if `settings.engine.is_some()` or active source is not `Managed`, return `Err(Failed("An external engine is selected in Engine settings."))` / already-bundled failure without touching pointer; else compute protected managed roots = engine roots referenced by all job manifests from `self.jobs` (`JobStore::list/scan` selection.executable ancestors under `<root>/engines`) plus current active managed root (retain last active copy); acquire guard, `stop_resident`, `guard.use_bundled(&store)`, `cleanup_unreferenced(&referenced)` best-effort (cleanup failure reported as a notice after the bundled engine is active, without undoing the switch), drop guard, restart resident selection, publish EngineSummary + finished Ok. Old managed dirs referenced by pending jobs remain; settings.engine stays None. On startup and after external/bundled engine setting changes (`publish_options`/`configure_speech` save) publish fresh `EngineSummary` so Preferences/Settings Updates show active source/version. `Update::EngineInstallFinished`/`UseBundledEngine` require the service request channel to send result even if `helper` work later fails; run synchronously in handler (idle, short switch) while UI stays nonblocking. Use `utterlane_desktop::migration::timestamp_now()` from Task 5 for the engine migration timestamp.
- Tests: synthesize active work via existing fixtures/private fields in child test module and assert each `UpdateBusyReason` and `InstallEngine`/`UseBundledEngine` return `Busy` without stopping resident or changing pointer; supervised fake resident child (compile fixture similar `shutdown_engine_fixture.rs`) proves busy child aborts activation with old pointer active and repeated activation after child exits succeeds with pointer swap and new engine executable selected; engine migration failure aborts activation, restores fixture migration file bytes and keeps old pointer; since `ENGINE_MIGRATIONS` is empty in production, pass a declared migration id in the `InstallEngine` request to exercise the `UnknownMigration` failure path and assert the old pointer remains active, staging remains for caller cleanup and data is untouched. Job path retention: create pending job manifest/fixture referencing previous managed engine path, switch engine, assert job manifest executable retained and `is_packaged_or_managed_executable` true and cleanup protects it; external settings precedence test: `settings.engine = Some(external)` and managed pointer exists -> `UseBundledEngine` fails "External engine..." and pointer file untouched, `EngineSummary` source External; `InstallEngine` with an external engine selected activates the managed pointer but the active summary remains External and settings are not changed.

- [ ] **Step 1: Write the failing test**

Create `crates/app/src/service/update_tests.rs` and add module declaration; use existing fixture helpers from `shutdown_tests` where possible (make helpers `pub(crate)`). Test skeleton:
```rust
#[test]
fn busy_work_blocks_engine_activation_with_concrete_reason_and_leaves_old_pointer() {
    let (mut service, _rx, _tx) = update_fixture(); // temp root + service in test mode
    let old = write_managed_engine(&service, "engine-old", true);
    let staged = write_staged_engine(&service, "engine-new");
    service.capture = Some(/* existing synthetic capture fixture */); // or set readiness via synthetic capture
    service.handle(Request::InstallEngine { request_id: 7, staged_root: staged.root.clone(), identity: staged.identity.clone(), migrations: vec![] }).unwrap();
    assert!(matches!(received_engine_install(), Update::EngineInstallFinished { request_id: 7, result: Err(EngineOperationError::Busy(UpdateBusyReason::Recording)) }));
    assert_eq!(active_pointer_directory(&service), Some(old.id.clone()));
}
```
Add readiness mapping test for Recording/Finalization/Speaker/Import -> message and idle; sync sends only on change; engine install success/replace summary/retains previous; UseBundled removes pointer/keeps referenced job engine; external precedence/refusal; unknown declared migration aborts pointer change; staging outside engines/redirected rejected; supervised child reaping test in `shutdown_tests.rs` / update tests.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/app/headless/Cargo.toml --lib update_tests -- --test-threads=1`
Expected: FAIL to compile with missing service types/requests/updates.

- [ ] **Step 3: Implement service readiness and handlers**

Add types/requests/updates, configure managed root in `service::run` and startup, readiness sync in request loop/tick, handlers with engine guard/resident stop/migrations/store activation and summary publication; update preferences `observe(&Update::EngineSummary)`/`Update::UpdateReadiness` storage fields in `Preferences` (add `engine_summary`, `readiness`). Ensure `UpdateReadiness` is published before any engine activation request response ordering tests. No blocking waits on capture/transcription threads beyond existing quiescence policy.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/app/headless/Cargo.toml --lib update_tests -- --test-threads=1`
Expected: PASS (`shutdown_tests` engine addition also run separately as CI does).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src crates/iced-app/src/preferences
git commit -m "feat(app): coordinate update readiness and managed engine activation"
```

---

### Task 10: Engine update staging, verification and bounded probe orchestration

**Files:**
- Create: `crates/update/src/engine_update.rs`
- Modify: `crates/update/src/lib.rs`
- Test: `crates/update/src/engine_update.rs` unit tests and `crates/update/tests/engine_update.rs` with local HTTP fixture

**Interfaces:**
- Consumes: Task 3 `UpdateManifest`, `EngineRelease`, `EngineIdentity`, `DataMigration`, `validate_data_migrations`; Task 4 `Extractor`, `verify_engine_payload`; Task 6 `ReleaseClient::download_verified`, `ReleaseDownload`; Task 7 `Availability`; Task 8 `local_asr::probe_engine_executable`; `local_asr::engine::current_platform`.
- Produces:
```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateProgress { Downloading { bytes: u64, total: u64 }, Verifying, Extracting, VerifyingPayload, Probing, Ready }
pub struct EngineUpdateContext { pub app_data: PathBuf, pub installed_app_version: semver::Version,
    pub platform: String, pub manifest: UpdateManifest, pub model: Option<PathBuf> }
pub trait EngineProber: Send + Sync { fn probe(&self, executable: &Path, model: Option<&Path>) -> Result<String, UpdateError>; }
pub struct LocalEngineProber;
impl EngineProber for LocalEngineProber { /* calls local_asr::probe_engine_executable, maps AsrError to bounded Verification error */ }
pub struct StagedEngine { pub identity: EngineIdentity, pub root: PathBuf, /* owns TempDir parent */ }
pub fn stage_engine_update(client: &ReleaseClient, context: &EngineUpdateContext,
    progress: &mut dyn FnMut(UpdateProgress), cancel: &CancelToken) -> Result<StagedEngine, UpdateError>;
pub(crate) fn stage_engine_update_with(client: &ReleaseClient, context: &EngineUpdateContext,
    prober: &dyn EngineProber, progress: &mut dyn FnMut(UpdateProgress), cancel: &CancelToken) -> Result<StagedEngine, UpdateError>;
```
- `stage_engine_update` looks up `manifest.engines[platform]`; rejects missing/mismatched format, `min_app_version > installed_app_version` (`Ineligible`/`Invalid`), invalid data migrations; builds `ReleaseDownload` via canonical URL from `manifest.tag` + entry `asset`/`bytes`/`sha256`; validates `engine_id == derive_engine_id(...)`; creates private download dir under `<app-data>/updates/engine-<engine_id>/<unique>/`; downloads/verifies exact bytes+SHA-256; creates `tempfile::Builder::new().prefix(".staging-").tempdir_in(app_data.join("engines"))`; extracts with `Extractor::extract_engine`; reads `engine.json` from extracted engine root; requires identity fields exactly equal manifest entry (engine_id, version, revisions, platform, min_app_version) and `verify_engine_payload`/inventory pass (no extra files/weights); calls prober on extracted baseline/selected engine executable with `context.model` only when that configured file exists; requires normalized returned version equals `identity.version`; returns `StagedEngine` keeping the staging `TempDir` alive (service moves `root` out; dropping removes only the empty staging parent) and removes its download dir on success/failure; on any failure/cancel drop removes only own download/staging dirs and leaves `<app-data>/engines` entries/pointer untouched. Never touches package engine/install.
- Tests: local HTTP fixture serving update manifest and engine archive (zip on windows, tar.gz on unix) with fake engine files and `engine.json`; `LocalEngineProber` exercised with a `rustc`-compiled fixture executable; internal unit tests call `stage_engine_update_with` with a `FakeProber` for success/wrong-version/error; progress sequence contains Downloading→Verifying→Extracting→VerifyingPayload→Probing→Ready; min_app_version too high rejected before download cleanup; missing/wrong hash/size; manifest identity mismatch; wrong platform; `.gguf` inside archive; cancel before download/mid-download/mid-extract removes only own dirs; staging root is under `<app-data>/engines` with private hidden name; success leaves only staging dir until drop; drop removes staging parent; probe not called with absent model, called with existing configured model; error messages bounded and contain no paths/transcript text.

- [ ] **Step 1: Write the failing test**

Create `crates/update/tests/engine_update.rs` with:
```rust
#[test]
fn engine_stage_downloads_verifies_extracts_probes_and_cleans_partial_dirs() {
    let server = fixture_release_server("0.51.0", "windows-x64"); // local HTTP repo manifest + archive
    let root = tempfile::tempdir().unwrap();
    let client = fixture_client(&server, "0.51.0");
    let context = fixture_engine_context(root.path(), &server.manifest, "0.51.0");
    let staged = stage_engine_update(&client, &context, &mut |_| {}, &CancelToken::new()).unwrap();
    assert_eq!(staged.identity.engine_id, context.manifest.engines["windows-x64"].engine_id);
    assert!(staged.root.starts_with(root.path().join("engines")));
    assert!(!root.path().join("engines/active.json").exists());
    let parent = staged.root.parent().unwrap().to_owned();
    drop(staged);
    assert!(!parent.exists());
    assert!(no_download_leftovers(root.path()));
}
```
Add all failure/cancel/progress cases above using the public local-fixture path for integration tests and `stage_engine_update_with` with a fake prober in `src/engine_update.rs` unit tests, reusing `Extractor` fixtures; ensure local HTTP fixture is reused and no live network.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test engine_update`
Expected: FAIL with missing staging API.

- [ ] **Step 3: Implement engine staging**

Implement `engine_update.rs`, add `LocalEngineProber`; add helpers to `model.rs` for canonical download URL; update exports. Use `Extractor` limits and progress callback; preserve own TempDir semantics carefully so `stage_engine_update_with` cleans only caller-owned directories.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test engine_update`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/update/src/engine_update.rs crates/update/src/lib.rs crates/update/tests/engine_update.rs
git commit -m "feat(update): stage and verify engine-only update archives"
```

---

### Task 11: Application installation detection and `AppUpdateBackend` selection with fake installer backend

**Files:**
- Create: `crates/update/src/backend.rs`
- Modify: `crates/update/src/lib.rs`
- Test: unit tests in `crates/update/src/backend.rs` and `crates/update/tests/installation.rs`

**Interfaces:**
- Consumes: Task 3 `AppRelease`, `InstallerArtifact`, `DataMigration`, `UpdateManifest`, `UpdateError`, `BackendFallback`; Task 6 `ReleaseClient`; Task 7 `Availability`; Task 9 not needed (backend context keeps current exe/args supplied by app).
- Produces:
```rust
#[derive(Clone, Debug)]
pub struct AppUpdateContext { pub app_data: PathBuf, pub current_exe: PathBuf, pub launch_args: Vec<OsString>,
    pub parent_pid: u32, pub installed_version: semver::Version, pub target_version: semver::Version,
    pub platform: String, pub release_url: String, pub manifest: UpdateManifest }
impl AppUpdateContext { pub fn package(&self) -> Result<&AppRelease, UpdateError>; }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallationKind { Portable, Development, Unknown }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedInstallation { pub kind: InstallationKind, pub install_root: Option<PathBuf>,
    pub executable_rel: Option<PathBuf>, pub helper: Option<PathBuf>, pub package_manifest: Option<PathBuf> }
pub fn detect_installation(current_exe: &Path, platform: &str) -> DetectedInstallation;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackendEligibility { Eligible, Fallback(BackendFallback) }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppUpdateProgress { Downloading { bytes: u64, total: u64 }, Verifying, Extracting, VerifyingPayload, Ready }
#[derive(Clone, Debug)]
pub struct PreparedAppUpdate { /* private backend-specific data; Debug */ }
impl PreparedAppUpdate { pub fn backend(&self) -> &str; pub fn from_version(&self) -> &str; pub fn to_version(&self) -> &str; }
pub trait AppUpdateBackend: Send + Sync {
    fn id(&self) -> &'static str;
    fn eligibility(&self, context: &AppUpdateContext, installation: &DetectedInstallation) -> BackendEligibility;
    fn prepare(&self, context: &AppUpdateContext, installation: &DetectedInstallation, client: &ReleaseClient,
        progress: &mut dyn FnMut(AppUpdateProgress), cancel: &CancelToken) -> Result<PreparedAppUpdate, UpdateError>;
    fn activate(&self, prepared: &PreparedAppUpdate, context: &AppUpdateContext) -> Result<(), UpdateError>;
}
pub enum BackendChoice<'a> { Backend(&'a dyn AppUpdateBackend), Fallback(BackendFallback) }
pub fn select_app_backend<'a>(portable: &'a dyn AppUpdateBackend, installers: &'a [Box<dyn AppUpdateBackend>],
    installation: &DetectedInstallation, context: &AppUpdateContext) -> BackendChoice<'a>;
```
- `detect_installation` recognizes only packaged layouts: Windows/Linux executable named `utterlane.exe`/`utterlane` in its install folder with regular `manifest.json`, `engine.json`, and helper `utterlane-updater(.exe)`; macOS executable path `.../Utterlane.app/Contents/MacOS/utterlane`, install root is parent of `Utterlane.app`, helper inside `Utterlane.app/Contents/MacOS/utterlane-updater`, manifest at install-root `manifest.json`; reject redirected/symlink components (`canonicalize` containment checks); paths under `target/debug`/`target/release` or without manifest are `Development`/`Unknown`; never accept a manifest outside the install root. `select_app_backend`: if package manifest has `installer: Some(artifact)`, find registered installer backend whose `id() == artifact.backend` and whose eligibility returns `Eligible`; if none eligible/found, try portable backend eligibility; if portable eligible return it, else return `Fallback` preserving `UnsupportedInstaller` when an installer artifact was required; without installer metadata, return portable if eligible else its fallback reason. Every backend's `activate` contract requires persisting the package's declared `data_migrations` through `write_pending_migrations` (introduced in Task 12) before launching its helper/installer, so installer-backed and portable updates produce identical migration disclosures, backups and rollback behavior. `PreparedAppUpdate` is opaque to UI; later Task 12/13 construct portable/app test variants inside crate; provide `#[cfg(test)]` constructors for fake installer test. Fake installer backend test type lives in unit tests only and proves selector invokes its `prepare`/`activate` with the declared artifact and migrations without touching portable helper paths; no NSIS/WiX/MSI/toolchain code is added.

- [ ] **Step 1: Write the failing test**

Create `crates/update/tests/installation.rs`:
```rust
#[test]
fn portable_layout_detection_handles_windows_linux_and_macos_shapes_and_rejects_development_builds() {
    // temp fixture layouts for windows-x64, linux-x64, macos-arm64/macos-x64
    assert_eq!(detect_installation(&windows_exe, "windows-x64").kind, InstallationKind::Portable);
    assert_eq!(detect_installation(&linux_exe, "linux-x64").kind, InstallationKind::Portable);
    let mac = detect_installation(&mac_exe, "macos-arm64");
    assert_eq!(mac.kind, InstallationKind::Portable);
    assert!(mac.install_root.unwrap().join("Utterlane.app").is_dir());
    assert_eq!(detect_installation(&dev_exe, "windows-x64").kind, InstallationKind::Development);
    assert_eq!(detect_installation(&stray_exe, "linux-x64").kind, InstallationKind::Unknown);
}
```
Unit tests in `backend.rs`: fake installer backend selected when metadata declares its backend and eligibility Eligible; called with context and records prepare/activate; missing registered backend tries portable, then fallback; portable selected for package without installer metadata; development/unwritable/missing helper returns expected fallback; fake installer backend eligibility `Fallback` falls through; symlinked install path rejected; install root escape rejected; context.package errors on unknown platform.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test installation`
Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --lib backend::tests`
Expected: FAIL to compile with missing backend/installation types.

- [ ] **Step 3: Implement detection, backend contract and selection**

Implement path-layout detection without following links, `PreparedAppUpdate` opaque representation, trait and selector; implement test-only fake installer backend tests. Add unit tests for installer backend selection/flows.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test installation`
Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --lib backend::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/update/src/backend.rs crates/update/src/lib.rs crates/update/tests/installation.rs
git commit -m "feat(update): add app-update backend boundary and installation detection"
```

---

### Task 12: Portable app-update backend staging, verification and pending migration declaration

**Files:**
- Create: `crates/update/src/portable.rs`
- Modify: `crates/update/src/backend.rs`, `crates/update/src/archive.rs` (add archive inspection/free-space hook), `crates/update/src/lib.rs`
- Test: unit tests in `crates/update/src/portable.rs` and `crates/update/tests/portable.rs`

**Interfaces:**
- Consumes: Task 4 `Extractor`/`ensure_free_space`/archive verify; Task 6 `ReleaseClient::download_verified`; Task 11 `AppUpdateBackend`, `PreparedAppUpdate`, `DetectedInstallation`, `AppUpdateContext`, `AppUpdateProgress`; Task 3 `DataMigration`, `validate_data_migrations`; `tempfile`.
- Produces:
```rust
// crates/update/src/portable.rs
pub trait StorageProbe: Send + Sync { fn writable_dir(&self, dir: &Path) -> bool; fn free_bytes(&self, dir: &Path) -> io::Result<u64>; fn same_volume(&self, a: &Path, b: &Path) -> bool; }
pub struct SystemStorageProbe;
pub trait ProcessSpawner: Send + Sync { fn spawn_detached(&self, program: &Path, args: &[OsString], cwd: Option<&Path>) -> io::Result<()>; }
pub struct SystemSpawner;
pub struct PortableBackend { /* storage: Arc<dyn StorageProbe>, spawner: Arc<dyn ProcessSpawner> */ }
impl PortableBackend {
    pub fn system() -> Self;
    pub fn with(storage: Arc<dyn StorageProbe>, spawner: Arc<dyn ProcessSpawner>) -> Self;
}
impl AppUpdateBackend for PortableBackend { /* id "portable"; eligibility/prepare in this task; activate in Task 13 */ }
pub fn pending_migrations_path(app_data: &Path) -> PathBuf; // <app-data>/updates/pending-migrations.json
pub fn write_pending_migrations(app_data: &Path, from_version: &str, to_version: &str,
    app: &[DataMigration], engine: &[DataMigration]) -> Result<(), UpdateError>; // atomic, validates data migrations
// crates/update/src/archive.rs addition
pub struct AppArchivePlan { pub expanded_bytes: u64, pub archive_bytes: u64, pub entry_count: usize }
impl Extractor { pub fn inspect_app(&self, archive: &Path, format: ArchiveFormat, platform: &str, version: &str) -> Result<AppArchivePlan, UpdateError>; }
```
- `PortableBackend::eligibility`: requires `installation.kind == Portable` with install_root/executable_rel/helper/package_manifest present, helper is regular non-link file, package manifest readable valid JSON; `storage.writable_dir(install_root.parent())` false → `Fallback(ReadOnlyInstall)`; `storage.same_volume(install_root, install_root.parent())` false → `Fallback(UnsupportedLayout)`. No download or file creation on eligibility except storage probe's own temporary write/remove probe.
- `prepare`: verify package entry for platform/format; create private download dir under `<app-data>/updates/<target_version>/<unique>/`; download with `client.download_verified` exact size/SHA-256 (progress Downloading/Verifying); create private sibling staging tempdir under `install_root.parent()` prefix `.utterlane-stage-` (same volume as install root, verified via `storage.same_volume`); call `Extractor::inspect_app` on downloaded archive, check `storage.free_bytes(install_parent) >= archive_bytes + expanded_bytes + 256 MiB reserve` else clean own dirs and return `UpdateError::Ineligible(BackendFallback::InsufficientSpace)`; extract app archive into staging with cancel/progress; call `verify_app_payload` against package manifest and update manifest package size/hash/format; verify top-level layout contains helper/engine identity/executable and no `.gguf`; return `PreparedAppUpdate::Portable` holding staging TempDir, payload_root, install layout, context copies/versions, pending migration declarations (from package `data_migrations`), and download tempdir cleanup already done (remove download dir after extraction). On any error/cancel clean only own download/staging tempdirs; leave old install and app-data user files untouched. Tests inject `FakeStorageProbe` (low free bytes, read-only, `same_volume=false` cross-volume/ineligible fallback), `FakeSpawner`, fixture app archives (Task 4 helpers) and local HTTP fixture; verify cross-volume fallback returns `Ineligible(BackendFallback::UnsupportedLayout)` before any download or staging write.

- [ ] **Step 1: Write the failing test**

Create `crates/update/src/portable.rs` unit tests (or `tests/portable.rs` using public backend/prepare and fixture helpers):
```rust
#[test]
fn prepare_stages_sibling_on_same_volume_and_cleans_up_on_failure_or_cancel() {
    let fixture = portable_fixture("windows-x64", "0.50.0", "0.51.0"); // install root + manifest + helper + fixture update archive/manifest
    let backend = PortableBackend::with(Arc::new(fixture.storage.clone()), Arc::new(FakeSpawner::default()));
    let prepared = backend.prepare(&fixture.context, &fixture.installation, &fixture.client(), &mut |_| {}, &CancelToken::new()).unwrap();
    assert_eq!(prepared.backend(), "portable");
    assert!(fixture.staging_root_of(&prepared).starts_with(fixture.install_root.parent().unwrap()));
    assert!(fixture.old_install_bytes_unchanged());
    drop(prepared);
    assert!(!fixture.any_stage_or_download_left());
    for case in [FailureMode::LowSpace, FailureMode::WrongHash, FailureMode::BadPayload, FailureMode::Cancelled] {
        assert!(fixture.prepare_fails_and_leaves_old_install(case));
    }
    let low = fixture.with_storage(ReadOnlyStorage);
    assert_eq!(low.eligibility(...), BackendEligibility::Fallback(BackendFallback::ReadOnlyInstall));
    let migrations = vec![DataMigration { id: "settings-v2".into(), summary: "Update settings".into() }];
    write_pending_migrations(fixture.app_data.path(), "0.50.0", "0.51.0", &migrations, &[]).unwrap();
    let text = std::fs::read_to_string(pending_migrations_path(fixture.app_data.path())).unwrap();
    assert!(text.contains("\"schema\": 1") && text.contains("settings-v2"));
}
```
Add tests: valid zip and tar.gz app staging; `.gguf` archive refused; helper missing in install root -> eligibility MissingHelper; development/unknown fallback; helper/package manifest symlink refused; `write_pending_migrations` validates duplicate ids/invalid summaries, atomic no temp left, rejects symlink existing pending file/root path; free-space reservation check; cancel during download/extract; progress stage order; package-manifest mismatch cleanup; app-data download dir cleanup; old install untouched; no staging dir outside install parent; `inspect_app` plan counts/expanded bytes rejects unsupported/corrupt archive.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --lib portable::tests`
Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test portable`
Expected: FAIL with missing portable backend/plan.

- [ ] **Step 3: Implement portable staging and archive inspection**

Implement `StorageProbe`/`SystemStorageProbe` using temp probe file+remove (never root), `inspect_app` plan pass reused by extract, free-space reserve check, `PortableBackend::eligibility/prepare`, `write_pending_migrations` atomic JSON with exact fields, and integration with `PreparedAppUpdate` internal variants; implement `activate` as the explicit bounded error `UpdateError::Helper("Portable activation requires the updater helper.")` in this task (tested as an error), then replace it with real launch in Task 13.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --lib portable::tests`
Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test portable`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/update/src/portable.rs crates/update/src/backend.rs crates/update/src/archive.rs crates/update/src/lib.rs crates/update/tests/portable.rs
git commit -m "feat(update): stage verified portable app updates"
```

---

### Task 13: Updater helper process, launch contract and portable activation

**Files:**
- Create: `crates/updater/Cargo.toml`, `crates/updater/Cargo.lock`, `crates/updater/src/lib.rs`, `crates/updater/src/main.rs`
- Create: `crates/update/src/helper.rs`
- Modify: `crates/update/src/portable.rs` (`PortableBackend::activate`), `crates/update/src/lib.rs`, `crates/update/Cargo.toml` (dev-dependency `utterlane-updater = { path = "../updater" }`), `crates/update/Cargo.lock`
- Test: unit tests in `crates/updater/src/lib.rs`, `crates/updater/tests/swap.rs`, `crates/update/tests/helper.rs`

**Interfaces:**
- Consumes: cached `serde`, `serde_json`, `windows-sys =0.61.2` features `Win32_Foundation`, `Win32_System_Threading`, `Win32_Storage_FileSystem` (tests), Unix `libc =0.2`; Task 12 `PortableBackend`, `PreparedAppUpdate`, `ProcessSpawner`, `write_pending_migrations`; Task 5 pending JSON contract; Task 4 `StorageProbe`.
- Produces:
```rust
// crates/updater/src/lib.rs
pub const RESULT_SCHEMA: u32 = 1;
#[derive(Clone, Debug)]
pub struct HelperConfig { pub wait_pid: u32, pub install_root: PathBuf, pub staged_root: PathBuf,
    pub backup_root: PathBuf, pub executable_rel: PathBuf, pub handshake: PathBuf, pub result: PathBuf,
    pub launch_args: Vec<OsString>, pub from_version: String, pub to_version: String,
    pub parent_timeout_ms: u64, pub startup_timeout_ms: u64, pub backup_grace_ms: u64 }
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum HelperOutcome { Updated, RolledBack, Aborted }
pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<HelperConfig, String>;
pub fn run(config: &HelperConfig) -> HelperOutcome;
// crates/update/src/helper.rs
pub const ENV_UPDATE_HANDSHAKE: &str = "UTTERLANE_UPDATE_HANDSHAKE";
pub const ENV_UPDATE_RESULT: &str = "UTTERLANE_UPDATE_RESULT";
pub fn result_record_path(app_data: &Path) -> PathBuf;
pub fn handshake_path(app_data: &Path, nonce: &str) -> PathBuf;
pub fn backup_root_for(install_root: &Path, nonce: &str) -> PathBuf;
pub struct HelperLaunchSpec { pub helper: PathBuf, pub wait_pid: u32, pub install_root: PathBuf,
    pub staged_root: PathBuf, pub backup_root: PathBuf, pub executable_rel: PathBuf, pub handshake: PathBuf,
    pub result: PathBuf, pub launch_args: Vec<OsString>, pub from_version: String, pub to_version: String,
    pub parent_timeout: Duration, pub startup_timeout: Duration, pub backup_grace: Duration }
impl HelperLaunchSpec { pub fn args(&self) -> Vec<OsString>; }
pub fn launch_helper(spec: &HelperLaunchSpec, app_data: &Path, spawner: &dyn ProcessSpawner) -> Result<(), UpdateError>;
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")] pub enum UpdateResultOutcome { Updated, RolledBack, Aborted }
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")] pub enum UpdateResultReason { Success, ParentStillRunning, MissingPayload,
    RenameFailed, LaunchFailed, HandshakeTimeout, StartupExited, RestoreFailed }
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)] pub struct UpdateResultRecord { pub schema: u32, pub outcome: UpdateResultOutcome,
    pub reason: UpdateResultReason, pub from_version: String, pub to_version: String }
impl UpdateResultRecord { pub fn notice_text(&self) -> Option<String>; }
pub fn take_result_record(app_data: &Path) -> Option<UpdateResultRecord>;
```
- Helper CLI contract (exact, shared literal tokens in update and updater tests): `utterlane-updater --wait-pid N --install-root P --staged-root P --backup-root P --executable-rel P --handshake P --result P --from-version V --to-version V --parent-timeout-ms N --startup-timeout-ms N --backup-grace-ms N [--launch-arg ARG]...`; `--launch-arg` repeatable and accepts any OsString including leading dashes/spaces; unknown/missing/duplicate non-launch flags rejected. `args()` emits this order. `launch_helper` verifies helper file is regular non-link, copies it atomically to `<app-data>/updates/runner/<nonce>/<helper filename>` (private, sync, outside install and staged payload; keeps existing helper dirs untouched), spawns via `spawner.spawn_detached(program, args, cwd=None)` with inherited env; on copy/spawn failure removes its new runner dir and returns `Helper(String)`. Add `[dev-dependencies] utterlane-updater = { path = "../updater" }` to `crates/update/Cargo.toml` for the shared CLI-parser contract test and refresh `crates/update/Cargo.lock` offline.
- Helper behavior: reject root/non-absolute paths, symlinks/reparse links in install/staged/backup/helper/executable/handshake/result paths and parent; verify backup_root absent and staged/install dirs exist; wait for `wait_pid` exit up to `parent_timeout_ms` (Windows OpenProcess(SYNCHRONIZE)+WaitForSingleObject; Unix poll kill(pid,0)/ESRCH); timeout → do nothing, no result record, outcome Aborted. If staged payload missing/disappears after parent exit → relaunch old app from untouched install (no handshake env), write `rolled_back/missing_payload`, outcome RolledBack. Promote: rename install→backup, rename staged→install; first rename failure → old untouched, relaunch old, `rolled_back/rename_failed`; second rename failure → rename backup→install restore, relaunch old, `rolled_back/rename_failed`; spawn new exe (`install_root/executable_rel`) with original `launch_args`, inherited env plus `UTTERLANE_UPDATE_HANDSHAKE=<handshake>` and `UTTERLANE_UPDATE_RESULT=<result>`, stdio null inherited cwd; spawn failure → restore staged→staged_root, backup→install_root, relaunch old, `rolled_back/launch_failed`; wait up to `startup_timeout_ms` for handshake marker regular non-link file while monitoring child exit; child exit without marker or timeout → terminate+wit child if running, move new payload back to staged_root (never delete user data; staged payload was helper's own), restore backup→install_root, relaunch old without handshake env, write `rolled_back/startup_exited` or `handshake_timeout`, outcome RolledBack; handshake observed → write `updated/success`, wait `backup_grace_ms`, remove backup_root only after verifying it is the sibling backup helper created (canonical containment, not symlink, not root), outcome Updated. Any restore rename failure → keep backup, never delete, write `aborted/restore_failed` where possible, try relaunch old from backup only if safe; result writes atomic temp+rename in result parent, fixed fields only (no paths/args/messages), failure to write result doesn't alter swap outcome; helper exits 0 on Updated, nonzero on rollback/abort. `take_result_record` reads+validates record, renames/removes it so notice shows once; corrupt/missing -> None without touching other files. `PortableBackend::activate`: verify prepared is portable matching context versions/platform; verify pending migrations declarations validate; call `write_pending_migrations(context.app_data, from, to, &package.data_migrations, &[])`; choose unique nonce (pid+time/random via tempfile name), handshake/result paths, backup sibling, helper source from **current** installation helper (exists verified by eligibility); call `launch_helper` with `context.launch_args`, parent_pid `context.parent_pid`, current timeouts (parent 30 s, startup 30 s, backup grace 60 s); if launch fails attempt to remove the new pending file only and return error; no process exit occurs inside backend. Tests with `FakeSpawner` assert pending JSON written before spawn, captured args exactly parse with updater's `parse_args`, runner copy outside install/staged, old install unchanged.

- [ ] **Step 1: Write the failing test**

Create `crates/update/tests/helper.rs`:
```rust
#[test]
fn launch_spec_and_updater_parse_share_exact_args_and_activate_writes_pending_before_spawn() {
    let spec = example_spec();
    let args = spec.args();
    let parsed = utterlane_updater::parse_args(args.clone()).unwrap(); // test crate may add updater as dev-dependency
    assert_eq!(parsed.install_root, spec.install_root);
    assert_eq!(parsed.launch_args, spec.launch_args);
    let spawner = FakeSpawner::default();
    // fixture portable prepared with data_migrations [{"id":"settings-v2","summary":"Update settings"}]
    let backend = PortableBackend::with(Arc::new(FakeStorage::ok()), Arc::new(spawner.clone()));
    backend.activate(&prepared, &context).unwrap();
    assert!(pending_migrations_path(&context.app_data).is_file());
    assert!(spawner.last_program().starts_with(context.app_data.join("updates/runner")));
    assert_eq!(updater::parse_args(spawner.last_args()).unwrap().launch_args, context.launch_args);
    assert!(old_install_untouched_and_no_stage_left_except_prepared());
}
```
Add tests: helper arg parse rejects bad/missing/duplicate/unknown, accepts unicode/spaces/leading dash launch args; result record serde fixed JSON fields and notice text (`Updated` -> "Utterlane Desktop 0.51.0 is installed.", `RolledBack` -> "Update failed. Previous version 0.50.0 was restored."); take once/ack corrupt none; activate failure cleanup pending/runner. In `crates/updater/src/lib.rs` unit tests with fake System clock/fs/process hooks for all flow/failure modes; `crates/updater/tests/swap.rs` real temp-dir test with rustc-compiled fixture app writing handshake/result and a parent fixture exiting after short delay: successful swap/relaunch/marker/result/backup cleanup; handshake timeout rollback/relaunch old; Windows locked-file test with raw `CreateFileW` sharing violation on file in install root proving rollback and old app relaunch (cfg(windows)); root/symlink rejection tests.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/updater/Cargo.toml`
Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test helper`
Expected: FAIL to compile with missing updater crate/helper module and `PortableBackend::activate` not launching.

- [ ] **Step 3: Implement helper crate, launch contract and activation**

Create updater crate (version 0.1.0, Apache-2.0, no Iced/platform-actions/speech deps; generate `Cargo.lock` offline); implement `run` through an internal `System` abstraction for tests and real OS implementation; `main.rs` thin with `#![cfg_attr(windows, windows_subsystem = "windows")]`; implement update `helper.rs` and `PortableBackend::activate`; add `utterlane-updater` as dev-dependency of update tests if needed (path `../updater`) and update lockfiles offline. Re-run focused tests; do not run release packaging.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/updater/Cargo.toml`
Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test helper`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/updater crates/update/Cargo.toml crates/update/Cargo.lock crates/update/src/helper.rs crates/update/src/portable.rs crates/update/src/lib.rs crates/update/tests/helper.rs
git commit -m "feat(updater): add portable swap helper and launch contract"
```

---

### Task 14: App startup launch arguments, migration preflight, handshake and result notice

**Files:**
- Create: `crates/iced-app/src/update_startup.rs`
- Modify: `crates/iced-app/Cargo.toml` (add `update = { path = "../update" }`, `tokio = { version = "1", features = ["time"] }`; update `crates/iced-app/Cargo.lock` offline), `crates/iced-app/Cargo.lock`
- Modify: `crates/iced-app/src/main.rs` (`mod update_startup;`), `crates/iced-app/src/app.rs` (`boot_with_args`, handshake write on `Update::Ready`, fatal migration exit, startup notice), `crates/desktop/src/migration.rs` (`pub fn timestamp_now() -> String` for Task 9 too)
- Test: unit tests in `crates/iced-app/src/update_startup.rs`, `crates/iced-app/src/launch.rs` or app one-boot test

**Interfaces:**
- Consumes: Task 5 `run_pending_app_migrations`, `APP_MIGRATIONS`, `MigrationFailure`, `read_migration_failure`, `MigrationError`; Task 13 `UpdateResultRecord`, `take_result_record`, `ENV_UPDATE_HANDSHAKE`, `result_record_path`; existing `AppData::open`, `App::boot`, service `Update::Ready`/quit path.
- Produces:
```rust
// crates/iced-app/src/update_startup.rs
pub struct PreparedStartup { pub handshake: Option<PathBuf>, pub migration_failure: Option<utterlane_desktop::migration::MigrationFailure>, pub notice: Option<String> }
pub fn prepare_startup(root: &Path, current_version: &str, timestamp: &str, env: impl Fn(&str) -> Option<OsString>) -> Result<PreparedStartup, utterlane_desktop::migration::MigrationError>;
pub fn write_handshake(path: &Path) -> std::io::Result<()>;
pub fn result_notice(record: &UpdateResultRecord, migration_failure: Option<&utterlane_desktop::migration::MigrationFailure>) -> Option<String>;
pub fn raw_launch_args(args: impl IntoIterator<Item = OsString>) -> Vec<OsString>;
// crates/desktop/src/migration.rs addition
pub fn timestamp_now() -> String; // UTC e.g. 20261222T120000Z
```
- Startup order: resolve root → `AppData::open` acquires normal single-instance lock and returns `AppData` with canonical root → call `prepare_startup` **before** reading `Preferences`/starting the service or serving data; `prepare_startup` calls `run_pending_app_migrations(root, current_version, timestamp, &APP_MIGRATIONS)`. If migrations fail, coordinator has restored original data and written its failure record; `prepare_startup` returns `Err`, `App::boot_with_args` does not write handshake, records a fixed workspace notice (if a window is created) and returns an iced exit task so the process exits promptly; helper then restores old app directory, relaunches old app, and old app reads result/migration failure record to show "Update failed. Previous version <from> was restored." (migration failure detail appended if present, bounded, no paths). If migrations succeed, `prepare_startup` reads `UTTERLANE_UPDATE_HANDSHAKE` env path; if a result record exists (old app after rollback relaunch, no handshake env) takes it once, calls `read_migration_failure(root)` when the result is `RolledBack` or `Aborted`, and builds notice via `result_notice(record, migration_failure)`; with handshake env present, leaves result for post-handshake read; returns `PreparedStartup`. `App::boot_with_args(options, raw_args)` stores `launch_args` (raw args as collected by `app::run()` before `Options::parse`; `Options` struct unchanged so existing 43 test literals stay valid), stores handshake path/pending result; after `Runtime::open` succeeds and first `Update::Ready` arrives, writes handshake atomically via `write_handshake` (reject root/non-parent-existing/symlink parent; write temp + sync + rename fixed content) then allows Task 18's short one-shot result watch; writes notice to `workspace.notice` if present. `app::run()` collects `std::env::args_os().skip(1)` and uses `boot_with_args`. `write_handshake` failure returns error surfaced and exits so helper rolls back. `timestamp_now` uses UTC `%Y%m%dT%H%M%SZ` from chrono in desktop crate.

- [ ] **Step 1: Write the failing test**

Unit tests in `crates/iced-app/src/update_startup.rs`:
```rust
#[test]
fn startup_runs_pending_migrations_before_reading_data_and_takes_rollback_notice_once() {
    let root = tempfile::tempdir().unwrap();
    let result = update::UpdateResultRecord { schema: 1, outcome: update::UpdateResultOutcome::RolledBack,
        reason: update::UpdateResultReason::HandshakeTimeout, from_version: "0.50.0".into(), to_version: "0.51.0".into() };
    write_result_fixture(&root, &result); // test helper writes <root>/updates/result.json atomically
    let started = prepare_startup(root.path(), "0.50.0", "20261222T120000Z", |_| None).unwrap();
    assert_eq!(started.notice.as_deref(), Some("Update failed. Previous version 0.50.0 was restored."));
    assert!(prepare_startup(root.path(), "0.50.0", "20261222T120000Z", |_| None).unwrap().notice.is_none());
    let handshake = root.path().join("updates/handshake.marker");
    let started = prepare_startup(root.path(), "0.50.0", "20261222T120000Z", |k| (k == "UTTERLANE_UPDATE_HANDSHAKE").then(|| handshake.clone().into())).unwrap();
    assert_eq!(started.handshake.as_deref(), Some(handshake.as_path()));
    write_handshake(&handshake).unwrap();
    assert!(handshake.is_file());
}
```
Add tests: migration failure returns Err, no handshake written, coordinator restored fixture bytes and wrote failure record; result notice variants (Updated, RolledBack, Aborted, migration failure detail); corrupt result ignored once; handshake write rejects root/symlink/escape/path without parent; `raw_launch_args` preserves unicode/spaces; result_notice bounded no paths. App-level wiring tests avoid repeated boots (one-boot test if needed) and assert `App::boot` with temp root still works after migration preflight; `Options` parse tests unchanged.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_startup -- --test-threads=1`
Expected: FAIL with missing module/types; compile requires updating iced-app lockfile for path dependency.

- [ ] **Step 3: Implement startup preflight and app integration**

Add dependency offline (`cargo check --offline --manifest-path crates/iced-app/Cargo.toml` to update lock, then `--locked`), implement `update_startup.rs`, `migration::timestamp_now`, `App::boot_with_args` / `run` raw args, startup preflight ordering and handshake write on first Service Ready; fatal migration error exits without handshake. Preserve existing `App::boot(&options)` behavior for tests; one boot per test.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_startup -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/iced-app/Cargo.toml crates/iced-app/Cargo.lock crates/iced-app/src/update_startup.rs crates/iced-app/src/main.rs crates/iced-app/src/app.rs crates/desktop/src/migration.rs
git commit -m "feat(iced-app): run startup migrations and write update handshake"
```

---
### Task 15: Update-center state machine, confirmations, update-ready hold and view projection

**Files:**
- Create: `crates/iced-app/src/update_center.rs`
- Modify: `crates/iced-app/src/main.rs` (`mod update_center;`), `crates/iced-app/Cargo.toml` (add `semver = "=1.0.28"`; refresh `crates/iced-app/Cargo.lock` offline)
- Test: unit tests in `crates/iced-app/src/update_center.rs`

**Interfaces:**
- Consumes: Task 3 `UpdateManifest`, `DataMigration`, `AppRelease`, `EngineRelease`, `ArchiveFormat`; Task 7 `UpdateState`, `CheckOutcome`, `Availability`, `compute_availability`, `Banners`, `PendingNotification`, `UpdateComponent`, `UpdateState::apply_check/banners/take_pending_notifications/next_check_delay/dismiss`; Task 11 `AppUpdateContext`, `PreparedAppUpdate`, `BackendFallback`; Task 12 `PortableBackend`, `SystemStorageProbe`, `SystemSpawner`; Task 10 `EngineUpdateContext`, `StagedEngine`, `LocalEngineProber`; service `UpdateReadiness`, `UpdateBusyReason`, `EngineSummary`, `EngineOperationError`; `local_asr::engine::{ActiveEngineStatus, EngineSource}`.
- Produces:
```rust
pub use update::UpdateComponent; // App | Engine, re-exported for UI modules
#[derive(Clone, Debug)]
pub struct UpdateConfirmation { pub component: UpdateComponent, pub current_version: String,
    pub target_version: String, pub download_bytes: Option<u64>, pub effect: &'static str,
    pub migrations: Vec<update::DataMigration>, pub release_url: String }
impl UpdateConfirmation { pub fn backup_statement(&self) -> Option<&'static str>; }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineSourceLabel { Bundled, InstalledSeparately, External }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardStatus { UpToDate, UpdateAvailable { version: String, installable: bool }, CheckOnly { version: String },
    Checking, LastChecked { at_unix: u64, failed: Option<String> }, Downloading { bytes: u64, total: u64 },
    Verifying, Extracting, Probing, UpdateReady, Applying, Failed(String) }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateAction { None, Check, Update, ViewRelease { url: String }, RestartAndUpdate, CancelDownload,
    UseBundledEngine, OpenEngineSettings }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BannerDisplay { pub app_version: Option<String>, pub engine_version: Option<String> }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateView { pub app_version: String, pub app_status: CardStatus, pub app_action: UpdateAction,
    pub app_release_url: Option<String>, pub engine_version: String, pub engine_source: EngineSourceLabel,
    pub engine_status: CardStatus, pub engine_action: UpdateAction, pub engine_use_bundled: bool,
    pub engine_release_url: Option<String>, pub check_enabled: bool, pub checking: bool,
    pub automatic_checks: bool, pub native_notifications: bool, pub update_disabled_reason: Option<String>,
    pub confirmation: Option<UpdateConfirmation>, pub banners: BannerDisplay }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateUserAction { CheckNow, RequestUpdate(UpdateComponent), SetAutomaticChecks(bool),
    SetNativeNotifications(bool), Confirm, CancelConfirmation, CancelDownload, RestartAndUpdate,
    DismissBanner(UpdateComponent), ReviewUpdate, OpenRelease(String), UseBundledEngine, OpenEngineSettings }
pub enum Operation { Idle, Checking { request: CheckRequest }, Downloading { component: UpdateComponent,
        bytes: u64, total: u64, cancel: update::CancelToken }, Verifying(UpdateComponent),
    Extracting(UpdateComponent), Probing, UpdateReady { prepared: update::PreparedAppUpdate, context: update::AppUpdateContext },
    InstallingEngine { request_id: u64, staged: update::StagedEngine },
    SwitchingEngine { request_id: u64 },
    ApplyingApp { prepared: update::PreparedAppUpdate, context: update::AppUpdateContext },
    Failed { component: UpdateComponent, message: String } }
#[derive(Clone, Debug)]
pub struct AppLaunchInfo { pub current_exe: PathBuf, pub launch_args: Vec<OsString>,
    pub parent_pid: u32, pub model: Option<PathBuf> }
#[derive(Clone, Debug)] pub struct CheckRequest { pub id: u64, pub manual: bool, pub etag: Option<String> }
pub enum UpdateEffect {
    SaveState,
    ScheduleAutoCheck(std::time::Duration),
    StartCheck(CheckRequest),
    Notify(update::PendingNotification),
    StartAppUpdate { context: update::AppUpdateContext, package: update::AppRelease },
    StartEngineUpdate { context: update::EngineUpdateContext },
    InstallEngine { request_id: u64, staged_root: PathBuf, identity: local_asr::engine::EngineIdentity,
        migrations: Vec<update::DataMigration> },
    ApplyApp { prepared: update::PreparedAppUpdate, context: update::AppUpdateContext },
    UseBundledEngine { request_id: u64 },
    OpenReleaseUrl(String),
    OpenEngineSettings,
}
pub struct UpdateCenter { /* root, state, version, engine status, readiness, preferences, operation, confirmation, notice, check_id, request_id */ }
impl UpdateCenter {
    pub fn new(root: PathBuf, installed_version: semver::Version, engine: local_asr::engine::ActiveEngineStatus,
        readiness: UpdateReadiness, automatic_checks: bool, native_notifications: bool,
        launch: AppLaunchInfo) -> Self;
    pub fn set_readiness(&mut self, readiness: UpdateReadiness) -> Vec<UpdateEffect>;
    pub fn set_engine_status(&mut self, engine: local_asr::engine::ActiveEngineStatus) -> Vec<UpdateEffect>;
    pub fn set_preferences(&mut self, automatic_checks: bool, native_notifications: bool, now_unix: u64) -> Vec<UpdateEffect>;
    pub fn startup_effects(&mut self, now_unix: u64) -> Vec<UpdateEffect>;
    pub fn begin_check(&mut self, manual: bool, now_unix: u64) -> Option<CheckRequest>;
    pub fn finish_check(&mut self, request: CheckRequest, outcome: update::CheckOutcome, now_unix: u64) -> Vec<UpdateEffect>;
    pub fn handle(&mut self, action: UpdateUserAction, now_unix: u64) -> Vec<UpdateEffect>;
    pub fn download_progress(&mut self, component: UpdateComponent, bytes: u64, total: u64);
    pub fn finish_app_staging(&mut self, result: Result<(update::PreparedAppUpdate, update::AppUpdateContext), update::UpdateError>, readiness: UpdateReadiness) -> Vec<UpdateEffect>;
    pub fn finish_engine_staging(&mut self, result: Result<update::StagedEngine, update::UpdateError>) -> Vec<UpdateEffect>;
    pub fn engine_install_finished(&mut self, request_id: u64, result: Result<EngineSummary, EngineOperationError>) -> Vec<UpdateEffect>;
    pub fn notification_result(&mut self, sequence: u64, outcome: platform_actions::reminders::Outcome);
    pub fn state(&self) -> &update::UpdateState;
    pub fn notice(&self) -> Option<&str>;
    pub fn view(&self) -> UpdateView;
}
```
- Model invariants: `UpdateCenter` loads `UpdateState::load(root)`, persists via `UpdateState::save` on check completion/dismissal and returns `SaveState`; any check completion failure updates state result, keeps latest/availability; automatic failure produces no workspace notice, manual failure sets bounded `notice` for Settings and preserves prior availability; stale `CheckRequest.id` results ignored; `begin_check` refuses while checking/downloading/applying, manual ignores 24-hour delay, auto only if `next_check_delay(auto, now)==Some(0)`; `startup_effects` returns `ScheduleAutoCheck(5s)` when automatic is enabled and due (or the next delay when last check exists), none when disabled; toggling automatic off cancels scheduling and toggling on returns `ScheduleAutoCheck(next delay)`; `set_preferences` does not start a download. Action outcomes:
  - `CheckNow`: begins a manual check when not downloading/applying and returns `StartCheck`; `RequestUpdate(component)` sets `confirmation` only when readiness is idle, operation is idle, and the component has an installable target (app `Available`; engine `Available` and source not External), carrying target effect text, download bytes, release URL and verbatim target migrations; the UI opens the dialog from `view().confirmation`.
  - `CancelConfirmation` clears it with no effect. `Confirm` clears confirmation, creates a fresh `CancelToken`, sets `Operation::Downloading`, and returns `StartAppUpdate`/`StartEngineUpdate` with `AppUpdateContext` derived from `AppLaunchInfo` or `EngineUpdateContext` whose model is present only when the configured file exists.
  - `CancelDownload` only cancels in `Operation::Downloading` and keeps the operation until the cancelled result clears it; no cancel is allowed once verification/extraction/applying starts.
  - `DismissBanner(component)` updates the dismissal for the current version/engine id and returns `SaveState`; `ReviewUpdate`/`OpenRelease`/`OpenEngineSettings` return their effects, with release URLs accepted only when equal to the current target's canonical URL; `UseBundledEngine` is allowed only when source is `InstalledSeparately` and readiness is idle, sets `Operation::SwitchingEngine { request_id }`, and returns `UseBundledEngine { request_id }`.
  - `finish_app_staging`: cancelled -> Idle; error -> `Failed` bounded while availability remains; success with busy readiness -> `UpdateReady { prepared, context }` and no `ApplyApp`; success with idle readiness sets `ApplyingApp` and returns `ApplyApp`. `set_readiness` never auto-applies from `UpdateReady`; `RestartAndUpdate` emits `ApplyApp` and sets `ApplyingApp` only when `UpdateReady` and readiness is idle, otherwise no effect.
  - `finish_engine_staging`: success sets `InstallingEngine { request_id, staged }` holding the staging directory alive and returns `InstallEngine` carrying target migrations; error -> Failed; cancelled -> Idle. `engine_install_finished` matches the current request id, clears/drops the operation, updates engine status from `EngineSummary.status` on Ok, maps `Busy(reason)` to Idle plus a bounded notice containing `reason.message()`, and maps `Failed(message)` to `Failed`.
  - `view`: app/engine statuses derive from state availability plus operation; labels include exact `Up to date`, `Update available`, `Checking…`, `Last checked …` and bounded failure text; update actions are disabled while readiness is busy with `update_disabled_reason = reason.message()`, while manual checks remain enabled unless already checking/applying; legacy release app card shows `CheckOnly` and `ViewRelease` (no Update), engine shows unavailable; External engine shows source `External engine`, explanation to manage it in Engine settings, `OpenEngineSettings` only, and no Update; `InstalledSeparately` shows Use bundled engine with `engine_use_bundled = true` only when readiness is idle and operation is idle; UpdateReady shows RestartAndUpdate disabled with the busy reason until idle; CancelDownload appears only while Downloading; confirmation `download_bytes` is `Some(package.bytes)`/`Some(engine.bytes)`; `UpdateState::dismiss`/`take_pending_notifications` drive banners/notifications, consuming discovery markers even when the native preference is off (caller only suppresses the OS call).

- [ ] **Step 1: Write the failing test**

Unit tests in `crates/iced-app/src/update_center.rs`:
```rust
#[test]
fn confirmation_lists_every_declared_migration_and_cancel_changes_nothing() {
    let f = center_fixture_with_release("0.52.0", "engine-new", vec![
        DataMigration { id: "settings-v2".into(), summary: "Update settings layout".into() },
        DataMigration { id: "catalog-v2".into(), summary: "Rewrite the model catalog".into() },
    ], vec![DataMigration { id: "engine-v2".into(), summary: "Update engine settings".into() }]);
    let mut center = f.center();
    center.finish_check(center.begin_check(false, 1000).unwrap(), f.check_outcome(1000), 1000);
    let draft = center.handle(UpdateUserAction::RequestUpdate(UpdateComponent::App), 1001);
    assert!(draft.is_empty());
    let confirmation = center.view().confirmation.unwrap();
    assert_eq!(confirmation.migrations.iter().map(|m| m.summary.as_str()).collect::<Vec<_>>(),
        ["Update settings layout", "Rewrite the model catalog"]);
    assert!(confirmation.backup_statement().unwrap().contains("backed up"));
    center.handle(UpdateUserAction::CancelConfirmation, 1002);
    assert!(center.view().confirmation.is_none());
    assert!(matches!(center.operation, Operation::Idle));
}

#[test]
fn update_ready_holds_after_work_starts_during_download_and_requires_explicit_restart() {
    let mut center = /* fixture with active download -> staging result */;
    let effects = center.finish_app_staging(Ok((prepared, context)), busy_readiness(UpdateBusyReason::Recording));
    assert!(effects.iter().all(|e| !matches!(e, UpdateEffect::ApplyApp { .. })));
    assert_eq!(center.view().app_status, CardStatus::UpdateReady);
    assert!(center.view().app_action == UpdateAction::RestartAndUpdate);
    assert!(center.handle(UpdateUserAction::RestartAndUpdate, 1003).is_empty());
    let effects = center.set_readiness(idle_readiness());
    assert!(effects.iter().all(|e| !matches!(e, UpdateEffect::ApplyApp { .. })));
    let effects = center.handle(UpdateUserAction::RestartAndUpdate, 1004);
    assert!(matches!(effects.as_slice(), [UpdateEffect::ApplyApp { .. }]));
}
```
Add tests: startup auto schedule 5s/24h/off/manual; duplicate check/busy and stale id ignored; auto failure quiet vs manual failure notice + availability preserved; legacy release ViewRelease only/engine unavailable; external engine source/actions; managed UseBundled only idle; status text labels (`Up to date`, `Update available`, `Checking…`, `Last checked …`, failure); confirmation effect/current/target/download size/release URL; confirm creates operation/token and start effect; cancel only during downloading; engine staging emits InstallEngine with migrations and holds StagedEngine until result; engine install Busy/Failed handling; dismiss persists per version/engine and new discovery clears; notification dedup/combined; preferences toggle schedule; `view()` disabled reason when busy/operation; release URL allowlist; download progress updates; finish_app_staging idle emits ApplyApp; finish errors preserve availability.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_center -- --test-threads=1`
Expected: FAIL with missing `update_center` module/types.

- [ ] **Step 3: Implement the model**

Implement `update_center.rs` with pure effects, no Iced widgets, no network calls (all task results arrive via methods), and tests above; add `mod update_center;` to `main.rs`. Keep all state writes through `UpdateState::save`; map errors to bounded fixed messages with no paths/transcript contents.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_center -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/iced-app/src/update_center.rs crates/iced-app/src/main.rs crates/iced-app/Cargo.toml crates/iced-app/Cargo.lock
git commit -m "feat(iced-app): add update-center state machine"
```

---

### Task 16: Settings → Updates view, confirmation dialog, workspace banners, preference toggles and design-kit record

**Files:**
- Create: `crates/iced-app/src/update_center_view.rs`
- Modify: `crates/iced-app/src/main.rs`, `crates/iced-app/src/preferences/mod.rs`, `crates/iced-app/src/preferences/view.rs`, `crates/iced-app/src/preferences/storage.rs`, `crates/iced-app/src/workspace/mod.rs`, `crates/iced-app/src/workspace/chrome.rs`, `crates/iced-app/src/workspace/tests.rs`, `crates/iced-app/src/surfaces/keyboard_tests.rs`
- Update: `docs/design-kit/README.md`
- Test: `crates/iced-app/src/preferences/tests.rs`, `crates/iced-app/src/workspace/tests.rs`, `crates/iced-app/src/update_center_view.rs` tests, `crates/iced-app/src/surfaces/keyboard_tests.rs`

**Interfaces:**
- Consumes: Task 15 `UpdateView`, `UpdateConfirmation`, `UpdateUserAction`, `UpdateComponent`, `CardStatus`, `UpdateAction`; existing `preferences::{card,hint,keyboard_toggle,action,Section,SECTIONS,view}`, `workspace::{ViewState, Action, style::Colors}`, `surfaces::ordered_dialog`, dialog focus helpers.
- Produces:
```rust
// crates/iced-app/src/preferences/mod.rs
pub enum Section { General, Hotkeys, Floating, Reminders, Capture, Models, Vocabulary, Audio, Engine,
    Storage, Updates, About, Advanced } // SECTIONS puts Updates immediately before About, Advanced last
pub enum Message { /* existing */ Update(update_center::UpdateUserAction) }
pub enum Effect { /* existing */ Update(update_center::UpdateUserAction) }
impl Preferences {
    pub fn set_update_view(&mut self, view: update_center::UpdateView);
    pub fn update_view(&self) -> &update_center::UpdateView;
    pub fn automatic_update_checks(&self) -> bool;
    pub fn native_update_notifications(&self) -> bool;
}
// crates/iced-app/src/preferences/storage.rs
pub(super) struct UiSettings { /* existing */ pub automatic_update_checks: bool, pub native_update_notifications: bool } // defaults true, serde default for legacy files
// crates/iced-app/src/update_center_view.rs
pub(crate) const UPDATE_DIALOG_CANCEL_ID: &str = "update-dialog-cancel";
pub(crate) const UPDATE_DIALOG_CONFIRM_ID: &str = "update-dialog-confirm";
pub(crate) fn updates_section(view: &UpdateView) -> Element<'static, preferences::Message>;
pub(crate) fn update_confirmation_dialog(confirmation: &UpdateConfirmation) -> Element<'static, preferences::Message>;
pub(crate) const UPDATE_BANNER_SLOT_ID: &str = "update-banner-slot";
// crates/iced-app/src/workspace/mod.rs additions
ViewState.update_banners: update_center::BannerDisplay;
Action::ReviewUpdate;
Action::DismissUpdateBanner(UpdateComponent);
```
- Preferences/`UiSettings`: add fields with `#[serde(default)]` and `Default` true; `Preferences::update` handles `Message::Update`: for `SetAutomaticChecks(bool)`/`SetNativeNotifications(bool)` validates no blocking ui_draft? Use existing `save_notification_consent` pattern: if `ui_draft.is_some()` return error like reminders, else clone saved, change field, save via `UiSettings::save`, update `self.saved`, `report_sync_warning`, return `Effect::Update(action)`; other update actions return `Effect::Update(action)` without changing preferences; `Effect` includes `OpenRelease(String)`? Use `Update` action for all; App handles. Toggling one does not change the other; turning automatic off leaves manual check available; turning native off keeps checks.
- `SECTIONS` becomes 13 entries with `(Section::Updates, "Updates")` immediately before `(Section::About, "About")`, `(Section::Advanced, "Advanced")` last; add glyph SVG path for Updates in `glyph` mapping without shifting existing sections' icons; preserve all existing section labels/icons.
- `updates_section` renders two cards using existing `card`/`heading`/`hint`/`action`/`keyboard_toggle` helpers:
  - Utterlane Desktop card: `Built version {app_version}`; status text from `CardStatus` (`Up to date`, `Update available`, `Checking…`, `Last checked …`, bounded failure); when available shows target version, release notes link (`OpenRelease(url)`), and **Update Utterlane Desktop…** action (or **View release** for legacy CheckOnly / fallback; **Restart and update** for UpdateReady; **Cancel download** only during Downloading). Disabled update action accompanied by visible `update_disabled_reason` text. **Check for updates** shared control shown per spec in cards/shared controls, disabled only while checking or applying; manual checks stay available during active work.
  - CrispASR engine card: active version and source labels `Bundled with Utterlane`, `Installed separately`, `External engine`; status; when External explains engine is managed in Engine settings and provides no replacement action (no Update); when Bundled/Installed separately and availability target shows target version, **Update CrispASR engine…** (disabled with concrete reason while busy/operation); when `InstalledSeparately` show secondary **Use bundled engine** action; no `Update` action for check-only release, show unavailable status.
  - Two-state toggles: **Automatic update checks** (default on, explanation checks GitHub Releases and sends no personal data; applies immediately, does not start a download) and **Native update notifications** (default on, separate from recording-reminder opt-in; turning off never disables update checks). Use existing `keyboard_toggle` accessible controls.
- Confirmation dialog (`update_confirmation_dialog`): native dialog body with named title (`Update Utterlane Desktop?` / `Update CrispASR engine?`), current and target version, approximate download size (`{:.1} MB`/GB where known), component effect copy (app: quits, replaces files in current folder, restarts; engine: active work must be idle, engine restarts on next use, bundled engine fallback), release notes link, and when `!confirmation.migrations.is_empty()` a visible section immediately before the action row stating each migration `summary` as its own line followed by "Affected settings, models, vocabulary, transcripts or history will be backed up and the original data preserved." No migration warning when list empty; no hiding behind a link. Buttons: **Cancel** (default focused, id `UPDATE_DIALOG_CANCEL_ID`, Escape/close cancels, restores invoking control) and **Update Utterlane Desktop** / **Update CrispASR engine** (`UPDATE_DIALOG_CONFIRM_ID`); order Cancel then confirm; visible order in Element tree must place migration texts before action row. Use `surfaces::ordered_dialog` keyboard containment; App handles window open/close/focus in Task 18.
- Workspace banners: `ViewState.update_banners` = `update_center::BannerDisplay { app_version, engine_version }`; `chrome.rs` renders fixed banner slot **before** the existing notice/title/body with two fixed child positions (`app`, `engine`); each absent slot is `space().height(0)`, present slot is the banner panel using existing notice surface colors from `Colors` (light/dark `tint/on_tint/outline`) with text "<app/engine> update available: <version>", **Review update** action `Action::ReviewUpdate`, **Dismiss** action `Action::DismissUpdateBanner(component)`, accessible names including component/version; keyboard focus order Tab reaches buttons; insertion/removal in either slot must not shift page body widget tree state or focus (fixed slot container unchanged position; keep each slot present as zero-height placeholder). `workspace/tests.rs` add insertion/removal focus-preservation tests for both banner slots and both themes palette assertions; `surfaces/keyboard_tests.rs` add dialog keyboard containment/escape/restore tests.
- `docs/design-kit/README.md` add a concise subsection under Settings/control recipes recording Settings → Updates two-card layout/toggles, migration-bearing confirmation dialog with visibility/order/default Cancel/focus restoration, workspace banner fixed-slot pattern/button naming and accessibility, without rewriting mockup files.

- [ ] **Step 1: Write the failing test**

Add tests to `crates/iced-app/src/preferences/tests.rs`, `crates/iced-app/src/workspace/tests.rs`, `crates/iced-app/src/update_center_view.rs`, `crates/iced-app/src/surfaces/keyboard_tests.rs`:
```rust
#[test]
fn updates_section_is_before_about_advanced_stays_last_and_preferences_default_true() {
    let labels: Vec<_> = crate::preferences::view::SECTIONS.iter().map(|(_, label)| *label).collect();
    assert_eq!(&labels[labels.len()-3..], ["Updates", "About", "Advanced"]);
    assert_eq!(&labels[labels.len()-4..labels.len()-3], ["Storage & privacy"]);
    let mut prefs = Preferences::default();
    assert!(prefs.automatic_update_checks() && prefs.native_update_notifications());
    // legacy ui-preferences.json without new keys loads both true
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("ui-preferences.json"), r#"{"appearance":"system","hud_percent":100}"#).unwrap();
    let prefs = Preferences::load(root.path()).unwrap();
    assert!(prefs.automatic_update_checks() && prefs.native_update_notifications());
}

#[test]
fn confirmation_dialog_shows_all_migration_summaries_before_actions_and_cancel_is_default() {
    let confirmation = confirmation_with_migrations(&[
        ("settings-v2", "Update settings layout"),
        ("catalog-v2", "Rewrite the model catalog"),
    ]);
    let tree = update_center_view::update_confirmation_dialog(&confirmation);
    let words = surface_words(&tree);
    let first_migration = words.iter().position(|w| w.contains("Update settings layout")).unwrap();
    let second_migration = words.iter().position(|w| w.contains("Rewrite the model catalog")).unwrap();
    let backup = words.iter().position(|w| w.contains("will be backed up")).unwrap();
    let confirm = words.iter().position(|w| w.contains("Update Utterlane Desktop")).unwrap();
    assert!(first_migration < second_migration && second_migration < backup && backup < confirm);
    assert_eq!(default_focus_id(&tree), Some(update_center_view::UPDATE_DIALOG_CANCEL_ID));
    assert!(surface_words(&confirmation_with_migrations(&[])).iter().all(|w| !w.contains("will be backed up")));
    // external engine view has no Update action, managed shows Use bundled engine
    // banner inserted into laid-out focused Guide preserves heading focus; light/dark styles use palette
}
```
Add keyboard test for dialog Tab containment, Escape/cancel and invoker focus restoration; banner focus/insertion/removal for app and engine slots; both color schemes palette check; preference toggles independent persistence and error handling with unsaved draft; source labels for all three engine sources; legacy check-only shows View release not Update; UpdateReady shows Restart and update; busy reason shown with disabled Update action; `Review update`/`Dismiss` action routing.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane preferences::tests::updates_section -- --test-threads=1`
Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_center_view -- --test-threads=1`
Expected: FAIL with missing Section::Updates/view/dialog/banner types.

- [ ] **Step 3: Implement view, dialogs, banners, preference toggles and design-kit text**

Implement files listed; expose read-only label helper for tests as needed; ensure `Main`/`app.rs` compile with new Section match (`app.rs` `Action::SettingsSection` mapping `"Updates" => Section::Updates`, update `view` match `Section::Updates => ...`; add in Task 18 if not yet). Update design-kit README. Keep approved mockup unchanged.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane preferences::tests -- --test-threads=1`
Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_center_view -- --test-threads=1`
Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane workspace::tests -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/iced-app/src docs/design-kit/README.md
git commit -m "feat(iced-app): add Updates settings, confirmation dialog and banners"
```

---

### Task 17: Isolated native update notifications in `platform-actions`

**Files:**
- Modify: `crates/platform-actions/src/reminders.rs`, `crates/platform-actions/src/reminders/windows.rs`, `crates/platform-actions/src/reminders/linux.rs`, `crates/platform-actions/src/reminders/macos.rs`, `crates/platform-actions/src/reminders/macos.m`
- Modify callers: `crates/iced-app/src/app.rs` (`clear_reminders` and update sequence routing minimal in Task 18; compile fixes here), `crates/iced-app/src/preferences/reminders.rs` if enum matches updated
- Test: `crates/platform-actions/src/reminders.rs` tests (and platform cfg tests)

**Interfaces:**
- Consumes: existing reminders client/worker/command/outcome infrastructure and platform bridges.
- Produces:
```rust
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateNotice { App { version: String }, Engine { version: String },
    Both { app_version: String, engine_version: String } }
impl UpdateNotice {
    pub fn new(app_version: Option<&str>, engine_version: Option<&str>) -> Option<Self>; // each present token trimmed, 1..=64 chars, no leading/trailing space/control, no '/' or '\\'; interior spaces like "CrispASR 1.2.3" allowed
    pub fn title(&self) -> &'static str; // "Utterlane · Update available"
    pub fn body(&self) -> String; // fixed templates: "Utterlane Desktop {v} is available",
        // "CrispASR engine {v} is available", "Utterlane Desktop {a} and CrispASR engine {e} are available"
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command { RequestPermission, OpenSystemSettings, Show(Reminder), ShowUpdate(UpdateNotice) }
impl Client {
    pub fn clear_reminders(&self); // invalidates queued reminders and clears reminder notification only
    pub fn clear_updates(&self); // invalidates queued updates and clears update notification only
}
```
- `Command` drops `Copy` (use `Clone`/match by reference); keep `Reminder`/`UpdateNotice` fixed-copy safety. Worker tracks two independent epochs (`reminder_epoch`, `update_epoch`) and work variants Run/ReminderUpdate/ClearReminders/ClearUpdates: clearing reminders never invalidates or clears update notifications; clearing updates never clears reminders; `Drop` clears both via backend shutdown. Backends:
  - Linux: separate shown notification IDs per slot (`[Option<u32>; 2]`), distinct title/body fixed, `CloseNotification` only for that slot ID; `RequestPermission` probes freedesktop server.
  - macOS (`macos.m` + `macos.rs`): separate update identifier `utterlane.update.<pid>` and title; separate clear C function; `ushow` bridge accepts `request_permission` boolean and fixed body; update authorization requested only when called with `request_permission=true` (the UI passes true only when the native update-notifications preference is on and first needed); denied/blocked returns `Blocked` with no panic; recording clear removes only `utterlane.recording.<pid>`.
  - Windows: reminder and update notifications use distinct fixed titles and separate recorded balloon ownership (`Option<NoticeSlot>`); `clear_reminders` sends the empty-balloon clear only when the reminder owns the balloon, leaving an update balloon untouched; `clear_updates` only clears update ownership; no extra visible tray icon or new UI control; quiet-time/permission behavior preserved.
  - Existing reminder behaviors (hourly only, test reminder, permission query) unchanged; outcomes still `Granted/Managed/SettingsOpened/Blocked/Unavailable/Failed/Submitted`; blocked/unavailable is best-effort and callers keep in-app banner/Settings state.

- [ ] **Step 1: Write the failing test**

In `crates/platform-actions/src/reminders.rs` tests add:
```rust
#[test]
fn update_text_is_fixed_and_accepts_only_safe_version_tokens() {
    assert_eq!(UpdateNotice::new(Some("0.51.0"), None).unwrap().body(),
        "Utterlane Desktop 0.51.0 is available");
    assert_eq!(UpdateNotice::new(None, Some("CrispASR 1.2.3")).unwrap().body(),
        "CrispASR engine CrispASR 1.2.3 is available");
    assert_eq!(UpdateNotice::new(Some("0.51.0"), Some("1.2.3")).unwrap().body(),
        "Utterlane Desktop 0.51.0 and CrispASR engine 1.2.3 are available");
    assert_eq!(UpdateNotice::new(Some("0.51.0"), None).unwrap().title(), "Utterlane · Update available");
    for bad in ["", "a\nb", "path/to", "a\\b", "x".repeat(65).as_str(), " a", "a "] {
        assert!(UpdateNotice::new(Some(bad), None).is_none());
    }
}

#[test]
fn clearing_reminders_leaves_queued_and_delivered_update_notifications_alone() {
    // with_backend fake records operations; queue permission, Show(Reminder...), ShowUpdate(...);
    // clear_reminders(); assert update command still reaches backend and no ClearUpdates/update clear occurs;
    // then clear_updates(); assert reminder slot cleared only by its own clear and outcomes preserve sequence numbers.
}
```
Also test current reminder behavior still passes with new Command shape; blocked/unavailable update outcome returns from backend without panicking; Linux backend fake `call` callback tests distinct IDs/titles if extracted; Windows/macOS platform compilation tests adjusted; mac bridge separate identifiers verified by static/compile test under macOS deferred.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml reminders::tests`
Expected: FAIL with missing UpdateNotice/ShowUpdate/clear_* and non-Copy Command matches.

- [ ] **Step 3: Implement update variant and per-slot isolation**

Update reminders worker, backends and callers; preserve GPL-3.0-only license; no new dependency; use sequence numbers unchanged `(u64, Outcome)`. Coordinate with Task 18's update sequence base (`1<<32`) but keep platform-actions unaware of iced-app.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/platform-actions/src crates/iced-app/src/preferences/reminders.rs crates/iced-app/src/app.rs
git commit -m "feat(platform-actions): add isolated native update notifications"
```

---

### Task 18: Iced application runtime wiring for checks, downloads, confirmations, activation, notifications and restart

**Files:**
- Modify: `crates/iced-app/src/app.rs`, `crates/iced-app/src/main.rs` (`mod update_center_view;` if not already), `crates/iced-app/src/surfaces.rs` (dialog builder hook if needed), `crates/iced-app/src/preferences/mod.rs` (update message handling/effects if not complete in Task 16)
- Create: `crates/iced-app/src/update_runtime.rs` (pure effect-to-input mapping/helpers if useful)
- Test: `crates/iced-app/src/app.rs` tests (one boot per test), `crates/iced-app/src/update_runtime.rs` tests, `crates/iced-app/src/surfaces/keyboard_tests.rs`

**Interfaces:**
- Consumes: Tasks 9, 10, 11, 12, 13, 14, 15, 16, 17; existing App runtime/messages, `reminder_client`, Settings window opening/closing/focus restoration, `quit(bool)`/normal shutdown path (`Request::Quit`), `Update::Ready`, `surfaces::ordered_dialog`, `preferences::{Message,Effect,Section}`, `platform_actions::reminders::{Client,Command,UpdateNotice,Outcome}`.
- Produces:
```rust
// crates/iced-app/src/app.rs
Message::Update(UpdateEvent)
pub enum UpdateEvent { UserAction(update_center::UpdateUserAction), AutoCheckDue,
    CheckFinished { request: update_center::CheckRequest, outcome: update::CheckOutcome },
    AppStageProgress(update::AppUpdateProgress), AppStageFinished(Result<(update::PreparedAppUpdate, update::AppUpdateContext), update::UpdateError>),
    EngineStageProgress(update::UpdateProgress), EngineStageFinished(Result<update::StagedEngine, update::UpdateError>),
    EngineServiceResult { request_id: u64, result: Result<service::EngineSummary, service::EngineOperationError> },
    EngineSummary(service::EngineSummary), Readiness(service::UpdateReadiness),
    NotificationResult { sequence: u64, outcome: platform_actions::reminders::Outcome },
    ResultWatch(Option<update::UpdateResultRecord>),
}
// App fields additions (private)
updates: Option<update_center::UpdateCenter>, // None until runtime/root ready (boot failure keeps UI working)
update_confirm_dialog: Option<window::Id>,
update_invoker: Option<WorkspaceInvoker>,
update_sequence: u64, // starts at NOTIFICATION_UPDATE_SEQUENCE_BASE = 1 << 32
// crates/iced-app/src/update_runtime.rs
pub(crate) const NOTIFICATION_UPDATE_SEQUENCE_BASE: u64 = 1 << 32;
pub(crate) fn is_release_url(url: &str) -> bool; // https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v<safe-version> only
pub(crate) fn release_url_for(version: &str) -> String;
```
- App runtime behavior:
  - Boot constructs `UpdateCenter::new(root, PRODUCT_VERSION parsed SemVer, active EngineStatus from local_asr, initial idle readiness, prefs.automatic_update_checks(), prefs.native_update_notifications(), AppLaunchInfo { current_exe: current_exe, launch_args: raw_args, parent_pid: std::process::id(), model: selected model path from prefs/service options })`; syncs `prefs.set_update_view(center.view())` and `workspace.update_banners`; when service `Update::Ready` arrives (and after Task 14 handshake write), forwards engine summary from service? Service sends EngineSummary on startup/options; prefs observe stores; App updates center engine status; invoke `center.startup_effects(now_unix)` and execute returned effects. If runtime unavailable, update center absent and Settings Updates shows unavailable/disabled state gracefully; no panic.
  - Effect executor handles every `UpdateEffect`: `SaveState` already persisted by center (no-op); `ScheduleAutoCheck(delay)` one-shot `Task::perform(async move { tokio::time::sleep(delay).await }, |_| Message::Update(UpdateEvent::AutoCheckDue))` — no subscription added; `StartCheck` one-shot `Task::perform` on a blocking worker running `update::run_check(&ReleaseClient::github(PRODUCT_VERSION)?, &state_snapshot, installed_version, now)` mapping errors into `CheckOutcome::Failed`, then `CheckFinished`; auto checks only if prefs.enabled and current request current; manual from action or Settings button. Store state saved before task. `Notify(pending)` maps `UpdateNotice::new(pending.app_version.as_deref(), pending.engine_version.as_deref())`; if native pref true and `reminder_client` Some, allocate sequence `self.update_sequence += 1` (>= base 1<<32), call `client.request(sequence, Command::ShowUpdate(notice), platform.as_ref())`; if pref false or client unavailable mark consumed without OS call and no error banner; failed send ignored (UI banner/Settings stays).
  - `StartAppUpdate { context, package }`: Task performs `detect_installation(&context.current_exe, &context.platform)`, selects backend `select_app_backend(&PortableBackend::system(), &[], &installation, &context)` (no installer registered in product; fake installers only tests), fallback → `AppStageFinished(Err(UpdateError::Ineligible(reason)))`; else `backend.prepare(&context, &installation, &ReleaseClient::github(PRODUCT_VERSION)?, progress, &cancel)` with progress forwarded through `async_mpsc`/existing model-transfer task pattern, never blocking UI; on finish `AppStageFinished`. Backend returned with PreparedAppUpdate? For `ApplyApp` need backend used; store backend identifier in prepared and app uses `PortableBackend::system()` for activate (only backend possible); future installer backend can be selected again via ID registry in `update_runtime`. Provide `update_runtime::selected_backend()` registry helper. `ApplyApp` effect calls backend activate on a task? `activate` is fast file copy+spawn; call directly or Task::perform; if Ok → set quitting update flag and call existing `self.quit(false)` normal shutdown path (no update confirmation dialog; helper waits parent PID exit; service Quit releases capture/workers/workspace lock; App exits on Update::Quit). If activation fails → show bounded failure notice, center returns to idle/failed and drops staging. Never call `std::process::exit` directly; normal shutdown only.
  - `StartEngineUpdate { context }`: Task runs `update::stage_engine_update(&ReleaseClient::github(PRODUCT_VERSION)?, &context, progress, &cancel)` progress forwarded; finish `EngineStageFinished`. `InstallEngine` effect emitted by center on success: App sends service `Request::InstallEngine { request_id, staged_root, identity, migrations: map Update DataMigration -> desktop MigrationNotice }`; keeps center operation holding `StagedEngine` so staging dir survives; service response `Update::EngineInstallFinished` or `UseBundledEngine` response: convert `EngineSummary` to center engine status (`EngineSummary.status`), call `center.engine_install_finished(request_id, result)`; forward service `Update::EngineSummary` to center `set_engine_status` and refresh prefs/workspace/banners. `Request::UseBundledEngine` similarly request_id; validate center state managed/busy before sending; center refuses busy.
  - `Update::UpdateReadiness(readiness)`: forward `center.set_readiness(readiness)`; refresh view; if UpdateReady becomes idle only enable Restart action (never auto-apply); if work begins during download center holds after staging.
  - Confirmation UI: after handling `RequestUpdate` action if `center.view().confirmation` Some open separate dialog window via `window::open(window::Settings { ... exit_on_close_request:false, ..})` with `view(id)` rendering via `surfaces::ordered_dialog(update_center_view::update_confirmation_dialog(confirmation), id, ...)`? Use existing dialog helper exactly; store window id/invoker from Settings button/workspace action; focus Cancel default; Escape (`Message::Close`/dialog key handler) and window close dispatch `CancelConfirmation` and restore invoker/focus; Confirm dispatches `UpdateEvent::UserAction(Confirm)`. While dialog open, prevent duplicate; closing Settings or dialog cleans state. `OpenRelease` / confirmation release link validates `update::is_release_url` and opens system browser via existing `original::open`/link opener; reject others. `OpenEngineSettings` opens/focuses Settings → Engine. `ReviewUpdate` opens/focuses Settings → Updates (if Settings window exists send `Preferences(Message::Navigate(Section::Updates))`, else open settings with section updates? Existing settings open maybe `open_settings` helper; use it).
  - Workspace actions: `Action::ReviewUpdate` maps to `UpdateUserAction::ReviewUpdate`; `Action::DismissUpdateBanner(component)` maps to center dismiss (save) and sync workspace banners/prefs view; banner visible state reflects center.view().banners.
  - Preferences integration: `preferences::Message::Update(action)` -> Effect::Update(action) -> App maps `SetAutomaticChecks/SetNativeNotifications` to center.set_preferences (uses prefs-saved values; set action already saved) and adjusts one-shot schedule; CheckNow -> center.handle(CheckNow, now); RequestUpdate(component) -> center.handle; Confirm/Cancel -> dialog; CancelDownload -> center cancel token; RestartAndUpdate -> center handle; DismissBanner -> center; ReviewUpdate -> open settings Updates; OpenRelease/OpenEngineSettings/UseBundledEngine -> effects. After every center mutation `sync_update_view()` sets prefs view, workspace banners, and updates dialog window visibility (open if confirmation Some/new, close if None).
  - Reminder notification client results polling in `poll_runtime`/Tick: for each `(sequence, outcome)`: if `sequence >= NOTIFICATION_UPDATE_SEQUENCE_BASE` forward `UpdateEvent::NotificationResult` to center; else existing `prefs.reminder_result(sequence, outcome)`. `Effect::ClearDesktopReminder` changes from `client.clear()` to `client.clear_reminders()`; stop/record clear behavior unchanged. `Client` init failure keeps in-app banner/Settings.
  - One-shot post-handshake result watch: in Task 14 boot stored `handshake_was_present`; on `Update::Ready` after writing handshake spawn single `Task::perform` sleeping ~300 ms then polling `take_result_record(app_data)` every 100 ms up to 2 s, returning `UpdateEvent::ResultWatch(Option<UpdateResultRecord>)`; on record show `result_notice` in workspace notice (bounded), on None do nothing; no subscription. On startup with old-app rollback notice from Task 14 already in workspace notice.
  - Tests: pure `update_runtime` tests for release URL allowlist (`is_release_url` accepts only `https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v<safe-version>` and rejects other host/scheme/newlines), status/effect mapping; one-boot App tests: confirmation dialog Escape cancels and restores invoker focus; banner Review update opens Settings Updates; busy engine/app update action disabled reason; toggles effect updates center view/schedule; UpdateReady with busy work does not request Quit and Restart disabled until idle, then Restart calls normal quit path (assert Request::Quit sent not direct exit; use existing fixture request channel); opening/closing confirmation restores focus; notification sequence routing (update sequence not passed to reminder pending); normal App idle subscription count unchanged (no new periodic subscription for checks).

- [ ] **Step 1: Write the failing test**

Create `crates/iced-app/src/update_runtime.rs` tests/helpers and add to `crates/iced-app/src/app.rs`:
```rust
#[test]
fn update_confirmation_cancel_restores_invoker_and_ready_state_never_quits_during_work() {
    let (mut app, _) = boot_test_app(); // existing temp-dir options pattern, one boot
    // seed center fixture state via test helper: app/engine update available, work busy
    open_update_confirmation(&mut app, UpdateComponent::App);
    let dialog = app.update_confirm_dialog.unwrap();
    let _ = app.update(Message::Close(dialog)); // Escape/close path
    assert!(app.update_confirm_dialog.is_none());
    assert!(app.prefs.update_view().confirmation.is_none());
    // Using the existing dialog-focus test pattern, assert the invoking control regains its focus ring.
    // busy UpdateReady: Restart action leaves operation ready and sends no Request::Quit
    // idle Restart: sends Request::Quit through normal Runtime and sets quitting only after service confirmation
}

#[test]
fn updates_reject_non_repository_release_urls_and_route_update_notification_sequences_apart() {
    assert!(is_release_url("https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0"));
    for bad in ["http://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0",
                "https://example.invalid/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0",
                "javascript:alert(1)"] { assert!(!is_release_url(bad)); }
    assert!(NOTIFICATION_UPDATE_SEQUENCE_BASE > u32::MAX as u64);
}
```
Add remaining tests described above; keep one boot per test case.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_runtime -- --test-threads=1`
Expected: FAIL with missing runtime types/functions.

- [ ] **Step 3: Implement runtime wiring and effects**

Implement App fields/messages/effects/tasks, dialog open/close/focus, preferences action handling, notification dispatch/routing, update-ready/restart normal quit path, startup check/result watch, workspace banner sync. Use `tokio::time::sleep` inside one-shot tasks only; do not add a constantly waking subscription. Keep all update work off capture/transcription paths; no UI blocking on network/download.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_runtime -- --test-threads=1`
Run: `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane update_confirmation_cancel -- --test-threads=1`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/iced-app/src
git commit -m "feat(iced-app): wire update center tasks, dialogs and notifications"
```

---

### Task 19: Release metadata, package layout, engine archives and local build recipes

**Files:**
- Create: `native/release-update.json`, `scripts/release_update_metadata.py`
- Modify: `scripts/package_windows.py`, `scripts/package_unix.py`, `scripts/build_release.py`, `scripts/build_unix_release.py`
- Test: `tests/test_release_update_metadata.py`, `tests/test_package_windows.py`, `tests/test_package_unix.py`, `tests/test_build_release.py`, `tests/test_unix_build_recipe.py`

**Interfaces:**
- Consumes: existing packager constants, pin values (`package_unix.CRISPASR_REVISION`, `GGML_REVISION`, workflow env), existing package/layout tests; Task 1/Task 3 JSON schemas; no new Python deps (stdlib only).
- Produces:
```python
# native/release-update.json
{"schema": 1, "engine_min_app_version": "0.51.0", "platforms": {
  "windows-x64": {"app": [], "engine": []}, "linux-x64": {"app": [], "engine": []},
  "macos-arm64": {"app": [], "engine": []}, "macos-x64": {"app": [], "engine": []}}}
# scripts/release_update_metadata.py
ENGINE_SCHEMA = 1
def engine_id(crispasr_revision: str, ggml_revision: str) -> str
def normalize_engine_version(raw: str) -> str
def load_release_metadata(path: Path) -> dict  # validates schema 1, all 4 platforms, valid/unique migration entries, min_app_version SemVer
def build_engine_identity(engine_root: Path, platform: str, version: str, crispasr_revision: str,
    ggml_revision: str, metadata: dict) -> dict
def write_engine_identity(engine_root: Path, identity: dict) -> Path
def verify_engine_identity(engine_root: Path, identity: dict) -> None
def engine_archive_name(engine_id_value: str, platform: str) -> str
def create_engine_archive(engine_root: Path, output_dir: Path) -> tuple[Path, int, str]  # (path, bytes, sha256)
def read_engine_archive_identity(archive: Path) -> tuple[dict, int, str]
def update_manifest_name(version: str) -> str
def build_update_manifest(staged_dir: Path, version: str, tag: str, source_commit: str, metadata: dict) -> dict
def write_update_manifest(staged_dir: Path, version: str, tag: str, source_commit: str, metadata_path: Path) -> Path
def verify_update_manifest(staged_dir: Path, version: str, tag: str, source_commit: str, metadata: dict) -> None
```
- `engine.json` layout: generated at engine root (`engine_root/engine.json`) with `crispasr/` beneath; inventory lists every regular file under `crispasr/` recursively (engine binaries/libraries/workers/tiers/notices), excludes `engine.json` itself, uses POSIX relative paths, `bytes`, lowercase `sha256`, and on Unix `mode` (`0o755`/`0o644` actual executable mode); rejects symlinks/links/`.gguf`/empty trees; `version` normalized single line; `min_app_version` from metadata validated as SemVer and `<=` the target release version being packaged; `engine_id` formula equal Rust Task 1. Engine archives `Utterlane-CrispASR-<engine_id>-<platform>.zip` (Windows) / `.tar.gz` (Unix) have single top-level root `Utterlane-CrispASR-<engine_id>-<platform>/` containing `engine.json` and `crispasr/...`; Windows archive includes all three tiers/notices (already staged `crispasr/`), Unix includes its single engine tree and `crispasr/LICENSE.txt`/`crispasr/THIRD_PARTY_NOTICES.txt`; write atomically via temp file+rename (no overwrite), verify archive contents/modes/no weights and identity inventory on read; `read_engine_archive_identity` rejects duplicate/case-collision/traversal/absolute/link/special entries and `.gguf` without extracting.
- `package_windows.py`: add required `--updater` path, `--engine-version`, `--crispasr-revision`, `--ggml-revision`, `--update-metadata` (default `REPOSITORY_ROOT/native/release-update.json`). Required package files add `utterlane-updater.exe` beside `utterlane.exe` and generated `engine.json` at package root; `engine.json` content generated from staged `crispasr/` engine tree and metadata/pins; preflight validates updater regular non-link executable and input metadata/pins; package manifest includes both new files; `verify` validates engine.json matches staged `crispasr` files and metadata; package build writes `Utterlane-CrispASR-<engine_id>-windows-x64.zip` into output dir alongside app package/ZIP and prints/receipts it. Tests update REQUIRED/Artifacts fixture to include updater/engine.json/metadata and assert `engine.json` inventory hashes/modes, archive roundtrip, no `.gguf` (planted engine or package weight refused), wrong/missing updater/meta/pins refused, no output on refusal.
- `package_unix.py`: payload now requires `utterlane-updater` executable, `engine.json`, and `crispasr/LICENSE.txt` + `crispasr/THIRD_PARTY_NOTICES.txt`; `EXECUTABLES` adds `utterlane-updater`; macOS target path maps engine.json/updater under `Utterlane.app/Contents/MacOS/`; `assemble` verifies engine identity inventory against payload `crispasr/` files and metadata/pins, includes engine.json/updater in tar/manifest with modes, creates `Utterlane-CrispASR-<engine_id>-<platform>.tar.gz` alongside app archive via shared helper, refuses `.gguf`/links/wrong modes; `verify` checks new required files and engine.json inventory against archive contents; tests updated for new `stage()` files and new assertions, mode/weight/identity refusal.
- `build_unix_release.py`: `build_rust_and_hud` builds `utterlane-updater` via cargo (add to cargo vendor sync list and license index; copy to payload), `build_engine` copies `LICENSE`/`THIRD_PARTY_NOTICES` into `payload/crispasr/` and captures normalized `crispasr --version` (native runner) for engine identity; `build` loads metadata, writes `payload/engine.json`, runs `package_unix.assemble`, and outputs engine archive in output dir; `record_sources` keeps pins unchanged and updates receipt manifest expectations/tests. `build_release.py`: Windows build plan builds/receipts `utterlane-updater.exe` via build_scratch lane, generates engine.json from staged engine tree before packaging, requires updater, outputs engine archive, records its bytes/SHA-256/pin identity in existing release receipt; tests update planned steps/expected outputs/verification flags; keep engine pins unchanged and no model weights.
- `native/release-update.json` is checked in with `engine_min_app_version` set to the first update-center release, expected `0.51.0` (not `0.50.0`, which predates managed engine updates); raise it only when resolver/speech-worker protocol or engine-layout compatibility changes. Keep migration declarations empty until a migration ships; maintainers edit platform `app`/`engine` lists to match deployed migration registry declarations. `release_update_metadata.load_release_metadata` rejects malformed/non-SemVer `min_app_version`, unknown platforms, duplicate/invalid migration entries and any floor older than the first update-center release; packagers validate the floor against the target release version being packaged (tests use `0.51.0`). Tests pin exact engine_id/hash formulas and cross-check Python/JSON schema with the Rust fixture.

- [ ] **Step 1: Write the failing test**

Create `tests/test_release_update_metadata.py`:
```python
class ReleaseUpdateMetadataTests(unittest.TestCase):
    def test_engine_identity_archive_and_manifest_match_contract(self):
        identity = metadata.build_engine_identity(engine_root, "windows-x64", "CrispASR 1.2.3",
            CRISPASR_REVISION, GGML_REVISION, metadata.load_release_metadata(METADATA))
        self.assertEqual(identity["engine_id"], "crispasr-c6f65f1146d8-ggml-b2c04a757044")
        self.assertEqual(identity["schema"], 1)
        self.assertEqual(identity["files"], sorted(identity["files"], key=lambda e: e["path"]))
        # archive single root, exact files, modes, no .gguf; reading back matches identity
        # build_update_manifest from staged fixture assets contains exact sizes/hashes and migration lists from metadata

    def test_metadata_rejects_bad_platforms_semver_versions_migrations_and_weights(self):
        for mutate in (...):
            with self.assertRaises(ValueError): metadata.load_release_metadata(bad_path)
        # engine archive with .gguf/symlink/traversal/duplicate refused
```
Update package tests: expected package file set includes `utterlane-updater(.exe)`/`engine.json`; missing each refused; engine identity mismatch/hash tamper refused; engine archive emitted/verified; `.gguf` in engine tree refused; Unix modes 755 for updater/engine executables and 644 for engine.json; MacOS target paths. Update build recipe/release tests for updater build steps, engine.json/archive outputs, pinned revisions unchanged.

- [ ] **Step 2: Run test to verify it fails**

Run: `python -B -m unittest tests.test_release_update_metadata tests.test_package_windows tests.test_package_unix tests.test_build_release tests.test_unix_build_recipe`
Expected: FAIL with missing module/CLI args/required files/engine archives.

- [ ] **Step 3: Implement metadata module, packagers and build recipes**

Implement `release_update_metadata.py` and `native/release-update.json`; update packagers and build recipes; keep pins unchanged; wire new CLI args through fixtures/tests; ensure no packaging run downloads anything or writes outside output/stage dirs.

- [ ] **Step 4: Run test to verify it passes**

Run: `python -B -m unittest tests.test_release_update_metadata tests.test_package_windows tests.test_package_unix tests.test_build_release tests.test_unix_build_recipe`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add native/release-update.json scripts/release_update_metadata.py scripts/package_windows.py scripts/package_unix.py scripts/build_release.py scripts/build_unix_release.py tests/test_release_update_metadata.py tests/test_package_windows.py tests/test_package_unix.py tests/test_build_release.py tests/test_unix_build_recipe.py
git commit -m "feat(release): package updater, engine identity and engine archives"
```

---

### Task 20: 15-asset verification, release workflows, CI wiring and release documentation

**Files:**
- Modify: `scripts/release_asset_set.py`, `.github/workflows/desktop-release.yml`, `.github/workflows/desktop-unix.yml`, `.github/workflows/desktop-ci.yml`
- Modify: `tests/test_release_asset_set.py`, `tests/test_build_release.py` if workflow/asset expectations live there
- Modify: `docs/release-packaging.md`, `docs/release-packaging-unix.md`, `docs/release-build.md`
- Test: `tests/test_release_asset_set.py`, `tests/test_update_release_workflow.py` (new static workflow test)
- Modify: `scripts/release_update_metadata.py` (add `generate` CLI subcommand used by the publish job)

**Interfaces:**
- Consumes: Task 19 `release_update_metadata` functions and engine archives/updater packaging; existing release asset verifier and native manifests; existing workflow jobs/artifact names.
- Produces:
```python
# scripts/release_asset_set.py
# new CLI arg on verify/attach: --update-metadata PATH (default native/release-update.json)
def expected_assets(staged: Path, version: str, source_commit: str, metadata: dict) -> dict[str, dict]: ...
def verify_set(args) -> dict[str, dict]: ... # exact 15 assets: 1 Windows app zip, 3 Unix runtime tar.gz, 3 Unix sources tar.gz,
    # 3 Unix release manifests, 4 engine archives, 1 update manifest; rejects missing/extra/unsafe/gguf
def generate_manifest(args) -> Path: # calls release_update_metadata.write_update_manifest into staged dir
def attach(args, assets) -> None: ... # existing draft resolution/upload/readback for all 15, verifies reported size/sha256
```
- `release_asset_set.verify_set` must generate/validate update manifest content from actual staged app archives and engine archives + metadata (`release_update_metadata.verify_update_manifest` or parse and compare `build_update_manifest`), validate exact asset name set (no extra files in staged dir, no symlinks), check engine archive `engine.json` identity/revisions/engine_id match pins (`package_unix.CRISPASR_REVISION`/`GGML_REVISION` and Windows workflow must match; validate manifest engine entry matches archive), check Windows app args bytes/sha + Unix manifest identity/size/hash and pinned files existing, include `.gguf` refusal before hashing, reject manifest referencing missing/mismatched size/hash or extra engine/app assets, and allow `attach` only the verified 15 set with readback of reported GitHub `size` and `digest == sha256:<...>`; `release_update_metadata.py` CLI gets `generate` subcommand (Task 19 could add CLI; this task wires and tests it). Publish job runs `python3 -B scripts/release_update_metadata.py generate --staged ... --version "$VERSION" --tag "$GITHUB_REF_NAME" --source-commit "$GITHUB_SHA" --metadata native/release-update.json` before `release_asset_set.py attach ... --update-metadata native/release-update.json`.
- Workflows: `desktop-release.yml` Windows job builds `utterlane-updater.exe` (`cargo build --release --locked --manifest-path crates/updater/Cargo.toml --bin utterlane-updater`), captures normalized baseline `crispasr.exe --version` as engine version, passes `--updater`, `--engine-version`, `--crispasr-revision "$CRISPASR_REVISION"`, `--ggml-revision "$CRISPASR_GGML_REVISION"` to `package_windows.py`; uploads ZIP + engine archive; publish job downloads both artifacts and runs manifest generation + attach with metadata. `desktop-unix.yml` artifacts already include engine archive from `build_unix_release.py`; ensure workflow passes metadata/pins and `verify_unix_runtime`/manifest tests updated if outputs list changes; artifact glob includes engine archive. `desktop-ci.yml` adds `cargo test --locked --manifest-path crates/update/Cargo.toml` and `crates/updater/Cargo.toml`, adds new Python test modules (including `tests.test_release_update_metadata` and workflow test), keeps per-test-process rules for app/headless and iced-app, and adds `crates/updater` build/test lane; release workflow tests step adds update/updater crates. Keep engine pins unchanged in workflow env/Unix constants; tests assert pin consistency across `desktop-release.yml` env, `package_unix.py` constants and engine manifests.
- Documentation: update `docs/release-packaging.md` (package contents include `utterlane-updater`, `engine.json` at root; engine archive and update manifest; verification/attach 15 assets; commands), `docs/release-packaging-unix.md` (engine archive, notices inside crispasr, engine.json, updater, metadata), `docs/release-build.md` (updater build, engine version capture, engine.json and engine archive outputs/receipts, no model weights, pins unchanged; current release publication/full packaging remain operator gates). No mockup changes.

- [ ] **Step 1: Write the failing test**

Update `tests/test_release_asset_set.py` fixture setup to stage 15 assets including 4 engine archives with `engine.json` derived from pinned revisions and generated update manifest using metadata; tests assert:
```python
result = self.check()
self.assertEqual(result.returncode, 0, result.stderr)
assets = json.loads(result.stdout)
self.assertEqual(len(assets), 15)
self.assertIn(f"Utterlane-CrispASR-{engine_id}-windows-x64.zip", assets)
self.assertIn(f"Utterlane-Desktop-{VERSION}-update.json", assets)
```
Add cases: missing each engine archive/update manifest rejected; extra unrelated staged file rejected; manifest wrong size/hash/engine_id/revisions rejected; `.gguf` staged/name rejected; update manifest missing/mismatched engine/app entries rejected; `attach` uses numeric draft ID/readback for all 15 (existing test adjust); metadata migrations appear in generated manifest app/engine entries. Add workflow static test to verify updater build/package args, generate-before-attach, pins unchanged, update/updater test steps and Python modules in CI, Windows artifact includes both archives. Update existing tests with old count 10 and required files accordingly.

- [ ] **Step 2: Run test to verify it fails**

Run: `python -B -m unittest tests.test_release_asset_set tests.test_update_release_workflow`
Expected: FAIL with count 10/unknown manifest/metadata/missing workflow steps.

- [ ] **Step 3: Implement verifier, workflows and docs**

Implement `release_asset_set` exact-set/manifest verification and attach, update workflows/CI, update docs. Do not change engine pins. Do not run workflows or publish.

- [ ] **Step 4: Run test to verify it passes**

Run: `python -B -m unittest tests.test_release_asset_set tests.test_update_release_workflow`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add scripts/release_asset_set.py scripts/release_update_metadata.py .github/workflows/desktop-release.yml .github/workflows/desktop-unix.yml .github/workflows/desktop-ci.yml tests/test_release_asset_set.py tests/test_update_release_workflow.py tests/test_build_release.py docs/release-packaging.md docs/release-packaging-unix.md docs/release-build.md
git commit -m "feat(release): verify 15-asset update releases and wire workflows"
```

---

### Task 21: Local fixture end-to-end tests, feature handoff and final verification

**Files:**
- Create: `crates/update/tests/release_flow.rs`, `tests/test_update_fixture_swap.py`
- Create: `docs/wrap-ups/handoffs/update-center.md`
- Modify: `tests/test_package_windows.py` / CI only if fixture test needs registration
- Test: `crates/update/tests/release_flow.rs`, `tests/test_update_fixture_swap.py`, all focused suites listed below

**Interfaces:**
- Consumes: all prior tasks; `UpdateCenter` and `update` public APIs; built `utterlane-updater` binary for Windows fixture test (from an isolated local build, supplied via `UTTERLANE_UPDATER` environment variable; test skips when unset/non-Windows and reports deferred path).
- Produces:
```rust
// crates/update/tests/release_flow.rs (fixture-only; no live network)
// Starts a local HTTP fixture release server, serves latest-release JSON, update manifest and app/engine archives,
// runs run_check -> compute_availability -> stage_engine_update (rustc-compiled fixture prober) and PortableBackend::prepare
// against temporary install/app-data dirs (FakeStorageProbe + FakeSpawner), then PortableBackend::activate
// records the helper command and proves pending migrations JSON + staged payload + cleanup; asserts no live URL.
```
- `tests/test_update_fixture_swap.py` (Windows end-to-end fixture, `skipUnless(sys.platform == "win32" and os.environ.get("UTTERLANE_UPDATER"), ...)`): creates temporary fixture install root containing a compiled fixture old app executable + real `utterlane-updater.exe` + staged fixture new payload from a fixture release archive (built in test zip), runs the real helper with a parent fixture process that exits after a short delay, new fixture executable writes the handshake marker from env; asserts install path swapped, new app launched with original args recorded, result record `updated/success`, backup cleaned after grace; then failure fixture (new app exits without handshake or lock file prevents rename) asserts install restored byte-for-byte, old app relaunched with original args, result `rolled_back`, backup/data preserved, no path outside temp dirs modified. Linux/macOS native swap execution is documented as deferred/untested on this host.
- `docs/wrap-ups/handoffs/update-center.md`: record architecture, files/boundaries, exact behavior and invariants (explicit confirmation, migration disclosure/backup/rollback, external engine precedence, backend boundary with fake installer only/no installer framework, no engine pin changes, unsigned trust model, root/read-only safety, fixed banner slots), verification commands and observed results (only actual runs), Linux/macOS native untested paths with return trigger, Linux hash-bound HUD re-pairing inherited boundary, Windows full release packaging/publication left to operator gate.

- [ ] **Step 1: Write the failing fixture tests**

Create `crates/update/tests/release_flow.rs` with the local fixture release flow test above (asserting check finds app+engine availability, manifest/migration notices present, engine stage probe called, portable prepare/activate writes pending migrations before spawn and leaves no partial staging, cancelled flow cleans up); create `tests/test_update_fixture_swap.py` with the Windows fixture swap/rollback assertions (SKIP expected when `UTTERLANE_UPDATER` unset). Run:
`cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test release_flow`
Expected: FAIL/compile missing test helpers or assertions.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --locked --offline --manifest-path crates/update/Cargo.toml --test release_flow`
Run: `python -B -m unittest tests.test_update_fixture_swap`
Expected: FAIL before implementation/test helpers exist; on this non-Windows/unset-binary host the Python test reports SKIP as the documented deferred native path.

- [ ] **Step 3: Implement fixture tests and handoff**

Add the fixtures/helpers without production changes (fix any real defect found in the owning task with its focused test first); write handoff with actual evidence and deferred scope.

- [ ] **Step 4: Run the final focused verification lane**

Use the project build-scratch wrapper with a conservative 16 GiB admission (`--peak-bytes 17179869184`, replace with a measured peak when available), keeping Cargo locked/offline:
- `python -B scripts/build_scratch.py run --peak-bytes 17179869184 -- test --locked --offline --manifest-path crates/local-asr/Cargo.toml`
- `python -B scripts/build_scratch.py run --peak-bytes 17179869184 -- test --locked --offline --manifest-path crates/update/Cargo.toml`
- `python -B scripts/build_scratch.py run --peak-bytes 17179869184 -- test --locked --offline --manifest-path crates/updater/Cargo.toml`
- `python -B scripts/build_scratch.py run --peak-bytes 17179869184 -- test --locked --offline --manifest-path crates/desktop/Cargo.toml --test migration`
- `python -B scripts/build_scratch.py run --peak-bytes 17179869184 -- test --locked --offline --manifest-path crates/platform-actions/Cargo.toml`
- `python -B scripts/build_scratch.py run --peak-bytes 17179869184 -- test --locked --offline --manifest-path crates/app/headless/Cargo.toml --lib` (keep CI per-test-process isolation for Windows if batch instability; run focused `update_tests`/`shutdown_tests` first)
- `python -B scripts/build_scratch.py run --peak-bytes 17179869184 -- test --locked --offline --manifest-path crates/iced-app/Cargo.toml --bin utterlane` (run individual tests per process in the Windows CI lane as existing; focused update tests locally first)
- `python -B -m unittest tests.test_release_update_metadata tests.test_release_asset_set tests.test_package_windows tests.test_package_unix tests.test_build_release tests.test_unix_build_recipe tests.test_verify_unix_runtime tests.test_update_release_workflow tests.test_update_fixture_swap`
- Build updater in an isolated lane `cargo build --locked --offline --release --manifest-path crates/updater/Cargo.toml --bin utterlane-updater` (build-scratch), then on Windows run `UTTERLANE_UPDATER=<built path> python -B -m unittest tests.test_update_fixture_swap`; record exact evidence and untested Linux/macOS paths in the handoff. Expected: all listed suites PASS (skips only the documented Windows-required/native-unset cases), no live network calls.

- [ ] **Step 5: Commit**

```bash
git add crates/update/tests/release_flow.rs tests/test_update_fixture_swap.py docs/wrap-ups/handoffs/update-center.md
git commit -m "test(update): add fixture release flow and update-center handoff"
```

