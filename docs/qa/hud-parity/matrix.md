# HUD parity evidence matrix

This matrix covers the six approved HUD targets and the thirteen required cells. It records the state of the current candidate and defines the exact native check that upgrades each cell. Read [the QA protocol](README.md) first. A status in this file is a statement about one candidate on one environment, not about the program.

## Current verdicts

Candidate: Utterlane Desktop **0.29.1**, product source `58e0c9bc28304e1a13b40d2b5378fe49edc14887`, QA merge `ac41dc5c7d56afc21b308fdce6d6dfbdf332bf30`; supplied release executable SHA-256 `589b635db5d4f2b0c358896a367702cb69e9f8f1123454a564f8c95603ddf622`. Evidence: [Windows run 03](evidence/windows/2026-12-04-01/manifest.md). Run 02 remains the 0.28.11 debug baseline.

| Target (host now) | C1 state | C2 waveform | C3 dot | C4 collapse | C5 progress | C6 scale | C7 drag | C8 resize | C9 keyboard | C10 shortcut | C11 tray | C12 focus | C13 fallback |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Windows 11 x64 (this host) | PART | PART | PART | **PASS** | PART | PART | PART | PART | **UNVERIFIED** | PART | PART | PART | PART |
| macOS (no host) | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND |
| Linux X11 (no host) | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND |
| sway/wlroots (no host) | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND |
| GNOME Shell (no host) | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND |
| KDE Plasma (no host) | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND | NOCAND |

