# sway/wlroots Wayland target runbook

Row owner: W5 implementation, independent QA witnesses. This host is Windows; **no Wayland cell can run here**. The row is `NOCAND` because W5 is at the research/spike stage. The scope is wlroots layer-shell, prioritised for sway. GNOME, KDE and other Wayland compositors are separate rows; a sway result never stands for them.

## Environment to record

```bash
sway --version
wayland-info | grep -E 'wlr-layer-shell|wlr-virtual-pointer|zwp_virtual_keyboard|interface: wl_seat'
echo "$XDG_SESSION_TYPE $XDG_CURRENT_DESKTOP"
swaymsg -t get_version
swaymsg -t get_outputs
```

Record the exact sway, wlroots, Mesa/renderer and portal versions. Record whether the session is headless or a real seat, and whether `wlrctl`, `wtype`, `grim` and `waybar` are present.

## Headless sway smoke

```bash
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman
sway -c docs/qa/hud-parity/harness/wayland/sway-qa.conf &
export SWAYSOCK=$(ls /run/user/"$(id -u)"/sway-ipc.*.sock | head -1)
swaymsg -t get_version
swaymsg -t get_outputs
```

The QA config must create `HEADLESS-1` at a recorded resolution and one seat. If the compositor cannot create a seat without a device, use an authorized VM with a virtual seat; do not change the maintainer's live session.

Run:

```bash
WAYLAND_DISPLAY=wayland-1 crates/iced-app/target/debug/utterlane \
  --data-dir "$QA/workspace" --no-tray \
  --qa-hud-scenario docs/qa/hud-parity/fixtures/hud-motion-v1.json \
  --qa-hud-trace "$QA/trace.jsonl" &
grim -o HEADLESS-1 "$QA/full.png"
```

Find the HUD rect from the trace, then crop with `grim -g "x,y wxh" "$QA/hud.png"`. `swaymsg -t get_tree` does not list layer surfaces, so do not use it as the HUD existence oracle. `wayland-info` must show `zwlr_layer_shell_v1`; record the version.

## Pointer, keyboard and focus

```bash
wlrctl pointer move 400 300
wlrctl pointer click left
wtype 'caret-marker'
swaymsg -t get_tree | jq -r '.. | objects | select(.focused == true) | .app_id'
```

`wlrctl` uses `zwlr_virtual_pointer_v1`; if the compositor denies it, record that and use an authorized VM with a real seat. Do not infer pointer support from a layer-shell surface appearing.

For keyboard control, a layer surface's `keyboard_interactivity` must be `none` by default and may become `on_demand` only while the explicit Keyboard control is active. If sway or the layer-shell protocol version cannot change it, record **UNSUPPORTED** for C9 and prove the workspace/global-shortcut fallback. Do not silently take keyboard focus.

Global shortcuts: record the exact mechanism. Sway has no native xdg GlobalShortcuts portal on many builds; a compositor binding that invokes the app's command is the fallback, not a portal success. Check the portal separately:

```bash
busctl --user introspect org.freedesktop.portal.Desktop \
  /org/freedesktop/portal/desktop org.freedesktop.portal.GlobalShortcuts 2>&1 | head -20
```

## Cell ledger

| Cell | Status | Native check | Evidence | Gate |
| --- | --- | --- | --- | --- |
| C1 capture state | NOCAND | Headless sway with `hud-motion-v1`; capture idle, recording, tail, finishing, result; repeat on a real sway seat. | `c1-*.png`, `trace.jsonl` | G-HOST-SWAY, G-QA-TRANSPORT, W5. |
| C2 waveform | NOCAND | Layer-shell HUD consumes the shared meter; trace 3 s with the scripted stall; compare with the independent oracle. | `trace.jsonl`, `c2-*.png`, `waveform-check.json` | G-HOST-SWAY, G-QA-TRANSPORT, W5. |
| C3 dot | NOCAND | Virtual pointer tap, hold, hover, drag and release outside; idle green and recording red; no accidental Start. | `c3-*.png`, pointer log, trace | G-HOST-SWAY + virtual pointer grant, W5. |
| C4 collapse | NOCAND | Width trace at 8 ms, both themes, no OS motion dependency; intermediate widths and 180 ms settle. | `collapse-widths.json`, `c4-*.png` | G-HOST-SWAY, W5. |
| C5 progress | NOCAND | 0/37/100%, unknown/measured labels, superseded take; layer surface redraw. | `c5-*.png`, trace | G-HOST-SWAY, G-QA-TRANSPORT, W5. |
| C6 scale | NOCAND | 100/150/300 via Settings and grip menu; virtual pointer and keyboard; persistence and work-area clamp. | `c6-*.png`, `preferences.json` | G-HOST-SWAY + pointer/keyboard grant, W5. |
| C7 drag | NOCAND | Virtual pointer drag of the grip; origin delta, unchanged size/take, focused app unchanged. | `drag.json`, `focus.log` | G-HOST-SWAY + pointer grant, W5. |
| C8 edge resize | NOCAND | Eight handles via virtual pointer; opposite edge fixed, minimum width, persistence. | `resize.json`, eight PNGs | G-HOST-SWAY + pointer grant, W5. |
| C9 keyboard | NOCAND | Explicit Keyboard control only; `keyboard_interactivity` transition; Escape returns focus; otherwise UNSUPPORTED with fallback. | `keyboard-interactivity.log`, `focus.log`, `c9-*.png` | G-HOST-SWAY, W2, W5. |
| C10 global shortcut | NOCAND | Portal if present, otherwise compositor binding; Record/Stop and Recents with an editor focused; conflict/refusal. | `shortcut.log`, portal introspection, binding config | G-HOST-SWAY, W2, W5. |
| C11 tray | NOCAND | StatusNotifier host (for example `waybar` with its tray module); close-to-tray, Show HUD, Restore, Quit last; no-host fallback. | tray PNG/AX tree, process state | G-HOST-SWAY + tray host, W5. |
| C12 focus theft | NOCAND | Pointer and shortcut actions leave the editor focused; only explicit Keyboard control changes focus. | `focus.log`, `caret.txt` | G-HOST-SWAY + input grant, W2, W5. |
| C13 fallback | NOCAND | Run on a compositor without layer-shell (or deny the protocol) and with the portal absent; assert workspace route and explicit unavailable message. | `c13-*.png`, `notice.txt` | G-HOST-SWAY and a second compositor, W5. |

## Wayland-specific limits

- Layer-shell is a wlroots protocol. A GNOME or KDE result is not a sway result, and a sway result is not a GNOME or KDE result.
- A layer surface does not automatically receive pointer or keyboard input. Test the seat, the layer-shell version and the compositor policy separately.
- `grim` captures the output, not a layer surface. Use the trace rect to crop and record the crop command.
- Never claim a universal Wayland overlay. The only claimed scope is the named sway/wlroots session, with fallback elsewhere.
