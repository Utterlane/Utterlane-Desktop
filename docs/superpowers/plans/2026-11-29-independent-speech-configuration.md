# Independent Speech Configuration Implementation Plan

> **For agentic workers:** Use superpowers:executing-plans or superpowers:subagent-driven-development. Steps use checkbox syntax for tracking.

**Goal:** Select a trusted CrispASR runtime and compatible speech GGUF independently.

**Architecture:** Keep the existing CLI adapter. Resolve the bundled engine relative to the host and use the persisted executable path only for an explicit override; reuse the existing asynchronous compatibility probe before saving either field.

**Tech Stack:** Rust, Iced, CrispASR.

**Spec:** [Independent CrispASR and speech model selection](../specs/2026-11-29-independent-speech-configuration-design.md).

## Global Constraints

Keep legacy explicit paths, validate a changed pair locally before saving, and leave an in-flight take’s selection intact. No bundled model weights, implicit model download, or alternative recognizer.

## Review Focus

Missing bundle, invalid partial choice, incompatible pair, a catalog model successfully acquired but rejected by an older engine, and cancellation or a concurrent attempt must not discard the last saved choice.

### Task 1: Resolve and save independent choices

- [x] On the old packaged CLI, demonstrate that model-only settings cannot run a sibling CrispASR. Add controller assertions for changing either path alone and rejecting an invalid replacement.
- [x] In `crates/local-asr/src/lib.rs`, resolve only `crispasr/crispasr[.exe]` next to the host, and reuse local executable and GGUF validation. In `crates/desktop/src/settings.rs`, use the bundled path only when no explicit override exists. Use that resolution for CLI and controller jobs.
- [x] In `crates/app/src/service.rs`, add distinct engine and speech-model requests; probe the candidate pair off the controller thread and publish both persisted fields in one save, preserving unrelated preferences and the legacy configure request.
- [x] Run locked offline local ASR, Desktop and controller tests. Run the opt-in capture snapshot test with the engine bundled beside the test binary; the current take retains its original resolved engine/model even after the next pair is selected.

### Task 2: Wire the real settings and stage a preview

- [x] In `crates/iced-app/src/preferences` and `crates/iced-app/src/app.rs`, route independent actions to their single picker or the default-engine request. Select explicitly acquired verified speech models through the same controller path. Keep speaker acquisition separate.
- [x] Record the bundle layout in the Iced README. The staged Windows CLI transcribed the exact 22-word JFK result with bundled CrispASR plus a custom Parakeet Redux TQ1 GGUF, and with an explicitly selected external executable plus the hash-verified Parakeet Redux Q4_K catalog GGUF. The same candidate passed 68 locked/offline Iced tests.
- [ ] Complete both file pickers through the native Settings controls. The isolated Windows in-process action test covers selection routing; native dialog completion is a separate acceptance check.

### Task 3: Offer an explicit choice for local model storage

- [x] Test the two acquisition modes against valid and changed fixture files. A reference may create a small selection record, never a second model file. A copy opens independently of the original. Cover legacy speaker selection and reopening an external speaker reference.
- [x] In `crates/iced-app/src/models.rs`, dispatch local speech, catalog and speaker imports through one storage choice; reuse digest checks and publish copies atomically. Keep the labeling worker on the selected model without staging another copy. In Settings, show the prompt after picking a file; Cancel, Escape or closing Settings must not submit it.
- [x] Reject an incompatible staged custom copy before publishing it or changing the working selection; publish a compatible copy on success. Keep native pickers parented to Settings and prevent a concurrent model transfer from swallowing their result. On Unix, pass the already verified speaker descriptor to CrispASR; this path still needs native Linux/macOS verification.
- [x] On Windows, the locked offline local-ASR, Desktop, controller and Iced suites passed. The staged CLI recognized the 22-word JFK fixture using a catalog GGUF in place. The model checksum was unchanged and the isolated workspace had no model copy.
- [ ] Manually complete the file picker and storage prompt in native Settings. The automated choice test exercises Cancel and reference dispatch; it does not drive the native file dialog.
