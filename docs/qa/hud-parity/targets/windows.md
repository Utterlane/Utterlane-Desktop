# Windows target runbook

Row owner: independent QA. Current candidate: product source `3711880f08ae104fd89a4e8f987acd2f8e73df81`, executable SHA-256 `ef7631d1ae0b8c54a5a4f4334bc4e6493a7567ef785018883c367d18f0a283ba`. This run used a private Windows desktop and no microphone. It is not installed-package acceptance.

## Environment

| Field | Value |
| --- | --- |
| OS | Windows 11 Pro 10.0.22631, x86_64 |
| display server / compositor | Win32, DWM 10.0.22631 |
| HUD renderer | Iced 0.14.0 with the vendored Tiny-Skia patch |
| scale | 200% DPI; the 44-unit dot measured 88 physical px |
| OS animation policy | `SPI_GETCLIENTAREAANIMATION=0`; recorded, never changed |
| themes | light and dark |
| input | private desktop; no physical pointer, no Explorer tray, no registered host shortcut |
| toolchain | cargo 1.100.1, rustc 1.100.1 |
| evidence | [run 02](../evidence/windows/2026-12-03-02/manifest.md) |

## Build and run

```powershell
cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml
cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml
cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib
cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib win::hud::tests::nonactivating_hud_lifecycle_on_private_desktop -- --exact --ignored
python -B tests/hud_parity_fixture.py
python -B crates/iced-app/tests/windows_iced_smoke.py --self-test
python -B crates/iced-app/tests/windows_iced_smoke.py crates/iced-app/target/debug/utterlane.exe --hud-motion
python -B crates/iced-app/tests/windows_iced_smoke.py crates/iced-app/target/debug/utterlane.exe --launch
```

`--hud-motion` now reads the host animation policy and does not change it. It writes the retired `animate_hud` preference at `true` for light and `false` for dark, which is deliberate: both values must animate. The harness prints the candidate hash and the scratch directory; copy the small evidence into a run directory and hash it before the scratch directory is cleaned.

The ordinary smoke harness needs Python 3.11+, `pywin32`, `Pillow` and Tesseract with English data. It never switches the input desktop. Its private desktop cannot sustain a real pointer, Explorer tray or a physical global chord; those checks require `G-INPUT-DESKTOP`.

## Cell ledger

