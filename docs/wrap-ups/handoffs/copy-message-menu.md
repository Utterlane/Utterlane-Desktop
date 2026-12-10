# Copy message menu

**Scope and verdict:** Closed for the shared Iced HUD and the Home message surfaces. A user can copy any presented error or notice through right-click **Copy message** without a permanent button, and a left click never copies. The Home and HUD paths were verified by the full Iced suite and by headless composited images in both schemes.

**Candidate verified:** `efadadd743f50664ca26a0d3105f284d2b9d043c` on `feat/copy-message`, based on `2e2c03778f07a341ede36832d8d7b3df7bf28494` (`main`, Desktop 0.31.2). The handoff commit is documentation-only. Pull request: [Utterlane-Desktop #7](https://github.com/Utterlane/Utterlane-Desktop/pull/7).

## Journey and failure matrix

| ID | Journey or failure | Required scope | Observed result | Evidence | Status |
| --- | --- | --- | --- | --- | --- |
| J1 | Right-click the HUD message area, choose **Copy message** | Full presented message, full caption, multi-line diagnostic; no left-click copy | Payload joins the discard warning, the complete caption, recognition status, speaker excerpt and the complete warning; the menu opens only from the right button | `app::message_menu::tests::hud_copy_payload_keeps_the_full_caption_and_multiline_error`, `app::hud::tests::message_menu::tests::the_menu_payload_is_the_complete_message_area`, widget right/left press tests | Pass |
| J2 | HUD menu keeps the take and window behaviour | Anchor, scale, reveal, collapsed state, bar sizes, active take and caption unchanged; nonactivating; menu fits the reserved height | All listed state is preserved; the inline command fits the seeded height | `opening_and_escaping_preserve_placement_scale_expansion_and_the_take`, `the_inline_copy_command_fits_the_reserved_window_height` | Pass for the Iced surface; native OS focus not observed |
| J3 | HUD keyboard access | Keyboard visit reaches the message area; Menu/Shift+F10 opens; Escape closes | The message area is a focusable control inside the visit scope; Escape closes before HUD discard handling | Same module; `hud_key` review | Pass at the Iced/focus-model level; native key delivery on a real HUD not exercised |
| J4 | Home notice, warning, platform notice and shortcut notice | Right-click **Copy message** with the whole text, including the Notes shortcut notice | Each surface wraps the complete string; the payload keeps newlines and is resolved when Copy runs | `home_notices_and_the_saved_take_message_are_copied_whole` | Pass |
| J5 | Saved-take failure card | Right-click the card message; existing keyboard actions unchanged | The header is a pointer-only target; the existing first Tab/Enter action order is preserved | Full suite recovery keyboard tests; `a_pointer_only_target_does_not_add_a_tab_stop` | Pass |
| J6 | Left click, Escape and click-away | Left click unchanged; Escape and click elsewhere dismiss; no copy on left | Widget left press emits nothing; Escape closes and returns focus; the Home dismiss layer does not swallow the click | Widget and app tests | Pass |
| J7 | Confirmation and failure | Brief **Copied**; failure keeps the command and states the reason | Success shows the chip and expires after 1.8 s; failure stores the reason and re-enables the command | `copy_marks_the_command_busy_and_only_the_matching_serial_expires_the_chip`; panel rendering test | Pass |
| J8 | Both color schemes | Menu and confirmation render in light and dark | Both states paint paper, ink and the success accent in both schemes | `the_message_menu_and_copied_chip_paint_in_both_themes` | Pass |

## Evidence

- Full `crates/iced-app` suite: 207 tests, 206 passed, 0 failed, 1 ignored, Rust 1.100.1, Windows 11, `--locked --offline`, isolated build target.
- Focused copy-message suite: 17 passed before the final pointer-only test; the final full suite includes all 18 new tests.
- Composited headless images of Home and the HUD with the menu open in both schemes were inspected. They contain synthetic messages only; they remain in the local scratch evidence folder and are not committed.
- Design reference: [design kit message copy pattern](../../design-kit/README.md).

## Known defects

None identified in the tested scope.

## Untested paths and limits

- Native OS focus and nonactivation were not observed with a real HUD window. The change adds no platform activation call and stays inside the existing nonactivating HUD; the ignored Windows private-desktop test was not run.
- The AppKit and GNOME/Wayland native HUD adapters were not modified; this menu is available on the shared Iced HUD, not those separate native surfaces.
- The Home keyboard open falls back to a fixed near-top-left position because the card's window position is not available outside the scrollable. The menu is keyboard-operable but not anchored to the card on that path.
- The HUD background-click dismissal uses the existing scale-menu pattern and consumes that click; the Home dismiss layer passes the click through. This is a presentation difference, not a copy-path difference.

## Revisit triggers

- A macOS or GNOME/Wayland HUD change should add the equivalent menu or record why that surface omits it.
- A native focus audit should observe copy and menu opening while another application keeps OS focus.
- A future layout change to the HUD message area should recheck the fixed menu seed height against the measured output.
