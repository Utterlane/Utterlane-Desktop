# C9 Keyboard control witness · 0.29.1 · UNVERIFIED

Status: **UNVERIFIED**. This is neither a pass nor a product failure. The release HUD visibly contains the **Keyboard control** button, but the cross-process entry, Escape return and caret restoration were not witnessed.

## What ran

1. `python -B crates/iced-app/tests/windows_hud_keyboard_focus.py --preflight` started the owned WinForms editor on a never-selected private desktop. Windows did not give it foreground focus; the preflight printed the exact reason and returned **exit 77**. This is the primary blocker recorded by W2 for 0.29.1.
2. `python -B crates/iced-app/tests/windows_hud_keyboard_focus.py <release-exe>` started the ordinary release app, the owned editor and the HUD. The run captured [keyboard-control.png](keyboard-control.png), which visibly shows the **Keyboard control** button. The harness then asked Tesseract to locate the label; the OCR TSV contained only `Bs` and no unique label hit, so the harness stopped at the label locator with **exit 1** before clicking the button, entering keyboard control, pressing Escape or checking the caret.
3. The failure path also produced a `CloseDesktop` invalid-handle traceback after the driver error. The app and editor child processes closed; no Utterlane process remained. This is a harness cleanup issue on the failure path, not evidence about the product.

## What is established

- The 0.29.1 HUD shows a visible control labelled **Keyboard control** in the light-theme native capture.
- The standalone preflight cannot obtain foreground focus for a separate editor on a never-selected private desktop, so the cross-process ownership and caret path cannot be exercised there.
- The current OCR locator is not reliable enough to find the label in the release capture.

## What is not established

- That the visible button enters keyboard control in the release binary.
- That Escape returns focus to a separate foreground process and restores its caret.
- That ordinary pointer use leaves the external editor's focus and caret unchanged.
- That the native accessibility name, role or state is exposed.
- Any macOS, X11, Wayland, GNOME or KDE keyboard-control behavior.

## Return gate

Use an authorized isolated Windows input desktop or VM where the external editor can hold foreground focus, and locate the button through a native accessibility path rather than OCR. Then run the full W2 witness: button entry, Tab traversal, Stop by keyboard, Escape, exact caret/selection restoration, ordinary click/hover non-transfer, global shortcut, rebind and hidden-HUD no-op. Until then C9 remains **UNVERIFIED**; do not promote it to PART or PASS.
