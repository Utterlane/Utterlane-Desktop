# W7 — Exact Plasma/KWin test matrix

These are **requested test pins**, not installed-version observations, minimums, or supported ranges. Use an already provisioned, authorized Linux desktop logged into **Plasma Wayland**, preferably with a disposable user profile. Do not mix the test with KWin X11, Xwayland, GNOME, or sway. If one exact pin is unavailable, record it as unrun; any available version may be added as its own exact row with observed distro, package revisions, Qt/KDE versions and display configuration. Never infer one row from another.

| Row | Plasma Shell | KWin Wayland | LayerShellQt | Qt | Display configuration | Result |
| --- | --- | --- | --- | --- | --- | --- |
| K1 — first feasibility gate | 6.4.5 | 6.4.5 | 6.4.5 | 6.9.2 | Single output, 100%, 60 Hz | **BLOCKED** — no Plasma Wayland host |
| K2 — adjacent branch | 6.5.0 | 6.5.0 | 6.5.0 | 6.10.0 | Same single-output baseline | **BLOCKED** — no Plasma Wayland host |
| K3 — topology and scaling | 6.5.0 | 6.5.0 | 6.5.0 | 6.10.0 | 100% + 150%, negative-origin secondary output, 60 Hz plus a higher refresh rate where available | **BLOCKED** — no Plasma Wayland host or display topology |

Use the exact source SHA for each run. Record matching Qt Quick/Wayland/Qt D-Bus library versions from the local package database, LayerShellQt ABI/package revision, plasma/KWin build revisions, portal frontend and KDE backend versions, kernel, actual compositor globals/versions, keyboard layouts, compositor effects state, theme, scale and output topology. If the requested fixture refresh rate or display layout is substituted, identify it. Qt alone only qualifies QML loading; a layer-shell advertisement alone does not establish keyboard interactivity, focus return or usable work-area behavior.

## Preparation and commands

Inspect the session without changing it:

```sh
git rev-parse HEAD
git status --short --branch
cat /etc/os-release
uname -srmo
printf 'session=%s desktop=%s\n' "$XDG_SESSION_TYPE" "$XDG_CURRENT_DESKTOP"
plasmashell --version
kwin_wayland --version
qtpaths6 --qt-version
kscreen-doctor -o
wayland-info
dbus-send --session --print-reply --dest=org.freedesktop.portal.Desktop \
  /org/freedesktop/portal/desktop org.freedesktop.DBus.Properties.Get \
  string:org.freedesktop.portal.GlobalShortcuts string:version
node --test native/kde-hud/verify.cjs
qmllint -I native/kde-hud native/kde-hud/HudView.qml native/kde-hud/Fixture.qml
qml native/kde-hud/Fixture.qml
```

Use the installed Qt tool directory if tool names differ; record the actual commands and exit codes. The portal query establishes interface presence/version, not activation or user consent. Record the advertised `zwlr_layer_shell_v1` version and whether `OnDemand` is available. If absent or too old, leave keyboard entry unavailable and run unaffected passive/fallback cells when feasible. For the QML rehearsal, step through all states, both themes, small/large scales, narrow width, partial reveal via **Frame step**, disable/enable/reload, local move/resize and keyboard traversal. This has no native host or D-Bus; use it to settle load and view bugs before testing a bridge.

For the first native host probe, require an authorized isolated fixture session and already available Qt/KDE build/runtime artifacts; keep the host and fixture out of the Desktop build. First implement only the native surface + editor focus witness against synthetic state. Once it passes, attach the same fixture through an actual versioned D-Bus endpoint and test lifecycle and package relocation. Exact native host build, launch and receipt commands must come from that later candidate; this commit does not provide a host binary or build target. Any consuming Rust command must use `--locked --offline`. No download, installation, microphone or system-capture run, screenshot/recording, or publication is authorized by this prototype assignment. Test installed-package cells only with an explicitly authorized fixture component; record hashes and a text receipt from synthetic observations.

## Required cells

All native cells below are **unrun / BLOCKED** on the current Windows host. Execute K1 in order, and stop on a failed essential gate before increasing the package or app scope. Repeat the shared cells on K2; use K3 additionally for geometry, compositing and frame pacing. Suggested time box for the first native attempt: 45 minutes through teardown, after the exact host and slot are available.

