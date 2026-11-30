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
- [x] **Speech model residency:** The real pinned Ultra worker reused its process, retained it while final recognition was pending, released it at Immediate, and reopened on demand. Monotonic-clock tests cover the default 20-minute deadline and Never. The deliberately stalled post-handshake worker was interrupted by Quit in 0.14 s.
- [x] **Faster live text:** The exact Ultra Q8_0/JFK repeat had its first useful draft at 1.92 s, versus 13.44 s to the old path’s first visible caption. The new durable caption was available at 13.73 s. With pending full-coverage text committed at Stop, the final result was persisted in 1.53 s versus 4.14 s for the old whole-take decode; both spoken passages and every PCM sample survived. These timings describe one controlled Windows fixture, and partial ranges still take the full final path.
- [x] **Post-Stop feedback:** Take-scoped HUD shows the caption, decoder-reported slice counts, and an ETA only after timed measurements; 13 local-ASR, 91 Iced, and 74 controller tests passed on Windows. Native end-to-end progress evidence remains part of the integrated check.
- [x] **Integrated Windows check:** 296 ordinary tests passed across the speech adapter, desktop core, controller, and Iced host. The focused native fixtures exercised paced speech, full-source integrity, measured progress, process reuse/release, and Quit with a stalled pipe. Private desktop launch and recovery passed in light and dark on GUI SHA-256 `90a7e3abcad670cded4140a8fb4a5e4560415115d25703f5a46260ef512b57c0`. Real Windows sign-in, the Explorer tray on the input desktop, and live waveform motion in a native window were not exercised; tray decisions and waveform raster motion have automated tests.

**Course check:** Compare each milestone with the acceptance journey before moving on and at least every 30 minutes of active work. Progressive M4A and the separate unsupported-field insertion diagnosis remain outside these four changes.

**Windows baseline for live recognition:** With the exact Ultra Q8_0 catalog artifact and paced JFK through the production PCM sink, the CLI-per-window path committed its first caption at 13.73 s. The pinned package’s stock CLI cannot hold the model across independent stdin requests. The package’s matching CrispASR DLL offers a session ABI; use an isolated child with framed requests to retain that same runtime without opening an HTTP listener.

**Progress baseline:** The packaged CLI accepted `--print-progress` and recognized the 88-second repeated-JFK fixture, but emitted no intermediate counts for that internally chunked Parakeet pass. Require the bundled API’s progress callback for that path. Treat any genuinely single-pass operation as indeterminate.

**Release order approved for this batch:** After Windows speech and launch acceptance, create a classic merge into `main` with a self-contained message, commit one separate minor version increment, push `main`, then build the exact pushed revision for local testing.
