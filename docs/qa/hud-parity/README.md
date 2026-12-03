# HUD parity QA and evidence protocol

This directory is the independent QA record for the [cross-platform HUD parity program](../../../TODO.md#cross-platform-hud-parity-program). It defines what must be witnessed, on which environment, against which exact candidate, and where the evidence lives. It does not implement the HUD and it does not turn a build, a headless test or one operating system into a parity claim.

The product requirements are in [PRD.md](../../../PRD.md#cross-platform-hud-parity), the workstream queue in [TODO.md](../../../TODO.md#cross-platform-hud-parity-program), and the exact presentation values in the [design kit](../../design-kit/README.md). If this protocol and a product document disagree, the product document wins and this protocol is corrected.

## Status key

| Status | Meaning |
| --- | --- |
| **PASS** | The exact candidate and environment were exercised through the native surface, the recorded oracle was met, and every artifact hash is in the run manifest. |
| **PART** | A real check ran, but it covers only part of the cell: for example automated geometry or pixel tests without a native pointer, or a native window without the complete journey. The uncovered part is named. |
| **FAIL** | The check ran on the exact candidate and the oracle was not met. The candidate is not acceptable for that cell; record the defect and do not average it away with passing cells. |
| **BLOCK** | The check is defined but cannot run yet because a host, input desktop, permission, test seam or implementation is missing. The return gate is named. |
| **NOCAND** | No implementation candidate exists for the target or workstream yet. This is not a failure and not a pass. |
| **UNSUPPORTED** | The named environment cannot provide the capability through the claimed mechanism. It must be paired with observed fallback evidence and an explicit limit; it is never a silent omission. |

A row cannot be promoted because another row passes. A cell cannot be promoted because the build compiles. A private desktop cannot stand for the input desktop, Xvfb cannot stand for a native X11 session, and one wlroots compositor cannot stand for GNOME or KDE.

## Targets and columns

Target rows: Windows, macOS, Linux X11, sway/wlroots Wayland, GNOME Shell, KDE Plasma. Each row records the exact OS version and architecture, display server, window manager or compositor/shell version, HUD renderer, candidate source revision, artifact hash and evidence directory.

Columns and check IDs:

| ID | Column | Capability being witnessed |
| --- | --- | --- |
| C1 | capture state | Idle, recording, Stop tail, transcribing, result and idle-again are distinguishable and truthful. No "Recording" before input and no false completion. |
| C2 | waveform | The measured meter is visible, moves at the app-owned 40 samples/s audio clock with a six-sample reserve, interpolates between measurements, and is replaced by progress when capture ends. |
| C3 | dot | The collapsed idle dot is the approved size and green; recording is red; tap, hold, hover and drag are distinguished without accidental Start. |
| C4 | collapse | The dot expands into the control bar and collapses back with the app-owned morph, independent of OS animation preferences, without hiding an active take. |
| C5 | progress | Post-Stop progress is measured, labelled, take-scoped, striped only in the visible fill, and does not replace a newer take or a final caption. |
| C6 | scale | Every preset from 50% to 300% scales the whole HUD, persists, clamps to the work area and keeps Stop reachable. |
| C7 | drag | The move grip moves the window by the pointer delta, without starting capture and without taking focus; arrow keys move it too. |
| C8 | edge resize | All eight edges and corners resize the HUD, respect the minimum width, preserve the opposite edge, persist per mode and never trigger Stop. |
| C9 | keyboard | A visible **Keyboard control** button and a separate editable shortcut enter keyboard control; Escape exits and restores the previous application and caret. Ordinary pointer use never takes keyboard focus. |
| C10 | global shortcut | Record/Stop, Notes, Recents and Keyboard control register, conflict-check, persist, rebind and refuse safely while another application is focused. |
| C11 | tray | Tray or menu-bar controls distinguish Hide HUD, Hide workspace, Stop and Quit; restore returns to the same take and page; Quit is last and confirms. |
| C12 | focus theft | Showing, hovering, clicking, dragging, resizing, scaling and shortcut use leave the foreground application and caret unchanged unless Keyboard control was explicitly entered. |
| C13 | fallback | When the tray, shortcut, HUD, layer-shell, extension or component is unavailable, a visible workspace route keeps Stop, recovery and results reachable and explains the missing surface. |

## Shared fixtures

### Synthetic meter

[`fixtures/synthetic-meter-v1.json`](fixtures/synthetic-meter-v1.json) is a deterministic 480-level RMS history with a fixed 40 samples/s schedule, a six-sample reserve, 58 visible samples and a 16.667 ms frame grid. Its SHA-256 is in [`fixtures/synthetic-meter-v1.sha256`](fixtures/synthetic-meter-v1.sha256) and must be rechecked before every run.

The meter is presentation input only. It must never open a microphone, create a capture journal, call the controller's Start or Stop, or write transcript text. It replaces the measured level source in a QA build so every renderer sees the same sequence and timestamps.

The independent oracle in [`tests/hud_parity_fixture.py`](../../../tests/hud_parity_fixture.py) recomputes the expected painted position from the documented clock contract. It is deliberately not shared with the renderer.

### HUD motion scenario

[`fixtures/hud-motion-v1.json`](fixtures/hud-motion-v1.json) is the state timeline for C1, C2, C4 and C5. It starts idle, reveals the bar, runs the synthetic meter, enters the Stop tail, shows unknown and measured progress, publishes a synthetic caption, and returns to idle. It names the meter hash so a stale fixture cannot be mistaken for the approved one.

### Test-only HUD QA transport

C1, C2, C4, C5, C9, C12 and C13 need a deterministic way to reach HUD states without a microphone, model or real take. The parity program uses one test-only transport, implemented by W1 and each native workstream:

- Build with an explicitly named, non-default Cargo feature such as `qa-hud`; default release packages must not contain it.
- Accept `--qa-hud-scenario PATH` (or the platform's equivalent explicit test argument). The scenario is refused when the feature is absent.
- The scenario may change presentation state, meter levels, progress, caption, reveal and scale. It must not call capture, recognition, retention or delivery, and it must not create a journal or job.
- Write JSON Lines to the path named by `--qa-hud-trace PATH`. One record per scheduled HUD frame or state change:

```json
{"schema":"utterlane.hud-trace/1","ts_us":0,"state":"idle","reveal":0.0,"window":{"x":0,"y":0,"w":44,"h":44,"dpi":1.0},"waveform":{"newest":8,"point":2.0,"levels_sha256":"..."},"progress":{"fraction":null,"label":null},"caption":null,"hud_key":false,"foreground":"editor"}
```

- `levels_sha256` is the hash of the exact level window fed to the renderer, not of the whole fixture, so a stale or truncated feed is visible.
- `foreground` is the platform's foreground application identifier or a stable test label. It must not contain a window title, document name or other private text.
- The trace is the motion oracle. Screenshots corroborate what the trace says; neither alone is sufficient for a PASS.
- Release verification: `rg -a "UTTERLANE_QA_HUD|qa-hud" <release-artifact>` must find nothing, and the release launch must reject the scenario argument. Record both the search result and the rejection.

Until this transport exists, the affected cells are PART or BLOCK, not PASS. The transport itself needs a test that shows it cannot start capture or write user data.

## Evidence bundles

Each run gets one directory:

```text
docs/qa/hud-parity/evidence/<target>/<YYYY-MM-DD>-<sequence>/
  manifest.md          committed run record
  candidate.json       executable/package path, SHA-256 and build command
  *.png                native screenshots, committed when small
  *.log/*.txt          native or harness logs, sanitized
  *.jsonl              HUD trace, when the QA transport exists
```

`manifest.md` records:

- target row, OS version and architecture, display server, WM/compositor/shell version, HUD renderer and build profile;
- source revision, workstream candidate revision, executable or package SHA-256, build command and toolchain versions;
- fixture IDs and hashes;
- one line per cell: check ID, status, oracle result, evidence file and SHA-256, and the return gate for anything not PASS;
- the exact commands that were run and their exit status;
- what was not exercised and why.

Hashes are lowercase SHA-256 over the file bytes. Use `Get-FileHash -Algorithm SHA256` on Windows and `shasum -a 256` on macOS/Linux. The manifest itself is not hashed into itself; the report names its commit.

Do not commit screen recordings, full OCR dumps with personal text, model files or user audio. Commit only the small screenshots and sanitized logs needed to reproduce the verdict, and keep the local bundle path in the report for anything larger.

## A run is not a parity claim

A completed matrix may say "Windows C4 PASS, Windows C2 PART, macOS NOCAND". It must never say "HUD parity achieved". The lead owns the summary table, merges, versions and publication. This directory supplies cell evidence and open gates; it does not promote the program.
