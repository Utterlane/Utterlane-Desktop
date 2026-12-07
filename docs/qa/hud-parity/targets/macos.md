# macOS target runbook

Row owner: W3 implementation, independent QA witnesses. This host is Windows; **no macOS cell can run here**. The row is `NOCAND` because W3 has not produced a candidate, and host-blocked because this checkout has no macOS SDK, WindowServer or Xcode.

## Environment to record

```bash
sw_vers -productVersion
uname -m
system_profiler SPDisplaysDataType | grep -E 'Resolution|UI Looks like'
xcodebuild -version
swift --version
```

Record the Mac model, macOS build, architecture, display scaling and whether the app is signed/notarized. A development build is not installed-package acceptance.

## Required W3 harness

W3 must add a committed native harness, for example `docs/qa/hud-parity/harness/macos/hud_qa.swift`, with these subcommands and a stable output format:

- `window-id <title>`: print the `CGWindowID` of the named panel.
- `focus`: print the frontmost application bundle identifier and the focused accessibility element.
- `caret`: print the selected range and a hash of the synthetic marker text in the external editor; never print the text itself.
- `ax-dump <window-id>`: print role, title, description, value and enabled state for every accessible control.
- `shot <window-id> <path>`: capture the panel through `screencapture -x -l`.
- `pointer <action>`: post `CGEvent` mouse move/down/up/drag or key events; it must fail loudly when Accessibility permission is absent.

The harness and the AppKit QA scenario are part of the W3 candidate. Without them, C3, C6, C7, C8, C9, C10 and C12 remain BLOCK even on a macOS host.

## Build and run

```bash
cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml --features qa-hud
shasum -a 256 crates/iced-app/target/debug/utterlane
codesign -dv --verbose=4 crates/iced-app/target/debug/utterlane 2>&1 || true
QA=docs/qa/hud-parity/evidence/macos/<run>
mkdir -p "$QA/workspace"
crates/iced-app/target/debug/utterlane \
  --data-dir "$QA/workspace" \
  --qa-hud-scenario docs/qa/hud-parity/fixtures/hud-motion-v1.json \
  --qa-hud-trace "$QA/trace.jsonl"
```

The Xcode UI target, if W3 adds one, is run as:

```bash
xcodebuild test \
  -project native/macos/UtterlaneHud.xcodeproj \
  -scheme UtterlaneHudUITests \
  -destination 'platform=macOS' \
  -resultBundlePath "$QA/UtterlaneHud.xcresult"
```

Record the exact project/scheme W3 supplies; a command copied from another project is not evidence.

## Cell ledger

| Cell | Status | Native check | Evidence | Gate |
| --- | --- | --- | --- | --- |
| C1 capture state | NOCAND | Drive `hud-motion-v1`; capture idle, recording, Stop tail, unknown/measured/complete progress and result; assert the AppKit panel never says "Recording" before input. | `c1-*.png`, `trace.jsonl`, `ax-dump.txt` | G-HOST-MAC, G-QA-TRANSPORT, W3. |
| C2 waveform | NOCAND | The AppKit waveform view consumes the same meter on `CVDisplayLink` with a timer fallback; trace 3 s including the 300 ms stall; compare the painted envelope with the independent oracle. | `c2-*.png`, `trace.jsonl`, `waveform-check.json` | G-HOST-MAC, G-QA-TRANSPORT, W3. |
| C3 dot | NOCAND | Idle panel is the 44-point dot, green centre; recording is red; tap/hold/hover/drag through `CGEvent`; assert Start count is zero for hover/hold. | `c3-*.png`, `pointer.log`, `trace.jsonl` | G-HOST-MAC + Accessibility grant + W3. |
| C4 collapse | NOCAND | Three reveals and collapses per theme, OS Reduce Motion both values, retired `animate_hud` both values; sample panel width every 8 ms; expect intermediate widths and 180 ms settle. | `collapse-widths.json`, `c4-*.png` | G-HOST-MAC, W3. |
| C5 progress | NOCAND | 0/37/100%, unknown and measured labels, last caption preserved, older take superseded; assert fill and labels. | `c5-*.png`, `ax-dump.txt`, `trace.jsonl` | G-HOST-MAC, G-QA-TRANSPORT, W3. |
| C6 scale | NOCAND | Settings 100→150; right-click grip and Menu key; restart; negative-origin display; assert 1.5× panel and font cap height, persistence, endpoint disabling and Stop reachability. | `c6-*.png`, `preferences.json` | G-HOST-MAC + pointer grant, W3. |
| C7 drag | NOCAND | Drag the grip 80×40 with `CGEvent`; assert panel origin delta, unchanged size, zero Start/Stop, unchanged frontmost app. | `drag.json`, `c7-*.png`, `focus.log` | G-HOST-MAC + pointer grant, W3. |
| C8 edge resize | NOCAND | Eight handles, 40×30 outward; assert opposite edge fixed, 260-point minimum, persisted per mode, Stop not triggered. | `resize.json`, eight PNGs | G-HOST-MAC + pointer grant, W3. |
| C9 keyboard | NOCAND | Visible **Keyboard control** button plus separate editable shortcut; panel becomes key only on entry; Escape restores the editor and caret; ordinary click/hover does not. | `focus.log`, `caret-before-after.json`, `c9-*.png`, binding JSON | G-HOST-MAC, W2, W3. |
| C10 global shortcut | NOCAND | Register four commands, press with the editor focused, conflict and refusal cases, rebind and restart; assert one dispatch and unchanged editor focus. | `shortcut.log`, `conflict.png`, binding JSON | G-HOST-MAC + Accessibility grant, W2, W3. |
| C11 tray | NOCAND | Menu-bar item with Utterlane Dashboard, Settings, Show HUD, Quit last; Settings opens the in-app dialog and raises it without touching a take; close-to-menu-bar; active take survives; Quit confirmation defaults to Cancel. | menu-bar PNG or AX tree, process state | G-HOST-MAC, W3. |
| C12 focus theft | NOCAND | Show, hover, click, drag, resize, scale and shortcuts; assert frontmost app and caret unchanged; Keyboard control is the only explicit transfer. | `focus.log`, `caret-before-after.json` | G-HOST-MAC + Accessibility grant, W2, W3. |
| C13 fallback | NOCAND | Force panel creation/show failure and a refused shortcut; assert the workspace route, Stop/recovery/results and an explicit unavailable message. | `c13-*.png`, `notice.txt` | G-HOST-MAC, W3. |

## macOS-specific limits

- The panel must remain nonactivating with `canBecomeKeyWindow = false` by default. Entry into Keyboard control may make it key; ordinary clicks may not.
- A synthetic meter does not need microphone consent. Do not request microphone or screen-recording permission for these checks. Accessibility permission is needed only for posted events and focus/caret observation; record grant and denial separately.
- Do not reset TCC on the maintainer's normal account. Use a disposable test account or VM and record the reset command there.
- A debug build is not a signed or notarized package. Packaging, Gatekeeper and upgrade behavior are separate gates.
