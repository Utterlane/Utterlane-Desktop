# GNOME Shell target runbook

Row owner: W6 implementation, independent QA witnesses. This host is Windows; **no GNOME cell can run here**. The row is `NOCAND` because W6 has not started. The integration is a versioned GNOME Shell extension that draws the HUD and receives state and commands over the W6 D-Bus contract. It must be explicitly installed and enabled; when it is not, the app keeps the shortcut and workspace route and says the floating surface is unavailable.

## Environment to record

```bash
gnome-shell --version
echo "$XDG_SESSION_TYPE $XDG_CURRENT_DESKTOP"
gnome-extensions --version
gdbus --version
busctl --version
```

Record the exact GNOME Shell version, session type (Wayland/X11), distribution, extension UUID and version, and whether the extension is in the user or system extension directory. W6 names the supported version matrix; this runbook does not assume that a result on one release carries to another.

## Install and enable

```bash
gnome-extensions install --force "$EXT_ZIP"
gnome-extensions enable "$UUID"
gnome-extensions info "$UUID"
gdbus introspect --session --dest "$APP_BUS" --object-path "$APP_PATH"
gdbus call --session --dest "$APP_BUS" --object-path "$APP_PATH" \
  --method "$APP_IFACE".GetDiagnostics
```

The extension and app must expose a read-only diagnostics call for QA: HUD rect, state, scale, reveal, progress and the focused application identifier. It must not return transcript text, document names or window titles. If W6 does not provide it, C1, C2, C4, C5 and C12 cannot be judged beyond screenshots and remain PART at best.

## Screenshot and focus

```bash
grim "$QA/full.png"                       # Wayland session
gnome-screenshot -f "$QA/full.png"        # X11 session, if used
gdbus call --session --dest "$APP_BUS" --object-path "$APP_PATH" \
  --method "$APP_IFACE".GetDiagnostics > "$QA/diagnostics.json"
```

Use the diagnostics rect to crop the HUD from the full screenshot. For a real caret witness, use the extension's test-only editor marker or an authorized VM with `ydotool`; do not install host input tools or change the maintainer's session. Do not use `org.gnome.Shell.Eval`; it is disabled in modern GNOME and is not a stable oracle.

## Cell ledger

| Cell | Status | Native check | Evidence | Gate |
| --- | --- | --- | --- | --- |
| C1 capture state | NOCAND | Drive the D-Bus state contract through idle, recording, tail, finishing and result; capture the extension HUD and diagnostics. | `c1-*.png`, `diagnostics.jsonl` | G-HOST-GNOME, W6, G-QA-TRANSPORT. |
| C2 waveform | NOCAND | Extension consumes the shared meter sequence/levels at the 60 Hz grid; trace 3 s with the scripted stall; compare with the independent oracle. | `diagnostics.jsonl` waveform fields, `c2-*.png` | G-HOST-GNOME, W6, G-QA-TRANSPORT. |
| C3 dot | NOCAND | Idle dot size/colour; tap, hold, hover and drag delivered through the extension or an authorized input session; no accidental Start. | `c3-*.png`, input log, state log | G-HOST-GNOME + input grant, W6. |
| C4 collapse | NOCAND | Reveal/collapse three times per theme; extension geometry trace at 8 ms; intermediate sizes and 180 ms settle; no OS motion dependency. | `collapse-widths.json`, `c4-*.png` | G-HOST-GNOME, W6. |
| C5 progress | NOCAND | 0/37/100%, unknown/measured labels, last caption, superseded take; diagnostics fill and labels. | `c5-*.png`, `diagnostics.jsonl` | G-HOST-GNOME, W6, G-QA-TRANSPORT. |
| C6 scale | NOCAND | 100/150/300 from Settings and the grip menu; extension rect and font height; persistence and work-area clamp. | `c6-*.png`, `preferences.json`, `diagnostics.jsonl` | G-HOST-GNOME + pointer grant, W6. |
| C7 drag | NOCAND | Drag the grip; extension panel origin delta, unchanged size/take, focused app unchanged. | `drag.json`, `focus.log` | G-HOST-GNOME + pointer grant, W6. |
| C8 edge resize | NOCAND | Eight handles; opposite edge fixed, minimum width, persistence per mode, Stop not triggered. | `resize.json`, eight PNGs | G-HOST-GNOME + pointer grant, W6. |
| C9 keyboard | NOCAND | Visible **Keyboard control** button and separate shortcut; extension grants key focus only on entry; Escape restores the previous app and caret; ordinary click/hover does not. | `focus.log`, `caret.json`, `c9-*.png` | G-HOST-GNOME, W2, W6. |
| C10 global shortcut | NOCAND | Extension keybinding or portal shortcut for Record/Stop, Notes, Recents and Keyboard control; conflict/refusal; editor focused. | `shortcut.log`, binding JSON | G-HOST-GNOME, W2, W6. |
| C11 tray | NOCAND or UNSUPPORTED | GNOME has no built-in tray. Verify the chosen StatusNotifier/AppIndicator route if W6 supports one; otherwise verify the workspace/no-tray fallback and label the cell UNSUPPORTED for the named version. | tray PNG/AX tree or `c11-fallback.png` | G-HOST-GNOME, W6. |
| C12 focus theft | NOCAND | Show, hover, click, drag, resize, scale and shortcut; diagnostics focus identifier and caret unchanged; only Keyboard control transfers. | `focus.log`, `caret.json` | G-HOST-GNOME + input grant, W2, W6. |
| C13 fallback | NOCAND | Disable the extension with `gnome-extensions disable "$UUID"`; start the app; assert workspace route, Stop/recovery/results and an explicit "floating surface unavailable" message. | `c13-*.png`, `notice.txt` | G-HOST-GNOME, W6. |

## GNOME-specific limits

- The extension is an independently installed, versioned component. An enabled extension in one GNOME release is not evidence for another.
- GNOME Shell extensions run inside the compositor. A crash or error in the extension must not crash the app or lose a take; test the disabled/unavailable path.
- Do not use GNOME Shell Eval or private APIs as the oracle. Use the documented D-Bus diagnostics and the accessibility tree.
- A nested `gnome-shell --nested --wayland` run is a smoke environment for drawing and D-Bus. Focus, global shortcuts, tray and real seat behavior need a real VM/session.
