# KDE Plasma target runbook

Row owner: W7 implementation, independent QA witnesses. This host is Windows; **no Plasma cell can run here**. The row is `NOCAND` because W7 has not started. The integration is a KWin script or QML component that draws the HUD and receives state and commands over the W6 D-Bus contract. It must be explicitly installed and enabled; when it is not, the app keeps the shortcut and workspace route and says the floating surface is unavailable.

## Environment to record

```bash
plasmashell --version
kwin_wayland --version 2>/dev/null || kwin_x11 --version
kpackagetool6 --version
qdbus6 --version
echo "$XDG_SESSION_TYPE $XDG_CURRENT_DESKTOP"
```

Record the exact Plasma and KWin versions, Wayland/X11 session, distribution, component package type (KWin/Script or Plasma/Applet), component version and installation scope. W7 names the supported Plasma/KWin version matrix; one release is not evidence for another.

## Install and enable

Use the exact package type W7 supplies. For a KWin script:

```bash
kpackagetool6 --type KWin/Script -i "$PACKAGE"
kwriteconfig6 --file kwinrc --group Plugins --key "$SCRIPT_ENABLED" true
qdbus6 org.kde.KWin /KWin reconfigure
qdbus6 org.kde.KWin /KWin org.kde.KWin.getScripts
```

For a Plasma applet, replace the type and enable it through the Plasma configuration. Record the actual command, not this template, in the manifest. The component and app must expose the W6 read-only diagnostics call through D-Bus:

```bash
busctl --user list | grep -i utterlane
qdbus6 "$APP_BUS" "$APP_PATH" "$APP_IFACE".GetDiagnostics
```

The diagnostics return HUD rect, state, scale, reveal, progress and a focused application identifier. No transcript, document name or window title.

## Screenshot and focus

```bash
spectacle -b -n -o "$QA/full.png"        # KDE screenshot tool
grim "$QA/full.png"                       # Wayland alternative
qdbus6 "$APP_BUS" "$APP_PATH" "$APP_IFACE".GetDiagnostics > "$QA/diagnostics.json"
```

Use the diagnostics rect to crop the HUD. For focus, use KWin's supported scripting query or a test-only diagnostics field; `kdotool` is acceptable only when its version and KWin compatibility are recorded. Do not install input tools on the maintainer's session.

## Cell ledger

| Cell | Status | Native check | Evidence | Gate |
| --- | --- | --- | --- | --- |
| C1 capture state | NOCAND | Drive idle, recording, tail, finishing and result through the D-Bus contract; capture the component and diagnostics. | `c1-*.png`, `diagnostics.jsonl` | G-HOST-KDE, W7, G-QA-TRANSPORT. |
| C2 waveform | NOCAND | Component consumes the shared meter at the 60 Hz grid; trace 3 s with the scripted stall; compare with the independent oracle. | `diagnostics.jsonl`, `c2-*.png` | G-HOST-KDE, W7, G-QA-TRANSPORT. |
| C3 dot | NOCAND | Idle dot size/colour; tap, hold, hover and drag; no accidental Start; red recording. | `c3-*.png`, input log | G-HOST-KDE + pointer grant, W7. |
| C4 collapse | NOCAND | Three reveals/collapses per theme; component geometry trace at 8 ms; intermediate sizes and 180 ms settle. | `collapse-widths.json`, `c4-*.png` | G-HOST-KDE, W7. |
| C5 progress | NOCAND | 0/37/100%, unknown/measured labels, last caption, superseded take; diagnostics fill and labels. | `c5-*.png`, `diagnostics.jsonl` | G-HOST-KDE, W7, G-QA-TRANSPORT. |
| C6 scale | NOCAND | 100/150/300 from Settings and the grip menu; component rect and font height; persistence and work-area clamp. | `c6-*.png`, `preferences.json` | G-HOST-KDE + pointer grant, W7. |
| C7 drag | NOCAND | Drag the grip; component origin delta, unchanged size/take, focused app unchanged. | `drag.json`, `focus.log` | G-HOST-KDE + pointer grant, W7. |
| C8 edge resize | NOCAND | Eight handles; opposite edge fixed, minimum width, persistence per mode, Stop not triggered. | `resize.json`, eight PNGs | G-HOST-KDE + pointer grant, W7. |
| C9 keyboard | NOCAND | Visible **Keyboard control** button and separate shortcut; KWin component takes key focus only on entry; Escape restores the previous app and caret; ordinary click/hover does not. | `focus.log`, `caret.json`, `c9-*.png` | G-HOST-KDE, W2, W7. |
| C10 global shortcut | NOCAND | KGlobalAccel or portal shortcut for Record/Stop, Notes, Recents and Keyboard control; conflict/refusal; editor focused. | `shortcut.log`, binding JSON | G-HOST-KDE, W2, W7. |
| C11 tray | NOCAND | Plasma system tray/StatusNotifier: close-to-tray, Show HUD, Restore, Quit last; no-host fallback. | tray PNG/AX tree, process state | G-HOST-KDE, W7. |
| C12 focus theft | NOCAND | Show, hover, click, drag, resize, scale and shortcut; diagnostics focus identifier and caret unchanged; only Keyboard control transfers. | `focus.log`, `caret.json` | G-HOST-KDE + input grant, W2, W7. |
| C13 fallback | NOCAND | Disable/remove the KWin script or QML component; start the app; assert workspace route, Stop/recovery/results and an explicit "floating surface unavailable" message. | `c13-*.png`, `notice.txt` | G-HOST-KDE, W7. |

## Plasma-specific limits

- A KWin script and a Plasma applet have different lifecycles and permissions. Record which one W7 ships and test that exact type.
- KWin scripting can be disabled by the session or by a future Plasma release. The component must fail closed to the workspace route; test the disabled path.
- A Plasma 6 result is not evidence for Plasma 5, and vice versa. The version matrix is part of W7's acceptance.
- The component must not receive transcript content. The D-Bus diagnostics for QA carry presentation state only.
