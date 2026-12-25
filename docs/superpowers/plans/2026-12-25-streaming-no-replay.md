# Streaming transcription no-replay implementation plan

Branch: `fix/streaming-no-replay` from `main` at `9a3a79e` (Desktop 0.51.6). This plan implements the seven phases accepted by the user after the old-pipeline restart investigation. The reviewed streaming core from `feat/mobile-transcription-pipeline` (tip `9a3d0e5`) was integrated first (`207952f`) and then adapted with both live join policies.

## Acceptance goal

- Committed audio is never automatically decoded again after a live commit or Stop. Stop decodes only the uncommitted pending tail once.
- Both live join modes remain selectable: **Boundary-safe join (default)** and **Mobile-style fast join**. Both use one bounded-window streaming session per take and never replay committed audio.
- A live recognition error or join conflict preserves the committed prefix, surfaces a persisted warning, and never starts a full saved-audio pass.
- Resident worker `ERROR` responses and malformed timed output are explicit errors, never `Ok(None)`.
- Frame clock conversion is correct for 16 kHz mono and 48 kHz stereo capture; proof/gap/progress diagnostics do not inflate durations.
- Automatic full replay and the old `final_decode`, `pre_normalize_live_audio` controls are retired; explicit recovery/import actions remain bounded-window jobs.

## Phase checklist

- [x] Integrate reviewed streaming core onto new branch from current main (`207952f`).
- [x] P1: Restore `LiveJoinMode` in settings, capture snapshot, controller behavior and UI; keep legacy serialized names and snapshot mode at recording start.
- [x] P2: Implement both join policies on the streaming core: Mobile seam reconciliation for Mobile-style, strict shared-word/quiet boundary policy for Boundary-safe; conflicts skip only the disputed window with a warning.
- [x] P3: Verify no automatic full replay for both modes and error paths; preserve committed prefixes and surface warnings through live monitor, sidecar, manifest and Stop notice.
- [x] P4: Verify resident `ERROR`, malformed timed output and timed-route errors never become `Ok(None)` or a replay; preserve local-asr regression tests.
- [x] P5: Verify source/recognition frame-clock conversion and gap/progress calculations for 16 kHz mono and 48 kHz stereo; add/retain regression coverage.
- [x] P6: Update Settings hierarchy, hints, design kit, deliberate differences, pitfalls and retirement of obsolete controls/legacy fields; add/update UI and keyboard tests.
- [x] P7: Run deterministic suites for local-asr, desktop, controller/headless, iced-app, platform-actions and relevant Python tooling; record model-backed benchmark and native smoke as remaining merge gates.

## Verification evidence

| Check | Result |
| --- | --- |
| Reviewed core merge | `207952f`; clean merge, retention autosave preserved |
| Desktop full crate suite | Full matrix: 134 library passed, 8 ignored plus all integration binaries passed (app_data 1, capture_consent 7, cli_live 3, ffmpeg_import 1, launch 3, migration 23, notes 11, notes_cli 3, recording 4 passed/1 ignored, retention 18, settings 4, vocabulary 3). Final serial library rerun after adding live tests: 136 passed, 8 ignored; one transient migration save-write failure passed isolated and on the full serial rerun. |
| Iced app suite | 281 passed, 0 failed, 1 ignored (serial; one unrelated update boot test flaked in the first run and passed in isolation and in the full serial rerun) |
| Controller/headless library | 163 passed, 8 ignored; one unrelated archive-release timing test failed in the first serial run and passed immediately in isolation; `public_protocol` 1 passed |
| `local-asr` library | 75 passed, 0 failed, 3 ignored |
| `platform-actions` library | 82 passed, 0 failed, 1 ignored |
| Python tooling | unchanged from verified main `9a3a79e`; no script changes on this branch |
| Model-backed benchmark / native smoke | not run; required merge gates per the repository benchmark policy |
