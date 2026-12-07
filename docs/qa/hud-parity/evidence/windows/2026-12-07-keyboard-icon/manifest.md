# Keyboard control moves into the HUD top row · 2026-12-07

Scope: an interface change approved by the maintainer. The labelled **Keyboard control** button becomes an icon-only control between the move grip and Record, and the band it occupied is removed. No capture, recognition, retention or delivery behaviour changes.

Source: `973720c` on `feat/hud-keyboard-icon`, branched from `origin/main` `dec330c`.

## Before

The published 0.29.1 HUD put a labelled **Keyboard control** button in a second band under the bar. The captured before frames are the accepted Windows evidence, kept unchanged in the earlier run:

- [light, 400×70 logical (800×140 physical)](../2026-12-04-01/hud-motion-light-expanded.png)
- [dark, 400×70 logical (800×140 physical)](../2026-12-04-01/hud-motion-dark-expanded.png)
- [0.29.1 release candidate, `589b635…`](../2026-12-04-01/candidate-release.json)

The second band accounted for 30 logical units of the 70-unit expanded bar.

## After

Native Windows Iced HUD at 400 logical width, 200% display scaling. The same `Utterlane · Floating controls` window, seeded `collapse_hud: false` and the fixture workspace used by the established HUD motion smoke:

- [native light, 400×40 logical (800×80 physical)](native-light-400.png)
- [native dark, 400×40 logical (800×80 physical)](native-dark-400.png)
- [light timing and widths](native-light-timing.json)
- [dark timing and widths](native-dark-timing.json)
- [candidate provenance](native-candidate.json)

The expanded bar is now 40 logical units in both themes: the 30-unit keyboard band is gone. Both captures show the move grip, the keyboard glyph, the Record dot, the waveform with its inline mode name, then Recents, Settings, Show main window and Hide on one row.

The same production `view` is rendered deterministically by the new Iced test at the compact default and the 260-point minimum, in both schemes, with the layout assertions disabled only for capture:

- [light 400](hud-light-400.png) · [dark 400](hud-dark-400.png)
- [light 260](hud-light-260.png) · [dark 260](hud-dark-260.png)

Measured from those frames with the bar's own slot width:

| Width | Slot | Keyboard ink box | Glyph centre | Record dot centre | Bar |
| --- | --- | --- | --- | --- | --- |
| 400, light | 28 | 14×10 px | y 19.5 | y 19.5 | 40 |
| 400, dark | 28 | 14×10 px | y 19.5 | y 19.5 | 40 |
| 260, light | 20 | 14×10 px | y 19.5 | y 19.5 | 40 |
| 260, dark | 20 | 14×10 px | y 19.5 | y 19.5 | 40 |

The 24-unit keycap plus its 1.65 stroke renders as a 14.4×9.8 px box inside the shared 16-unit icon box, so the ink box is 14×10 px at 1×. It sits on the same baseline as the Record dot and the neighbouring 16-unit icons. At 260 the seven pointer slots tighten from 28 to 20 units while the glyph keeps its optical size; the waveform keeps 104 units, above the 100-unit floor that the updated `tool_width` test protects.

## Checks run

| Check | Result |
| --- | --- |
| `cargo test --manifest-path crates/platform-actions/Cargo.toml` | 68 passed, 1 ignored. Includes `the_top_row_places_the_keyboard_control_between_the_grip_and_record` and `panel_keeps_every_utility_on_one_band_at_the_minimum_width`. |
| `cargo test --manifest-path crates/iced-app/Cargo.toml` | 179 passed, 1 ignored. Includes the tab order grip → keyboard → Record and `keyboard_control_shares_the_top_row_at_both_widths_and_themes`. |
| `node --test native/gnome-hud/protocol.test.js` | 13 passed. |
| `node --test native/kde-hud/verify.cjs` | 7 passed. |
| `python -B native/gnome-hud/package.test.py` | 2 passed, including the packaged lifecycle and constrained layout. |
| `windows_iced_smoke.py <candidate> --hud-motion` | `PASS light-hud-motion`, `PASS dark-hud-motion`. Collapse/reveal intermediates 21/21 per theme; no capture journal or speech job. |
| `windows_hud_keyboard_focus.py <candidate>` | The new locator found the icon in both themes from the Record dot at `(155.5, 39.5)`, one 56 px slot left to `(100, 40)` at 200% scaling. The run then returned **77 UNVERIFIED** at the same pre-existing blocker as 0.29.1: this private desktop does not give the external editor foreground focus, so entry, Escape and caret return were not witnessed. |
| GDK/Qt syntax | `hud.js` parses as an ES module; the QML files have no local parser on this host. |
| wlroots helper | `native/wayland-hud/src/surface.rs` parses under `rustfmt`; its Linux-only `wlroots-hud` dependencies cannot be built on this host. |

## Limits

- macOS AppKit: the panel, layout, Tab order and drawn glyph were changed in source but not compiled or run here; this host is Windows. The pure column maths is covered by the new `platform-actions` test, which runs on Windows.
- GNOME Shell and KDE Plasma: the extension and QML were changed in source and their non-native test suites passed, but neither surface was installed or rendered here.
- wlroots layer-shell helper: the canvas layout and drawn glyph were changed in source but not compiled (Linux-only dependencies) or run on a sway session.
- Native Keyboard control entry and Escape were not witnessed: the C9 preflight still cannot obtain foreground focus on a never-selected private desktop, and this change neither causes nor fixes that environment limit. Within the widget tree, the focused-tab test proves grip → keyboard → Record and the button's activation message.
- The narrow frames come from the shared Iced view renderer at 1×, not from a resized native window. The native captures cover 400 logical width only.
- The native candidate is a debug build; the captures are rendering and layout evidence, not a performance or release qualification.
