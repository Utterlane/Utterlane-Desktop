# Desktop HUD Responsiveness Implementation Plan

> **For agentic workers:** Use `executing-plans` inline. Track the milestones below; run the relevant Windows checks before each coherent local commit.

**Goal:** Make ordinary and login launch predictable, the measured HUD waveform continuous, live text faster, and the post-Stop wait legible.

**Architecture:** Keep the measured PCM meter and recognition independent. Carry recognition work through the controller to the Iced HUD by take. Keep Windows login registration separate from normal capture and workspace state.

**Tech Stack:** Rust, Iced, CrispASR, Windows tray and per-user login registration.

**Spec:** [Desktop launch, HUD motion, and transcription feedback](../specs/2026-11-30-desktop-hud-responsiveness-design.md).

## Global constraints

- Base on published `6d74c28`; verify on Windows first using isolated paths, test-owned windows and synthetic audio or the approved JFK recording.
- Preserve actual recorded audio, recovery, ordered committed text, independent model and engine configuration, and verified delivery targets.
- Do not modify host login settings during verification, download models, use the host clipboard, change Android, or publish.

## Review focus

- Direct login launch with no usable tray must recover to the workspace.
- Animating across a meter gap or take boundary must never scroll stale audio.
- Faster previews must not make long recordings consume unbounded memory or drop opening or trailing speech.
- Progress from an older take must not replace an active take or a newer Stop.
- No progress capability, model load and optional final stages must remain understandable without a false countdown.

## Milestones

- [x] **Continuous measured motion:** Measured bars move horizontally without losing peak height. A raster regression failed against the old implementation and passed with the change; 86 Iced tests passed on Windows. Native visual qualification remains part of the integrated check.
- [ ] **Launch and tray:** In `crates/iced-app/src/{launch,app,preferences}` and the Windows adapter, pin normal vs login behavior, failed tray fallback, persisted HUD defaults, and exact round-trip of the owned quoted Windows login command. Verify with isolated state and existing tray restoration.
- [ ] **Speech model residency:** Verify reuse through the bundled CrispASR runtime. Preserve active recognition and apply the Mobile timeout choices from the last transcription, with 20 min as the default. Test warm reuse, immediate/deadline release, and reload after idle.
- [ ] **Faster live text:** Reproduce the current Windows timing with the existing verified local model. Measure a profile informed by VoiceTypr’s one-second Parakeet preview. Implement only a profile preserving the full final result and compare paced timing and correctness. Update the Desktop–Mobile differences when the supported profile is established.
- [ ] **Post-Stop feedback:** Pin take-scoped progress in the controller and priority in the HUD. Exercise changing measurable work, missing ETA, failure and terminal cleanup. Use the bundled decoder’s verified signals or completed audio units. Test a new capture while an older take finishes.
- [ ] **Integrated Windows check:** Replay the full journey in both themes and rerun affected automated suites. Record the candidate hash, evidence and remaining qualification gaps.

**Course check:** Compare each milestone with the acceptance journey before moving on and at least every 30 minutes of active work. Progressive M4A and the separate unsupported-field insertion diagnosis remain outside these four changes.
