# Handoff: History retention autosave

**Status:** Implemented on local `main` after `dd63daa` (no push, tag, release or version bump). Windows deterministic tests pass; native visual confirmation of the changed Settings card was not run.

## Behavior

- In **Settings → Storage & privacy**, changing **Keep transcripts in History**, **Keep audio from live recordings**, either retention window, or **Compress retained live audio (M4A / AAC-LC)** immediately sends a full policy request with a monotonically increasing revision. The separate **Save retention settings** and **Revert to saved** buttons are removed.
- The saved-policy summary appends `Saving changes…` while the latest request is pending and `Not saved` after a failure. A failed request reports `Not saved: <error>` in Settings feedback, keeps the draft visible, and the next edit resends the complete current policy. Unconfirmed edits do not enable device discovery.
- The controller persists the policy, publishes the existing `Update::RetentionPolicy` state, and sends `Update::RetentionPolicySaved { revision, result }`. Only the latest matching revision settles the editor; stale acknowledgments update the confirmed policy without replacing newer edits.
- Unexposed import limits and legacy fields are preserved from the confirmed policy. A stored M4A preference remains stored while the codec is unavailable, and an explicit WAV choice remains WAV.

## Files

| Area | Files |
| --- | --- |
| Editor state and UI | `crates/iced-app/src/preferences/retention.rs`, `mod.rs`, `view.rs`, `retention_tests.rs`, `tests.rs` |
| Controller protocol and test | `crates/app/src/service.rs`, `crates/app/src/service_tests.rs`, `crates/app/headless/tests/public_protocol.rs` |
| Design reference | `docs/design-kit/README.md` |
| Windows scratch guidance | `COMMON_PITFALLS.md`, `docs/build-scratch.md`, `docs/release-build.md`, `scripts/build_scratch.py`, `scripts/build_release.py` |

## Verification

- `cargo test --manifest-path crates/iced-app/Cargo.toml preferences:: -- --test-threads=1`: 75 passed, 1 failed on an unrelated Windows `PermissionDenied` rename in `progress_bar_style_persists_immediately_without_touching_other_preferences`; rerunning that exact test from the compiled binary passed. Earlier default-threaded runs hit the same transient failure in two other pre-existing preference tests; reruns passed. Retention tests (7 unit tests plus the autosave form and codec tests) all passed.
- `cargo test --manifest-path crates/app/headless/Cargo.toml`: the first default-threaded run hit pre-existing shared engine-switch state races; sequential execution of the compiled binaries passed 161 controller/headless library tests (8 ignored) and 1 public protocol test, including `retention_autosave_saves_and_acknowledges_its_revision`.
- Python tooling: `python -B tests/test_build_scratch.py` 14 passed; `python -B -m unittest tests.test_build_release` 16 passed.
- Evidence logs are under `.utl-build/retention-autosave-*.log`. The short scratch root `%TEMP%\x` and its lane receipts remain; all registered targets were closed clean with `--confirm-safe`. Closed receipts from the earlier long-path attempt remain under `%TEMP%\opencode\lr-retention`.

## Limits

- Native desktop UI smoke, pointer/keyboard traversal of the removed buttons, and real codec/storage failure dialogs were not rerun on Windows or other operating systems.
- The controller request shape changed from `Request::RetentionPolicy(RetentionPolicy)` to `Request::RetentionPolicy { policy, revision }` and added `Update::RetentionPolicySaved`; in-repo standalone protocol coverage passes.
- Scratch-root `%TEMP%\opencode\lr-retention` produced 267- and 279-character MSVC link inputs, so Windows guidance now requires a short root directly under `%TEMP%` (for example `%TEMP%\u`); a `subst` mapping to a long root did not shorten link paths.
