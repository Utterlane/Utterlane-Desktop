# HUD Keyboard control icon handoff

Date: 2026-12-07

Repository: `C:/git/Utterlane-Desktop`, worktree `.worktrees/hud-keyboard-icon`, branch `feat/hud-keyboard-icon` from `origin/main` `dec330c`.

Scope: the maintainer-approved HUD interface change that turns the labelled Keyboard control button into an icon-only top-row control between the move grip and Record, removes the band it occupied, and records the pattern in the design kit. No capture, recognition, retention, paste or shortcut behaviour changes.

Verdict: source-complete for every HUD surface: Iced, AppKit, GNOME, KDE and the wlroots layer-shell helper. Windows Iced is verified natively in both themes and at 400 logical width, plus deterministic renders at 260. The AppKit panel, GNOME Shell extension, KDE component and wlroots helper were changed in source but not compiled, built or rendered on this Windows host. Native Keyboard control entry and Escape remain blocked by the pre-existing private-desktop foreground limit.

## Journeys and failures

| ID | Required scope | Start → action | Expected outcome | Observed | Evidence | Status |
| --- | --- | --- | --- | --- | --- | --- |
| K1 | Windows Iced, 400 wide, both themes | Expanded HUD at 200% scaling → native capture | One 40-unit bar: grip, keyboard icon, Record, waveform and four trailing icons; no band below | Bar 800×80 physical (was 800×140), icon present left of Record | [native light](../../qa/hud-parity/evidence/windows/2026-12-07-keyboard-icon/native-light-400.png), [native dark](../../qa/hud-parity/evidence/windows/2026-12-07-keyboard-icon/native-dark-400.png) | pass |
| K2 | Iced shared view, 260 and 400, both themes | Render the production view → measure ink and bar | 16-unit glyph, bar baseline, no extra band, waveform ≥ 100 units | Glyph 14×10 px with centre 19.5, Record dot centre 19.5, bar 40; 260 keeps 104 units | [manifest](../../qa/hud-parity/evidence/windows/2026-12-07-keyboard-icon/manifest.md), `keyboard_control_shares_the_top_row_at_both_widths_and_themes` | pass |
| K3 | Iced keyboard traversal | Focus the grip → Tab | Grip → keyboard control → Record; activation sends `HudKeyboardControl` | Exact order and message observed in the widget tree | `real_hud_grip_and_stop_are_separate_tab_stops_and_caption_layout_measures_wrapped_lines` | pass |
| K4 | Windows native ordinary click keeps focus | Click any HUD control while an external editor is focused | Editor keeps focus; only explicit Keyboard control transfers it | Not re-observed; the nonactivating window path is unchanged and the C9 preflight still cannot give the editor foreground focus on a private desktop | [manifest limits](../../qa/hud-parity/evidence/windows/2026-12-07-keyboard-icon/manifest.md) | blocked (pre-existing) |
| K5 | AppKit panel | Build → show the HUD at 260 and 400 in both schemes | Keyboard icon left of Record, one utility band, drawn glyph at 16 points, Tab order grip → keyboard → Record | Source and column maths only; no macOS host | `primary_row` test, `panel.rs`, `display_link.m` | not run |
| K6 | GNOME Shell and KDE Plasma | Install → render → Tab through the row | Icon left of Record, accessible name "Keyboard control", no labelled slot | Source and non-native suites only | `protocol.test.js` 13 pass, `verify.cjs` 7 pass, `package.test.py` 2 pass | not run (native) |
| K7 | wlroots layer-shell helper | Build on Linux → reveal on sway → Tab and click | Icon left of Record, four utility labels sharing the strip, Enter activates `KeyboardEnter` | Source only; Linux-only dependencies | `native/wayland-hud/src/surface.rs` | not run |
| K8 | Editable global shortcut | Settings → Hotkeys → rebind Keyboard control | Same command and conflict handling as before | Unchanged command path; 68 platform-action tests pass | `cargo test --manifest-path crates/platform-actions/Cargo.toml` | pass |

## Known defects

None identified. The Windows Keyboard control native entry/Escape witness is not a product defect: it stops before entering the visit because the private desktop does not grant the separate editor foreground focus, as recorded for 0.29.1.

## Untested paths

- Native macOS panel compile, layout, drawn glyph and Tab order.
- GNOME Shell and KDE Plasma rendering, hit testing and accessibility.
- wlroots helper compile and sway rendering.
- A resized native HUD at 260; the narrow evidence comes from the shared Iced view renderer.
- Native Keyboard control entry, Escape return and editor caret restoration (C9).

## Evidence and design record

- Native and rendered frames, measurements and limits: [2026-12-07 keyboard icon manifest](../../qa/hud-parity/evidence/windows/2026-12-07-keyboard-icon/manifest.md).
- Before frames with the labelled band: [2026-12-04-01](../../qa/hud-parity/evidence/windows/2026-12-04-01/manifest.md).
- Design kit: the [HUD Keyboard control paragraph and Expanded row](../../design-kit/README.md#recording-hud-and-tray) record the icon-only top row, its 16-unit/1.65-stroke glyph, the accessible name and tooltip, and that the mockup predates the native control.