| Gate | Exact exercise | Expected observation |
| --- | --- | --- |
| 1 · Passive surface, mask and keyboard authority | Place editor A's caret inside `left\|right`; repeat with a selected word and another editor window. Show the dot; hover, passive click, drag, edge resize, change scale, Hide and remap. Click transparent corners and just outside the rendered target, try ordinary window overlap, reserved panel, fullscreen and lock/unlock. Type sentinel `K7` after each operation. | Only visible HUD regions and handles receive their pointer events; outside regions reach the editor. No HUD key focus during passive actions; `K7` appears at the original caret or replaces the selection in the correct window. No HUD/commands available while locked, no reserved desktop area, no silent ordinary-window replacement. |
| 2 · Explicit Keyboard control | Through the visible button, then the global route from an expanded HUD and from the dot, request Keyboard control with editor A focused; correlate serial with actual keyboard-enter. Traverse forward/backward, use grip arrows and Shift+arrows, activate a visible control, open scale menu, Escape the menu, Escape keyboard control, type `K7`. Repeat with Hide, two editor windows, selected text, intervening switch to editor B, editor A exit, request denied, timeout, superseding serial and late keyboard-enter. | Only explicit entry gets keyboard input. Menus close first. Completing voluntary exit returns keystrokes to the exact live editor and caret/selection. No forced stale restoration, no `Exclusive` request or simulated key. Hidden shortcut is a no-op. Unavailable entry remains distinguishable from passive HUD loss. |
| 3 · Render-ready data and responsiveness | Synthetic 25 ms RMS samples in 100 ms batches; delay one to 125 ms and one past the six-sample reserve. Compare same publisher width/input with W5, active before Stop. Measure median/p95 frame intervals, missed 16.7 ms slots, wakeups and idle CPU/RAM. Inspect normal batches, partial reveal/collapse bounds, both color schemes, explicit override, OS effects disabled, and hidden/settled view. | No second waveform/reveal clock, steady motion through normal batches, bounded reserve exhaustion, no replay or rendered sequence gap caused by unrelated caption changes. HUD-only work at most 60 frame requests/sec and quiet when hidden/settled. `Read`/`Changed` coalesce while the consumer is deliberately stalled. |
| 4 · Capture-state and fixed intents | Short dot tap (999 ms or less), 1000 ms hold and move, hover timing per accepted value, outside release, touch cancel, down/up in one event batch; press Stop, change state before releasing; send duplicated request ID and old idle epoch after idle→live→idle. Run recording/loading, live text, Stop tail, unknown/partial/reset/full progress and a new take while the old one completes. | Exactly one guarded Record or Stop when applicable. Hold/hover/cancel/outside do not start a take; no Stop→Record reinterpretation, no restarted Stop tail. Mode/elapsed/caption persist through tail; no invented progress, static full fill, no previous-take visual on the new presentation. |
| 5 · Geometry and accessibility | Drag by held dot and grip; resize all eight handles at widths 260/400/540, scales 50/100/300%, normal and Lecture, while captions reflow. Exercise modifier/menu shortcuts, release on output removal and mixed-DPI reconfiguration. Reopen and check per-mode unscaled dimensions. Inspect accessible names, visible focus, disabled controls, numeric progress and stage announcements in both themes. | Stop remains reachable and dot stays at bar center, opposite edges fixed within usable bounds, automatic fit does not overwrite requested size. No stale grab or unreachable HUD after unplug. No per-frame accessibility announcements. |
| 6 · Global shortcuts independent of renderer | Verify W2's editable four commands, layout change, conflict, denied portal binding, portal restart, exact one execution per physical press, and app controls during any denial. Try explicitly configured compositor binding only when separately authorized and disable the matching portal route first. | Record/Stop, Notes and global Recents continue with disabled, absent or failed HUD wherever independently granted. `Keyboard control` is gated on a visible eligible renderer; no duplicate registrations. |
| 7 · D-Bus authorization, lifecycle and package | Probe a same-UID look-alike sender, invalid token, major mismatch, bus-owner replacement, capped/invalid frame, hide during read, app-first/helper-first shutdown, disable, reload, KWin restart, absent component or runtime library. Stage exact package offline and relocate it to a new trusted path. Exercise workspace/tray and current-take result recovery with the renderer down. | No state/commands for unverified peers, no caption/commands survive owner loss or reload, only one compatible renderer maps, no namespace auto-activation or output logs containing private text. The same take survives loss; workspace clearly reports the floating surface unavailable and remains reachable. The relocated component and host resolve only the pinned local runtime. |

Evidence: record each cell's `PASS`, `FAIL`, `BLOCKED` or `NOT RUN`, candidate SHA and clean status, exact environment, command or action, observed result and remaining limit. Use an editor assertion/sentinel and text counters rather than a screenshot for this assignment. Hash the component sources, approved native host binary, package and synthetic result receipts with `sha256sum`; keep hashes of distinct test candidates separate. No support or acceptance claim until actual native results cover the named combination.
