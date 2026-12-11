# Native Linux HUD validation — 2026-12-11

**Verdict:** The Linux compile and X11 milestone was preserved. The direct Wayland matrix is partial: GNOME and Plasma mapped the paired HUD in both themes and preserved a normal editor's caret during passive HUD interaction. Sway demonstrated the missing-helper fallback. None of these rows establishes full parity or release qualification.

The retained baseline is `326d92d07c411002bbd0858fad96213f361af456` ([exact-main Linux and Windows CI](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48693408321)). The local follow-up is `614c37cf22cb79ac1b42f5b1d03e857f17a13cd7` for GNOME Shell stacking and `242ef9620537baf798c6e2f8b3bf3559d06f2c84` for typed LayerShellQt anchors. Desktop app `0.35.3` and platform actions `0.7.1` were used; the KDE component is `0.1.0`. No release was made for these two local fixes.

## Journey and failure evidence

Environment: one Hyper-V Ubuntu 26.04.1 LTS guest, kernel `7.0.0-44-generic`. GNOME, Plasma and sway ran sequentially as active Wayland sessions on `seat0`, driving the Hyper-V virtual display directly; there were no nested runs. The UI fixtures used synthetic data; no full capture ran. Native screenshots, text sentinels, receipts and full artifact hashes are in the private QA evidence store.

| Requirement | Start → action → expected outcome | Result and limit |
| --- | --- | --- |
| X11 baseline | On `18a55ce14ad4237b3898bfe57b4cfd4d81b77988`, show the idle HUD, expand it, then let it collapse with normal compositing. | Retained witness: 44×44 → 400×40 → 44×44 under picom. Removing picom produced black backing; restarting it restored transparency. |
| GNOME 50.1 Show, raise and caret | Open and re-show from the workspace; bring a normal editor in front, use passive Hide, then type at the original caret. | Observed in light and dark on the exact `614c37c` app/extension pair. Raise serial advanced and the mapped panel remained over the normal window. Hide acknowledged and markers landed at the original caret. A forced loss of Shell sibling order was covered by the packaged test only. |
| GNOME Shell popup ordering | With HUD visible, open Shell chrome at overlapping bounds; the popup takes priority. | Partial: the packaged regression proves the sibling boundary. Native terminal popup was adjacent only; a native grip drag did not place the HUD under the Shell menu. |
| GNOME collapsed interaction | Hover for the approved 115 ms or hold the idle dot; the HUD expands without starting capture. | The dot mapped. Hover and one long hold did not expand it in the direct test; the threshold could not be measured. |
| Plasma 6.6.7 layer role and passive caret | Install the pinned helper, Show and re-show, then interact while a normal editor is active. | LayerShellQt `6.6.4`, Qt `6.10.2`, layer-shell v5. Scoped permission correction was needed for default install; a fresh dark install used `umask 077`. KWin's layer-window count fell from three to two when the exact helper was revoked. Both themes mapped over an editor; light outside-click and Hide preserved the caret, and dark Hide also delivered its sentinel suffix. |
| Plasma explicit keyboard entry | Click Keyboard control; require actual keyboard focus, then Escape and type at the original caret. | Failed on this setup: `enter` was acknowledged, then `pending → unavailable → inactive` with no `focused`. The combined dark sentinel was missing its initial letter. Cause of keyboard refusal and the missing letter has not been isolated. |
| Plasma helper failure | Disable the mapped fixture and keep the workspace running. | Observed: exact renderer child exited, its layer window disappeared, and the original workspace process offered the fallback. No active take was involved. |
| sway 1.11 renderer and fallback | With layer-shell v4 and missing helper, use Show HUD and continue in Home. With a trusted helper, repeat the native mapping and input journey. | First half verified in both themes using the `wlroots-hud` app build. Real renderer unrun: the locked/offline helper check could not resolve pinned `iced_exwlshell = "=0.21.4"`, and the standalone candidate has no `Cargo.lock`. |

## Confirmed defects and return conditions

- **GNOME keyboard glyph and pointer interaction (W6):** The Shell logged `TypeError: ctx.beginPath is not a function` in `paintKeyboard`; the collapsed hover/hold and the attempted grip move did not work in the direct witness. Capture the actor hit target and gesture transitions in a bounded native reproducer; investigate the glyph independently. Preserve the 115 ms hover and the popup/modal boundary. These are feature follow-ups; the accepted build result does not depend on them.
- **KDE package modes (W7):** A group-writable install can show `enabled` but be refused, as documented in [Common pitfalls](../../../COMMON_PITFALLS.md#kde-hud-can-be-enabled-in-the-installer-and-still-be-refused-by-desktop). The narrow workaround is a new private install. A separate installer fix should verify a fresh permissive-umask install/enable/reload on the production admission path.
- **KDE keyboard entry (W7):** Passive controls work in the observed setup; the voluntary keyboard journey failed. Next isolate the compositor's keyboard-enter response to LayerShellQt `OnDemand` using the pinned helper and one normal editor before expanding the matrix.

## Untested paths

- **Direct GNOME popup overlap, native reorder after explicit out-of-band loss, and complete idle gesture behavior:** return after a reproducible native placement and accepted pointer event witness.
- **Live waveform/captions, Start/Stop, drag/resize/scale, keyboard focus and accessibility, portal/tray shortcuts, fullscreen, lock/restart, and relocated package:** remain open where not explicitly observed above. A timed synthetic publisher and controllable test input are the smallest next prerequisites for active-capture claims; package wire and portable tests cover narrower contracts.
- **sway renderer:** prepare a reviewed helper lockfile and approved pinned cache offline, then build and stage the actual helper. Repeat Show, stacking, nonactivation and renderer loss on direct sway before attempting geometry, timing or shortcuts.
- **Other targets:** the exact older KDE/GNOME version pins, mixed-output setup, macOS and unrelated native rows were not exercised in this batch.

See the [target runbooks](../../qa/hud-parity/targets) for the full check inventory and the [milestone ledger](../../../TODO.md#cross-platform-hud-parity-program) for integration scope.
