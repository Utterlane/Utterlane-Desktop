# HUD Transcription Progress Implementation Plan

> Implement inline, checking the production rendering with focused regressions before integrating.

**Goal:** Put measured progress and its ETA into the approved soft-striped HUD bar.

**Architecture:** Share a progress presentation derived from the existing per-take decoder samples. Keep Iced and AppKit rendering in their current HUDs without touching recording, model or delivery paths.

**Tech stack:** Rust, Iced, AppKit via objc2.

**Spec:** [HUD transcription progress](../specs/2026-11-30-hud-transcription-progress-design.md).

- [x] Verify the new ETA copy fails on the baseline, then exercise unknown, partially decoded, complete, reset, and superseded takes.
- [x] Implement the inline statuses and proportional striped fill, keep the caption independent, and bound redraws to visible moving work. Check actual Iced rendering in light and dark and at the minimum waveform width.
- [x] Verify the Windows candidate with isolated launch checks. Record the remaining native Stop-to-result and cross-platform checks in `TODO.md`; the AppKit adapter has a host-side type check only.

Release the verified change with a classic merge and a separate patch-version commit; verify `main` after pushing.