| Cell | Status | Native check and command | Evidence | Gate or missing part |
| --- | --- | --- | --- | --- |
| C1 capture state | PART | `--hud-motion` proves idle dot, reveal and no capture journal; `cargo test --manifest-path crates/iced-app/Cargo.toml` covers state mapping, finishing and superseded takes. | `hud-motion-*-dot.png`, `hud-motion-*-expanded.png`, `iced-tests.txt` | `G-QA-TRANSPORT`: no native idle→recording→finishing→result sequence yet. |
| C2 waveform | PART | `app::hud::waveform` and `app::hud::view` tests cover the 60 Hz grid, reserve, interpolation and stale-gap reset; both-theme pixel tests cover the envelope. | `iced-tests.txt` | No native meter trace. `G-QA-TRANSPORT` plus a renderer trace is required; a headless model test cannot pass C2. |
| C3 dot | PART | `--hud-motion` measured the 44-unit dot (88 px at 200%), sampled the centre against `#238763`, and captured it in both themes. `dot_routes_one_touch_to_record_and_a_hold_to_reposition`, `dot_starts_green_and_the_first_recording_frame_is_red_in_both_themes` and the lost-capture test cover the gestures. | `hud-motion-light-dot.png`, `hud-motion-dark-dot.png`, `iced-tests.txt` | Native tap/hold/hover/release-outside and red recording dot need `G-INPUT-DESKTOP`; the private desktop cannot hold a real pointer. |
| C4 collapse | **PASS** | `--hud-motion` on both themes with `SPI_GETCLIENTAREAANIMATION=0` recorded chronological widths from 88 to 800 px. Light collapse settled in 159.8 ms with 22 intermediate samples; reveal in 161.9 ms with 21. Dark collapse settled in 157.5 ms with 21; reveal in 160.6 ms with 22. The sequence moved toward its target and the retired preference was `true` in light and `false` in dark. | `hud-motion-*-timing.json`, `hud-motion-*-expanded.png`, `hud-motion-*-driver.log` | None for the keyboard-triggered morph. Pointer-triggered collapse remains covered by C3/C12. |
| C5 progress | PART | `progress_bar` tests cover measured fill, labels, stripe redraws and minimum width; HUD tests cover take scoping and full-pass reset. | `iced-tests.txt` | No native finishing state. `G-QA-TRANSPORT` is required to inject 0/37/100% and a newer take. |
| C6 scale | PART | `selecting_a_hud_step_resizes_the_active_hud_and_saves_only_ui_preferences` and `tiny_work_area_clamps_the_zoom_and_preserves_independent_lecture_size` cover adjacent presets, persistence and clamping. `--launch` proves the saved HUD preference. | `iced-tests.txt` | The grip menu needs a real pointer; menu-key opening needs a native HUD focus run. Both are part of `G-INPUT-DESKTOP` or a future keyboard-driven harness. |
| C7 drag | PART | `dot_routes_one_touch_to_record_and_a_hold_to_reposition` and the lost-capture test cover same-pointer drag, ownership and loss. `--hud-motion` proves the window can move through Iced geometry, not that a native drag works. | `iced-tests.txt` | `G-INPUT-DESKTOP`: press, move and release the real pointer, then check the foreground window. |
| C8 edge resize | PART | `resize_hit_regions_cover_all_eight_directions_without_covering_record` covers the eight hit regions; the Iced suite covers minimum width and geometry. | `iced-tests.txt` | `G-INPUT-DESKTOP`: drag each of the eight handles and record the resulting rect. |
| C9 keyboard | BLOCK | The existing keyboard reveal (Tab) and focusable controls are covered by `--hud-motion` and `real_hud_grip_and_stop_are_separate_tab_stops…`. | `hud-motion-*-driver.log`, `iced-tests.txt` | W2 has not produced the visible **Keyboard control** button, the editable shortcut, or Escape focus/caret restoration. Tab reveal is not a substitute. |
| C10 global shortcut | PART | `editable_bindings_detect_conflicts_by_command_without_overwriting_the_previous_chord`, `record_default_is_control_space_not_a_layout_specific_character`, conflict/refusal tests and the X11 grab tests cover the binding model. | `platform-actions-tests.txt` | No native chord on the input desktop. W2 adds the fourth command. Run in `G-INPUT-DESKTOP` with an editor focused. |
| C11 tray | PART | `--launch` runs four cases with `--no-tray`; the workspace opens and the HUD is created only when its preference is on. Close/quit code has unit coverage. | `launch-normal-on-hud.png`, `launch-login-on-hud.png`, `launch-*.log` | Explorer tray is absent on a private desktop. `G-INPUT-DESKTOP` must exercise the real tray menu, close-to-tray, Restore and Quit. |
| C12 focus theft | PART | `nonactivating_hud_lifecycle_on_private_desktop` proves the HUD is shown with `WS_EX_NOACTIVATE`, returns `MA_NOACTIVATE`/`PA_NOACTIVATE`, and leaves the reference editor active. `--hud-motion` never activates the HUD. | `platform-hud-lifecycle.txt`, `hud-motion-*-driver.log` | Show-only witness. Hover, click, drag, resize and shortcut focus behavior require `G-INPUT-DESKTOP`; Keyboard control entry/exit requires W2. |
| C13 fallback | PART | `--launch` proves the no-tray workspace route and the saved HUD on/off behavior. | `launch-*.log`, `launch-*-hud.png` | No forced configure/show failure or refused shortcut. Add `G-QA-TRANSPORT` failure injection and a refused-registration run. |

## What this run does not prove

- A real microphone, model, capture journal or result delivery. The run used no input device and created no capture journal.
- A physical pointer on the input desktop. The dot colour and width are native, but tap, hold, hover, drag and edge resize are not.
- The Explorer tray, close-to-tray, Restore, Quit confirmation or tray absence in an installed app.
- Global shortcut registration or delivery with another application focused.
- A packaged or release build. The executable is a debug build; package signing, installer, upgrade and removal are separate gates.
- Any macOS, X11, Wayland, GNOME or KDE behavior.

## Cleanup

The harness creates one private desktop per run and closes it. The scratch directory under `%LOCALAPPDATA%\Temp\opencode\utterlane-iced-*` is intentionally retained for evidence; delete only after the run directory is copied and hashed. No host animation, tray, login or shortcut setting is changed by `--hud-motion` or `--launch`.
