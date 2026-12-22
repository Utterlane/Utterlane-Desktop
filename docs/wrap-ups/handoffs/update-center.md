# Update center implementation handoff

## Status

This worktree (`openchamber/update-center`) contains the completed, tested core of the update center (Tasks 1-13 of the approved plan). The Iced UI/runtime integration (Tasks 14-18), platform update notifications (Task 17), release pipeline/scripts (Tasks 19-20), and the final end-to-end fixture/release-flow suite (Task 21) are **not implemented** in this handoff. The work stopped before those layers because the remaining implementation and native Iced/full-suite build budget exceeded this session's available context. No placeholder UI or unreviewed release script was committed to imply those layers exist.

## Completed layers and evidence

All commands ran locked and offline in build-scratch lanes; focused tests were also re-run in a warm scratch target after the final code commit. No live GitHub calls, dependency downloads, engine pin changes, model weights, tags or release publication were made.

| Task | Layer | Commits | Focused evidence |
| --- | --- | --- | --- |
| 1 | `local-asr::engine` identity/inventory schema and verification | `4194f97` | `cargo test --manifest-path crates/local-asr/Cargo.toml --test engine_identity` → 4 passed |
| 2 | Active managed engine resolver, fallback, active speaker/resident paths, diagnostics | `0f0226f` | `crates/local-asr` `engine_resolution` → 5 passed; `cpu::` lib → 9 passed; desktop and app/headless `cargo check` passed |
| 3 | `crates/update` manifest model, migrations, SemVer, cancel and errors | `8a4f9f1` | `--test model` → 3 passed |
| 4 | Strict ZIP/tar.gz planning, extraction, payload verification and free-space probe | `941d11c` | `--test archive` → 2 passed |
| 5 | Backed-up transactional user-data migration coordinator | `6f19f37` | desktop `--test migration` → 7 passed |
| 6 | Bounded GitHub release client and verified downloader with local fixture transport | `1a36059` | `--test client` → 6 passed |
| 7 | Persisted update state, availability projection, deduplication and 24-hour schedule | `a265b33` | `--test state` → 6 passed |
| 8 | Managed engine store, switch gate, controlled resident stop and staged engine probe | `464a824` | `--test engine_activation` → 4 passed |
| 9 | Service readiness, engine install/switch handlers and engine summaries | `4d6f70e` | app/headless `--lib update_tests -- --test-threads=1` → 4 passed |
| 10 | Engine archive staging, verification and bounded probe orchestration | `c8702cf` | `--test engine_update` → 4 passed |
| 11 | `AppUpdateBackend` boundary, installation detection and fake installer selection | `f359fa5` | `--test installation` → 1 passed; `--lib backend::tests` → 3 passed |
| 12 | Portable app staging/verification, pending migration declaration and storage/spawner probes | `c9053f5` | `--test portable` → 3 passed |
| 13 | `crates/updater` portable swap helper, result record and launch contract | `f2fb602` | `crates/updater` lib/swap → 1 + 3 passed; update `--test helper` → 2 passed |

Final warm combined confirmation run in this session:
- `crates/update` full test suite: model 3, archive 2, client 6, state 6, engine_update 4, helper 2, installation 1, portable 3, backend unit 3, doc tests 0; all passed.
- `crates/updater` full suite: lib 1, swap 3; all passed (real swap, startup-exit rollback, parent timeout, missing payload rollback).
- `crates/desktop --test migration`: 7 passed.
- `crates/app/headless --lib update_tests -- --test-threads=1`: 4 passed.
- `crates/local-asr` engine_identity 4, engine_resolution 5, engine_activation 4 passed.

The `tests/support` fixture server sets accepted sockets back to blocking mode to avoid flaky Windows `ConnectionAborted` failures under build-scratch paths. The portable staging download uses short internal archive names (`archive.zip`/`archive.tar.gz`) to stay under Windows `MAX_PATH` inside scratch lanes. The engine probe canonicalizes the staged executable before both version and dry-run compatibility probes.

## Invariants implemented and preserved

- Explicit confirmations, no silent download/install/relaunch: update state and client only discover and stage; apply paths require explicit caller actions; engine activation is gated and blocked while recording/finalization/speaker/import work is active.
- No user-data deletion: migration coordinator snapshots affected paths under `backups/<timestamp>-<version>/`, journals, applies to a private workspace copy, publishes atomically, restores on failure/interruption and keeps backups. Pending migrations are declared metadata and never inferred from code.
- External engine precedence: `settings.engine` remains authoritative; managed resolution does not replace explicit external paths. `Use bundled engine` only clears a managed pointer and preserves referenced/pending job engine directories.
- Portable/installer boundary: `AppUpdateBackend` and backend selection are in place; only a fake installer backend exists in tests. No installer framework/toolchain was added.
- Roots, links and weights: root paths, traversal, symlinks/reparse points, duplicate/case-colliding entries, unsafe archive modes and `.gguf` files are rejected across engine, app, migration and helper paths.
- Engine pins unchanged; no model weights or release artifacts were added.

## Not implemented / open blockers

- **Tasks 14-18:** `crates/iced-app/src/update_startup.rs`, `update_center.rs`, `update_center_view.rs`, `update_runtime.rs`, Settings → Updates section, confirmation dialog with migration summaries, fixed-slot workspace banners and the full runtime effect/task loop are not present. `App::boot` does not yet call startup migrations, write the post-boot handshake, consume update result records or configure the managed engine root before Preferences load. Callers of `Update::EngineSummary`/`Update::UpdateReadiness` in Iced are not wired.
- **Task 17:** `platform-actions` has no `UpdateNotice`/`ShowUpdate`/`clear_reminders`/`clear_updates` variant or per-slot native notification isolation.
- **Tasks 19-20:** `native/release-update.json`, `scripts/release_update_metadata.py`, packager/updater/engine.json/engine archive changes, 15-asset verifier/workflows and release docs are absent.
- **Task 21:** `crates/update/tests/release_flow.rs` and `tests/test_update_fixture_swap.py` end-to-end fixture tests are absent, along with the full final focused lane (iced-app, platform-actions, Python suites, updater binary built via build-scratch and `UTTERLANE_UPDATER` fixture run).

The Iced application, desktop/app integration build after the final Task 13 changes, Linux/macOS native paths and release packaging/publication remain unverified/deferred. In particular, Windows native update swapping has direct helper fixture coverage, while Linux/macOS swap, notification bridges and full release packaging are untested on this host.

## Return triggers

1. Implement Iced startup/update-center/UI/runtime wiring (Tasks 14-18) before claiming a usable in-app update center.
2. Add isolated native update notifications and test platform backends independently of UI (Task 17).
3. Add release metadata, packager/updater/engine archives, 15-asset verification and workflow wiring (Tasks 19-20) before any release publication.
4. Add local fixture release-flow and real updater-binary swap/rollback tests (Task 21), then run the plan's full locked/offline focused lane.

## Local temporary artifacts

Scratch wrappers were used at `C:\Users\33632\AppData\Local\Temp\oc` (22 batches closed), `oc2` and `oc3` (remaining own batches must be closed with matching `--scratch`). A manual warm iteration target remains at `C:\Users\33632\AppData\Local\Temp\oc2\iter-target` and is reported for manual cleanup; it is not a source or accepted release store.
