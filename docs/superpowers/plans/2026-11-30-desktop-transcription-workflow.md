# Desktop Transcription Workflow Implementation Plan

> **For agentic workers:** Use `executing-plans` inline. Verify and commit each user-visible slice independently.

**Goal:** Make background work visible and subordinate to live speech, give live recording audible and reversible feedback, and make final copy and paste independent.

**Architecture:** Keep import scheduling and delivery policy in the existing Rust controller, with keyed incremental UI events and Iced settings. Reuse the existing native capture, discard, target validation, local decoder and audio output paths where their capabilities meet the contract.

**Tech Stack:** Rust, Iced, CrispASR, FFmpeg audio worker, native platform actions.

**Spec:** [Desktop transcription workflow](../specs/2026-11-30-desktop-transcription-workflow-design.md).

## Global constraints

- Default to one background job and make a higher number opt-in. Jobs and the decoder's CPU threads are separate controls.
- Preserve known original audio identity, recovery and result-delivery guarantees. Use synthetic audio and isolated app data for Windows verification.
- Test native capabilities where available and record unverified paths in `TODO.md`; do not gate solely on missing test coverage.

## Review focus

- Imports with unknown duration must not acquire an invented percentage; progress and terminal state belong to the correct file across retries.
- Starting live recognition with multiple active imports must stop competition at the safe boundary without losing completed words, creating duplicate results or blocking capture.
- Old settings must load with the requested defaults while preserving existing opt-outs.
- Two deliberate key presses must be distinguished from key repeat, late presses and a newly started take.
- A switched insertion target must never receive text. Copy-only, paste-only, both and neither must each retain the result and report what actually happened.

## Tasks

- [x] Add and verify the compact Home queue summary from the ordinary catalog updates, excluding live takes and terminal rows. Reuse the import queue page as the drill-down.
- [x] Route measured file progress keyed by job from `local-asr` through `desktop::transcription::JobStore` and the controller to the Imports list; verify unknown totals and stale IDs.
- [x] Introduce bounded background scheduling, verify live admission priority and record the human-approved Desktop–Mobile concurrency difference.
- [x] Expose CrispASR thread and processor controls, verify explicit CLI parameters and omission under Auto, and carry the Start selection into the resident decoder.
- [x] Wire confirmed-capture and result-ready cues and independent audio choices; verify synthetic cue duration and WAV validation. Native audible qualification is in `TODO.md`.
- [x] Wire the active-take-only double-press shortcut, HUD warning, and generation-validated discard. Verify the confirmation timing and stale-generation rejection; physical key coverage is in `TODO.md`.
- [x] Fix live delivery and add General controls; verify the four preference combinations and target loss in controller/adapter regressions. Keep isolated OS-level readback in `TODO.md`.
- [x] Run integrated Windows checks on the final reviewed branch.

The whole-branch review led to stricter discard expiry and ownership checks, a warning interval that rejects already-queued keypresses, focus/value change checks for automatic Windows insertion, foreground priority over recovery jobs, resident reuse for one windowed import, and early cue suppression when playback capture starts.

Windows evidence: locked offline suites for `capture-store`, `audio-input`, `local-asr`, `desktop`, `platform-actions`, `app/headless`, and `iced-app`; two opt-in public JFK tests for import/recovery and live captions; four private-desktop launch cases; light/dark Recovery and Settings; and one Notes append across recovery and relaunch with the original audio unchanged. The GUI candidate SHA-256 was `0e7bedcc0170ad5b9facbe4c4099725391a3f52d2ef90e821f2a85c755d7e621`. Native acceptance still to be exercised is listed in [`TODO.md`](../../../TODO.md).