`UNVERIFIED` means the native precondition could not be established: the check neither passed nor failed. C9 is in that state because the 0.29.1 preflight could not obtain foreground focus for the separate editor and the full witness stopped at the OCR label locator. `PART` cells on Windows name their missing native witness in [the Windows runbook](targets/windows.md#cell-ledger). Every non-Windows cell is also **host-blocked on this machine**: this checkout has no macOS SDK, no Linux display server and no Wayland compositor. That is an environment gate, not a product verdict.

## Candidate and environment record

| Field | Windows run 03 | macOS | X11 | sway/wlroots | GNOME | KDE |
| --- | --- | --- | --- | --- | --- | --- |
| OS / architecture | Windows 11 Pro 10.0.22631, x86_64 | not available | not available | not available | not available | not available |
| display server | Win32 / DWM, private desktop | Aqua/Quartz | X11 | Wayland | Wayland | Wayland or X11 |
| WM/compositor/shell | DWM 10.0.22631 | WindowServer | Openbox (planned) | sway (planned) | GNOME Shell (planned) | KWin (planned) |
| HUD renderer | Iced 0.14 + Tiny-Skia | AppKit `NSPanel` | Iced 0.14 | layer-shell surface | Shell extension | KWin/QML |
| source revision | `58e0c9bc28304e1a13b40d2b5378fe49edc14887` (0.29.1) | — | — | — | — | — |
| artifact | `<local-temp>/utterlane-0287-release-target/release/utterlane.exe` | — | — | — | — | — |
| artifact SHA-256 | `589b635db5d4f2b0c358896a367702cb69e9f8f1123454a564f8c95603ddf622` | — | — | — | — | — |
| build | supplied 0.29.1 release executable; source main `58e0c9b` | — | — | — | — | — |
| toolchain | source tests: cargo 1.100.1, rustc 1.100.1 | — | — | — | — | — |
| scale / DPI | 200% (88 px = 44 logical) | — | — | — | — | — |
| OS animation policy | `SPI_GETCLIENTAREAANIMATION=0` (off) | — | — | — | — | — |
| themes | light and dark | — | — | — | — | — |
| audio input | synthetic meter only; no microphone | — | — | — | — | — |
| evidence | [run 03](evidence/windows/2026-12-04-01/manifest.md) | gate | gate | gate | gate | gate |

## Check protocol

Each check below names the native trigger, the fixture, the oracle and the evidence. Target-specific commands and cell ledgers are in the six runbooks. The shared fixtures and the QA transport are defined in [the protocol](README.md#shared-fixtures).

### C1 · Capture state

- **Native trigger.** Run the QA build with [`hud-motion-v1`](fixtures/hud-motion-v1.json), which moves presentation through idle, recording, Stop tail, finishing, result and idle again. Never start a real capture.
- **Oracle.** At each state boundary and 200 ms later: idle has the green dot and no "Recording"; recording shows a red capture state, Stop reachable and the waveform advancing; the Stop tail still shows Stop and no progress bar; finishing replaces the waveform with progress and says "Transcribing" with the correct unknown/measured/finishing label; result shows the full synthetic caption and no progress; idle again restores the green dot. At no point may a later state show an earlier take's progress or a false "complete".
- **Evidence.** One PNG per state per theme, the trace JSONL, and an OCR/accessibility text dump. The oracle compares the text plus the trace state, not the screenshot alone.
- **Upgrades a PART when.** The native state sequence is exercised end to end with the QA transport; automated state mapping alone remains PART.

### C2 · Waveform

- **Native trigger.** Recording state with `synthetic-meter-v1`; let the six-sample reserve fill, then trace 3 s at the 60 Hz grid. Include the scripted 300 ms batch stall at 3 s and resume.
- **Oracle.** Recompute the independent points from the meter contract: painted position advances at 40 samples/s ±0.5 sample; no adjacent 16.667 ms step exceeds 2.0 samples after the first six frames; through the stall the position keeps moving for at least 150 ms and does not jump on resume; the visible envelope changes between frames and the level at eight fixed columns matches the fixture oracle within ±2 logical px; waveform is absent and progress present during finishing.
- **Evidence.** Trace JSONL, three PNGs (start/mid/end), and a `waveform-check.json` produced by the independent oracle. Unit or pixel tests are supporting evidence only.
- **Upgrades a PART when.** The trace comes from the native renderer, not from the shared model's unit test.

### C3 · Dot

- **Native trigger.** Idle collapsed state. Hover for one second, press-release in under one second, press-hold beyond one second, drag, release outside, then repeat in recording state. Use the QA transport to change state; do not request a microphone.
- **Oracle.** Client area is 44 logical units square at the active DPI and centred in the control-bar footprint; idle fill is `#238763` within ±3 per channel at the centre; recording fill is the theme's recording red; tap starts the selected mode once; hold expands without starting; hover expands without starting; release outside cancels; ordinary drag moves rather than records.
- **Evidence.** PNG sequence, pointer event log, trace of Start requests (must be zero for hover/hold), and the state trace.
- **Upgrades a PART when.** The pointer gestures run on the input desktop or an equivalent real input session. A private desktop cannot sustain them.

### C4 · Collapse

- **Native trigger.** Reveal and collapse the HUD three times per theme, with the OS animation policy recorded, and once with the legacy `animate_hud` preference at each value. Sample the client width every 8 ms.
- **Oracle.** At least three strictly intermediate widths between the dot and the expanded bar in each direction; the sequence is monotonic except for one deliberate mid-flight reversal; it settles within 250 ms; no capture request and no foreground change; an active take is never hidden. The OS animation setting must not change the result.
- **Evidence.** Chronological width samples with timestamps, start/mid/end PNGs, and the recorded OS setting. The current Windows harness records `(ms, width)`, the intermediate count, monotonic direction and the settle time; a future trace makes the per-frame step bound exact.
- **Current Windows result.** **PASS**: the exact 0.29.1 release executable settled in 159.5–163.6 ms with 20–22 intermediate samples and `SPI_GETCLIENTAREAANIMATION=0`; the retired preference was `true` in light and `false` in dark. See [run 03](evidence/windows/2026-12-04-01/manifest.md).

### C5 · Progress

- **Native trigger.** Finishing state at 0%, 37% and 100%, with "Time unavailable", "≈ 2 s" and "Finishing…"; then a newer take starts while the older one finishes.
- **Oracle.** Painted fill ends within 1.5 percentage points of the supplied fraction; stripes animate only inside the visible fill; the labels are exactly the approved states; the last caption stays below the bar; the older take's progress never replaces the newer take; Stop or the new take keeps priority; no full static fill is shown before 100%.
- **Evidence.** PNGs, OCR/accessibility labels, trace `progress.fraction`, and a superseded-take event log.
- **Upgrades a PART when.** The native HUD receives the actual finishing events for an exact take. Pixel tests of the progress widget alone are PART.

### C6 · Scale

- **Native trigger.** Settings → Floating controls → HUD scale from 100% to 150%; right-click the move grip and choose **+ font size**; open the same menu with the Menu key or Shift+F10; restart; move to a negative-origin monitor; shrink the work area.
- **Oracle.** Window logical width and height scale by 1.5 ±2%; the font cap height and hit targets scale with it; the preference persists across restart; menu actions are disabled at 50% and 300%; the HUD clamps to the work area and keeps Stop reachable; no take is stopped.
- **Evidence.** Rect trace, preference JSON before/after, PNGs at 100/150/300, and the menu screenshot. Pointer opening and keyboard opening are separate sub-checks.
- **Upgrades a PART when.** The actual menu is operated natively; geometry tests alone are PART.

### C7 · Drag

- **Native trigger.** Press the move grip, move by 80 × 40 logical units, release; repeat during recording; repeat near each work-area edge; use arrow keys and Shift+arrow keys.
- **Oracle.** Window origin delta equals the pointer delta ±1 logical unit; size, scale and take state are unchanged; no Start or Stop request; the foreground application is unchanged; the HUD stays reachable.
- **Evidence.** Rect trace keyed to pointer events, PNG before/after, and the request log. The private Windows desktop cannot press and move the real pointer.
- **Upgrades a PART when.** A real pointer session performs the gesture.

### C8 · Edge resize

- **Native trigger.** For each of the eight edges and corners, press the handle centre, move outward by 40 × 30 logical units, release; then shrink below the minimum width; restart; change DPI or monitor.
- **Oracle.** Each handle changes only its edges: the opposite edge stays fixed, corners change both, the minimum width is 260 logical units, the chosen size persists per mode, the scale preference is unchanged, Stop is never triggered and focus is stable. The cursor changes to the matching resize cursor where the platform exposes it.
- **Evidence.** Eight rect traces, eight PNGs, the persistence file and the focus log. The hit-region unit test is supporting evidence only.
- **Upgrades a PART when.** The eight handles are exercised with a real pointer.

### C9 · Keyboard

- **Native trigger.** With an external editor focused at a known caret marker: click the visible **Keyboard control** button; press the separate global shortcut; traverse the HUD with Tab and arrows; press Escape; type a marker in the editor. Then click an ordinary HUD control and hover the dot.
- **Oracle.** Entry makes the HUD the key surface and the platform focus API says so; the button has an accessible name and tooltip; every required control is reachable; Escape restores the previously focused application and caret; the typed marker lands at the saved caret; ordinary click and hover leave focus and caret untouched; the command is editable, conflict-checked and gated to a visible HUD.
- **Evidence.** Focus trace with app identifiers, caret/selection before and after, PNGs, and the binding JSON. No window titles or editor contents beyond the synthetic marker.
- **Current gate.** 0.29.1 contains the visible button and the fourth binding. C9 is **UNVERIFIED**: the standalone editor preflight returned **exit 77** because Windows did not give the separate editor foreground focus on a never-selected private desktop, and the full witness stopped at the OCR label locator. The native capture visibly shows the button, but no cross-process entry, Escape return or caret restoration was observed. Use `G-INPUT-DESKTOP` and a native accessibility locator.

### C10 · Global shortcut

- **Native trigger.** With an external editor focused: press Record/Stop, Notes, Recents and Keyboard control; register a conflicting chord; rebind and restart; force a registration refusal.
- **Oracle.** Each command fires exactly once while the editor keeps focus; Record/Stop does not inspect or steal the field; Notes and Recents follow their delivery rules; a conflict is reported by command and does not overwrite the old chord; a refusal leaves a usable binding or an on-screen action; the binding persists.
- **Evidence.** Shortcut event log with timestamps, focus trace, binding JSON, and the conflict/refusal dialog PNG. Unit tests of the binding table are PART.
- **Current gate.** The private desktop does not receive the physical chord. 0.29.1 adds the fourth command and its binding tests; Windows C10 remains PART until a real input session exercises it.

### C11 · Tray

- **Native trigger.** In a real session with an active synthetic take: close the workspace to the tray; open the tray menu; use Utterlane Dashboard, Settings and Show HUD; hide the HUD; cancel Quit; confirm Quit; then run with no tray host.
- **Oracle.** The tray/menu-bar item exists and its accessible menu names all actions; Settings opens the same Settings dialog as the in-app gear and comes to the foreground without starting a take or moving an active take's focus; closing hides rather than quits; the take survives; Utterlane Dashboard focuses the workspace on the same page; Quit is last and its confirmation defaults to Cancel; with no tray the workspace opens and remains usable.
- **Evidence.** Tray/menu-bar screenshot or accessibility tree, process state before/after each action, and the no-tray PNG.
- **Current gate.** The Windows private desktop has no Explorer tray. The no-tray launch path is native; the tray itself is PART.

### C12 · Focus theft

- **Native trigger.** With an external editor and a known caret: show the HUD, hover, click Record, Stop, Recents and Settings, open the scale menu, drag the grip, resize an edge, and use the global Record/Stop shortcut. Then enter and leave Keyboard control.
- **Oracle.** For every ordinary action the foreground application and caret are unchanged; only Keyboard control changes them, and Escape restores the saved application and caret. No action may retarget an active take or lose text.
- **Evidence.** Focus trace before/after each action, editor marker before/after, and PNGs. The platform adapter's nonactivating show test is PART; it does not cover pointer actions.
- **Current gate.** A real input desktop or an equivalent native focus oracle is required.

### C13 · Fallback

- **Native trigger.** Force each unavailable surface: no tray, refused shortcut registration, failure to configure or show the HUD, no layer-shell, GNOME extension disabled, KDE component unavailable, portal missing.
- **Oracle.** The workspace remains reachable and shows Stop, recovery and results; the app says the floating surface is unavailable rather than pretending it exists; no crash, no false capability, no focus theft; the global shortcut and workspace route stay usable.
- **Evidence.** PNGs, the notice text, the process state and the failure injection command. A no-tray launch alone is PART.
- **Current gate.** Per-target failure injection exists only after the corresponding workstream lands.

## Return gates

| Gate | What it unblocks | Owner | Return condition |
| --- | --- | --- | --- |
| G-HOST-MAC | macOS C1–C13 | W3 + QA | A native macOS host with the W3 build and Xcode UI test target; TCC permissions can be granted in the test account. |
| G-HOST-X11 | X11 C1–C13 | W4 + QA | A Linux host with Xvfb/Openbox and a native X11 session; ImageMagick, xdotool/xprop, Openbox. |
| G-HOST-SWAY | sway C1–C13 | W5 + QA | A wlroots host or headless sway with layer-shell, `grim`, and a pointer/key injection tool; exact sway/wlroots versions recorded. |
| G-HOST-GNOME | GNOME C1–C13 | W6 + QA | A named GNOME Shell version with the extension installed and enabled; D-Bus and accessibility tools. |
| G-HOST-KDE | KDE C1–C13 | W7 + QA | A named Plasma/KWin version with the component installed and enabled; qdbus/kpackagetool6 and a focus oracle. |
| G-QA-TRANSPORT | C1, C2, C4 exact steps, C5, C9, C12, C13 | W1 + W3–W7 | The test-only `qa-hud` scenario/trace is implemented, cannot start capture, and is absent from release. |
| G-INPUT-DESKTOP | Windows C3/C6/C7/C8/C9/C10/C11/C12 native pointer, focus, shortcut and tray | QA + maintainer | An authorized isolated input session or VM where the real pointer, foreground editor, chords and Explorer tray are available. C9 additionally needs a native accessibility locator; the 2026-12-04 preflight exited 77. |
| G-W2 | C9 everywhere, C10 fourth command | W2 | 0.29.1 supplies the visible button, separate editable shortcut and tests. The cross-process focus/caret witness and native accessibility name remain open. |
| G-W3–G-W7 | The target rows | Each workstream | A committed candidate with the target-specific build and the checks above. |

## Packaging boundary

No package is accepted here. The 0.29.1 release executable is a candidate, not an accepted package. After the target cells pass, packaging adds a separate gate: install/upgrade/uninstall, offline launch, code signature/notarization or distribution policy, and the release artifact hash. The lead owns that gate and publication; this matrix only records the cells that must be true before it starts.
