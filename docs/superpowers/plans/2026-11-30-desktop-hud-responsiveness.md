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
- [x] **Launch and tray:** `190db79` passed 90 Windows Iced tests and all four private-desktop `--launch` cases (HUD default/disabled, normal/login, tray unavailable). The live OS login entry was not modified in testing.
- [ ] **Speech model residency:** Verify reuse through the bundled CrispASR runtime. Preserve active recognition and apply the Mobile timeout choices from the last transcription, with 20 min as the default. Test warm reuse, immediate/deadline release, and reload after idle.
- [ ] **Faster live text:** Reproduce the current Windows timing with the existing verified local model. Measure a profile informed by VoiceTypr’s one-second Parakeet preview. Implement only a profile preserving the full final result and compare paced timing and correctness. Update the Desktop–Mobile differences when the supported profile is established.
- [x] **Post-Stop feedback:** Take-scoped HUD shows the caption, decoder-reported slice counts, and an ETA only after timed measurements; 13 local-ASR, 91 Iced, and 74 controller tests passed on Windows. Native end-to-end progress evidence remains part of the integrated check.
- [ ] **Integrated Windows check:** Replay the full journey in both themes and rerun affected automated suites. Record the candidate hash, evidence and remaining qualification gaps.

**Course check:** Compare each milestone with the acceptance journey before moving on and at least every 30 minutes of active work. Progressive M4A and the separate unsupported-field insertion diagnosis remain outside these four changes.

**Windows baseline for live recognition:** With the exact Ultra Q8_0 catalog artifact and paced JFK through the production PCM sink, the CLI-per-window path committed its first caption at 13.73 s. The pinned package’s stock CLI cannot hold the model across independent stdin requests. The package’s matching CrispASR DLL offers a session ABI; use an isolated child with framed requests to retain that same runtime without opening an HTTP listener.
