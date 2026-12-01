# Desktop Model Selection Implementation Plan

> **For agentic workers:** Use `executing-plans` to work through the test-first steps.

**Goal:** Replace model-row commands with compact model selection and verified, explicit acquisition.

**Architecture:** Preferences holds a pending download choice; the existing model worker inspects managed files and performs validation off the interaction path. The current model check mark comes from confirmed service state.

**Tech stack:** Rust, Iced, existing CrispASR catalog and model worker.

**Spec:** [Desktop model selection](../specs/2026-12-01-desktop-model-selection-design.md).

## Global constraints

No automatic download on view or failed local verification. Preserve custom file and independent speaker setup. Preserve the approved interactive mockup and document the new pattern in the design kit. Use a single transfer and no idle polling of model files.

## Review focus

Missing files, corrupt managed files, repeated actions while the worker is busy, Escape cancellation, and switching to a compatible custom model while retaining the other selection.

### Task 1: Model selection

**Files:** `crates/iced-app/src/preferences/{mod,view,tests}.rs`, `crates/iced-app/src/{app,models}.rs`, and `docs/design-kit/README.md`.

- [x] Pin the UI actions, confirmation and transfer effects in Preferences tests, and observe an activation fail the new confirmation contract. Run `cargo +1.91.1 test --release --locked --offline --manifest-path crates/iced-app/Cargo.toml preferences::tests`.
- [x] Reuse the model worker for installed-file verification. Return an explicit confirmation state on missing or invalid content; only the confirmation action can start acquisition. Preserve the existing controller's selection checks.
- [x] Render compact radio rows with selected state, unit-formatted size, and a single local picker per model kind. Check visual hierarchy and keyboard actions in light and dark.
- [x] Run the Iced suite and targeted native smoke with synthetic data; both themes verified focus, confirmation, and Escape without starting a download. Commit the tested change with its design updates.
