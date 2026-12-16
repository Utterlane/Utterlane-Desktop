# Import progress, import options and per-file Meeting

**Status:** The native import options window and the per-file Meeting integration are implemented on `feat/import-queue-progress-speakers`. The Windows local test builds pass for the desktop crate, the controller and the Iced application. This milestone awaits lead acceptance; no merge, push, tag, release or version bump occurred.

## What is connected

- [Import options window](../../design-kit/README.md#imports-and-history): **Add audio files** and **Add folder** open a separate centered, resizable native window with the shared animated **Off/On** switch and an extensible options column. Default is **Off**; **On** requires a selected speaker model. One selection uses one batch choice. **Cancel**, window close and Escape start no job and restore the invoking import control.
- [Controller import flow](../../../crates/app/src/service.rs): `ImportWithOptions` carries the batch speaker choice; `SetImportMeeting` changes one file's waiting or recognizing `ImportAttempt` without touching neighboring jobs. Speaker failure reports only optional labels and keeps the plain transcript. Turning Meeting off before recognition completes discards the label request.
- [Desktop import labels](../../../crates/desktop/src/transcription.rs): the accepted whole-file word clock is kept in bounded memory on the active attempt regardless of retention. `run_import_speaker_labels` uses it when it binds the whole plain transcript; a missing, partial or stale clock starts one fresh timed pass over the verified original. A differing fresh transcript cannot replace a retained plain result. Publication is serialized with Cancel and Meeting changes through `ImportAttempt::publish_import_labels`. With text retention off, labels and timing stay in controller memory only; no History row, timing asset, label file or worker lock file is written.
- [Desktop timing collection](../../../crates/desktop/src/transcription/import_recovery.rs): resident WAV and media routes report measured decoded windows and retain timing in memory even when text retention is off, instead of skipping timing collection. The existing shared progress meter and queue ETA are fed by these measured windows.
- [Imports and History](../../../crates/iced-app/src/surfaces/library.rs): both surfaces render the same active import row with measured decoded duration, percentage/bar, per-file ETA, conditional aggregate queue ETA and the per-file **Meeting** switch beside **Cancel**. Session-only import detail displays optional labels without claiming History retention.
- [Design kit](../../design-kit/README.md): records the native import options window and per-file Meeting row while keeping the approved browser mockup identifiable as the earlier baseline.

## Evidence (2026-12-16)

Built with Rust/Cargo 1.100.1 through the project-local allocator at `%LOCALAPPDATA%\UtterlaneDesktop\build-scratch` (`S:\` mapping), locked and offline Cargo, with the local `rust-lld` workaround for MSVC `link.exe` long artifact paths. All accepted batch receipts are retained intentionally with the build target.

| Target | Result | Receipt |
| --- | --- | --- |
| Desktop library tests (`crates/desktop`) | 131 passed, 9 ignored. Includes import-attempt publication guards, whole-clock validation and progress/ETA tests. | `S:\lanes\7796abc86d66e0bf010864a0354d87d3b22f24e9efbac4405a1a2165f42b99d0\53c60b027f994225806f5fc252f65036.json` |
| Controller library tests (`crates/app/headless --lib`) | 127 passed, 8 ignored. Includes four queue tests, import and Meeting failure-isolation tests, retention-off History check and shutdown tests. | `S:\lanes\5b3823596c2cf33291704febd2c6c35a6713df8c97e259fc502846e59ec8ff27\d21a2ca0e4244c7b93ef3175e5f39bc1.json` |
| Standalone protocol integration test (`--test public_protocol`) | 1 passed, no warnings. | `S:\lanes\4de991a5e8ad3ad4bb4274c8743da14c2a018c556dc4eb86dc2eaba1e68c7c55\49bfaff7a8fa49288ad81d59fdaec19e.json` |
| Iced application tests (`crates/iced-app --bin utterlane`) | 212 passed, 1 ignored. Includes 23 keyboard tests, the import options window test, the per-file Meeting row test, session-only labels and the Save As/transcript name regression tests. | `S:\lanes\13f07e5dbd33b81d027bb71f4cc9f6ee47e608364446ae6f61e7bedc419546dc\2e0a41319a8642f889ccb30dc80d9ec8.json` |

## Remaining checks

- Interactive native Windows checks remain manual: opening the import options window from both import buttons, resizing, both system color schemes, Tab containment, focus restoration and window close through Escape/title bar.
- The real supervised V2 speaker worker with a real selected speaker model, a real resident speech worker and a real long decoder workload remain unrun; the executed tests use synthetic decoders and the existing speaker failure path. The untimed fresh-pass path is verified by failure isolation and clock/attempt guards, not by a packaged resident model.
- Linux and macOS test runs remain required for Desktop testing; only Windows was executed here.

**Confirmed defects:** No new defect was established by the executed tests. The earlier missing import options action and Meeting integration are now implemented.

**Open unknowns:** Real-model speaker labels and measured long-work ETAs on packaged Windows, Linux and macOS bundles; manual native window verification. Earlier exploratory allocator batches and the old `C:\utl-scratch` state remain untouched.
