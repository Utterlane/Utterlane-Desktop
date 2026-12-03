# Windows target runbook

Row owner: independent QA. Current candidate: Utterlane Desktop **0.29.1**, source main `58e0c9bc28304e1a13b40d2b5378fe49edc14887`, QA merge `ac41dc5c7d56afc21b308fdce6d6dfbdf332bf30`, supplied release executable SHA-256 `589b635db5d4f2b0c358896a367702cb69e9f8f1123454a564f8c95603ddf622`. This run used a private Windows desktop and no microphone. It is not installed-package acceptance.

## Environment

| Field | Value |
| --- | --- |
| release | 0.29.1 |
| source main | `58e0c9bc28304e1a13b40d2b5378fe49edc14887` |
| QA merge | `ac41dc5c7d56afc21b308fdce6d6dfbdf332bf30` |
| OS | Windows 11 Pro 10.0.22631, x86_64 |
| display server / compositor | Win32, DWM 10.0.22631 |
| HUD renderer | Iced 0.14.0 with the vendored Tiny-Skia patch |
| scale | 200% DPI; the 44-unit dot measured 88 physical px |
| OS animation policy | `SPI_GETCLIENTAREAANIMATION=0`; recorded, never changed |
| themes | light and dark |
| input | private desktop; no physical pointer, no Explorer tray, no registered host shortcut |
| profile | release executable supplied by the lead, not rebuilt by QA |
| source-test toolchain | cargo 1.100.1, rustc 1.100.1 |
| evidence | [run 03](../evidence/windows/2026-12-04-01/manifest.md) |

## Run

```powershell
$RELEASE_EXE = "<local-temp>/utterlane-0287-release-target/release/utterlane.exe"

python -B tests/hud_parity_fixture.py
python -B crates/iced-app/tests/windows_iced_smoke.py --self-test
python -B crates/iced-app/tests/windows_iced_smoke.py $RELEASE_EXE --hud-motion
python -B crates/iced-app/tests/windows_iced_smoke.py $RELEASE_EXE --launch

python -B crates/iced-app/tests/windows_hud_keyboard_focus.py --preflight
python -B crates/iced-app/tests/windows_hud_keyboard_focus.py $RELEASE_EXE

cargo test --locked --offline --manifest-path crates/hud-core/Cargo.toml
cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml
cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib
cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib win::hud::tests::nonactivating_hud_lifecycle_on_private_desktop -- --exact --ignored
```

`--hud-motion` reads the host animation policy and does not change it. It writes the retired `animate_hud` preference at `true` for light and `false` for dark, which is deliberate: both values must animate. The harness prints the candidate hash and the scratch directory; copy the small evidence into a run directory and hash it before the scratch directory is cleaned.

The ordinary smoke harness needs Python 3.11+, `pywin32`, `Pillow` and Tesseract with English data. It never switches the input desktop. Its private desktop cannot sustain a real pointer, foreground editor, Explorer tray or a physical global chord; those checks require `G-INPUT-DESKTOP`.

The source tests ran on the merged tree `ac41dc5`, whose product-code delta from `58e0c9b` is empty: hud-core 10 passed, iced-app 146 passed, platform-actions 36 passed with one ignored, and the ignored private-desktop lifecycle test 1 passed.

## Cell ledger

| Cell | Status | Native check and command | Evidence | Gate or missing part |
| --- | --- | --- | --- | --- |
| C1 capture state | PART | `--hud-motion` on the release executable proves idle dot, reveal and no capture journal; the 146-test Iced suite covers state mapping, finishing and superseded takes. | `hud-motion-*-dot.png`, `hud-motion-*-expanded.png`, `iced-tests.txt` | `G-QA-TRANSPORT`: no native idle→recording→finishing→result sequence yet. |
| C2 waveform | PART | The shared `hud-core` motion contract (10 tests) and the Iced HUD tests (146) cover the 60 Hz grid, reserve, interpolation and stale-gap reset; both-theme pixel tests cover the envelope. | `hud-core-tests.txt`, `iced-tests.txt` | No native meter trace. `G-QA-TRANSPORT` plus a renderer trace is required; a headless model test cannot pass C2. |
| C3 dot | PART | `--hud-motion` measured the 44-unit dot (88 px at 200%), sampled the centre against `#238763` in both themes (light `(36,135,99)`, dark `(35,135,99)`), and captured it. The 146-test Iced suite covers tap, hold, drag, loss and green/red states. | `hud-motion-light-dot.png`, `hud-motion-dark-dot.png`, `iced-tests.txt` | Native tap/hold/hover/release-outside and red recording dot need `G-INPUT-DESKTOP`; the private desktop cannot hold a real pointer. |
| C4 collapse | **PASS** | `--hud-motion` on the release executable with `SPI_GETCLIENTAREAANIMATION=0` recorded chronological widths from 88 to 800 px. Light collapse settled in 160.7 ms with 21 intermediate samples; reveal in 159.5 ms with 21. Dark collapse settled in 160.8 ms with 20; reveal in 163.6 ms with 22. The sequence moved toward its target and the retired preference was `true` in light and `false` in dark. | `hud-motion-*-timing.json`, `hud-motion-*-expanded.png`, `hud-motion-*-driver.log` | None for the keyboard-triggered morph. Pointer-triggered collapse remains covered by C3/C12. |
| C5 progress | PART | The 146-test Iced suite covers measured fill, labels, stripe redraws, take scoping and full-pass reset. | `iced-tests.txt` | No native finishing state. `G-QA-TRANSPORT` is required to inject 0/37/100% and a newer take. |
| C6 scale | PART | The 146-test Iced suite covers adjacent presets, persistence, clamping and the grip menu geometry; `--launch` proves the saved HUD preference. | `iced-tests.txt`, `launch-normal-on-hud.png` | The grip menu needs a real pointer; menu-key opening needs a native HUD focus run. Both are part of `G-INPUT-DESKTOP` or a future keyboard-driven harness. |
| C7 drag | PART | The 146-test Iced suite covers same-pointer drag, ownership and loss. `--hud-motion` proves the window can move through Iced geometry, not that a native drag works. | `iced-tests.txt` | `G-INPUT-DESKTOP`: press, move and release the real pointer, then check the foreground window. |
| C8 edge resize | PART | The 146-test Iced suite covers all eight hit regions, minimum width and geometry. | `iced-tests.txt` | `G-INPUT-DESKTOP`: drag each of the eight handles and record the resulting rect. |
| C9 keyboard | **UNVERIFIED** | 0.29.1 shows the visible **Keyboard control** button in `keyboard-control.png`. The standalone editor preflight returned exit 77 because Windows did not give the separate editor foreground focus; the full witness stopped at the OCR label locator and never clicked the button, entered keyboard control, pressed Escape or checked the caret. | `keyboard-control.png`, `keyboard-witness.md`, `keyboard-preflight-driver.log`, `keyboard-witness-driver.log` | `G-INPUT-DESKTOP` plus a native accessibility locator. Do not promote from the visible button alone; see [keyboard-witness.md](../evidence/windows/2026-12-04-01/keyboard-witness.md). |
| C10 global shortcut | PART | The 36 platform-action tests cover binding conflicts, defaults, refusal, rebinding and the fourth command; 0.29.1 registers `Alt+Shift+K` in the private test. | `platform-actions-tests.txt` | No native chord on the input desktop. Run in `G-INPUT-DESKTOP` with an editor focused and test Record/Stop, Notes, Recents and Keyboard control. |
| C11 tray | PART | `--launch` runs four cases with `--no-tray`; the workspace opens and the HUD is created only when its preference is on. Close/quit code has unit coverage. | `launch-normal-on-hud.png`, `launch-login-on-hud.png`, `launch-*.log` | Explorer tray is absent on a private desktop. `G-INPUT-DESKTOP` must exercise the real tray menu, close-to-tray, Restore and Quit. |
| C12 focus theft | PART | `nonactivating_hud_lifecycle_on_private_desktop` (source test) proves the HUD is shown with `WS_EX_NOACTIVATE`, returns `MA_NOACTIVATE`/`PA_NOACTIVATE`, and leaves the reference editor active. `--hud-motion` never activates the HUD. | `platform-hud-lifecycle.txt`, `hud-motion-*-driver.log` | Show-only witness; the lifecycle test ran on the merged source, not the release executable. Hover, click, drag, resize and shortcut focus behavior require `G-INPUT-DESKTOP`; Keyboard control entry/exit requires C9. |
| C13 fallback | PART | `--launch` proves the no-tray workspace route and the saved HUD on/off behavior. | `launch-*.log`, `launch-*-hud.png` | No forced configure/show failure or refused shortcut. Add `G-QA-TRANSPORT` failure injection and a refused-registration run. |

## What this run does not prove

- A real microphone, model, capture journal or result delivery. The run used no input device and created no capture journal.
- A physical pointer on the input desktop. The dot colour and width are native, but tap, hold, hover, drag and edge resize are not.
- The Explorer tray, close-to-tray, Restore, Quit confirmation or tray absence in an installed app.
- Global shortcut registration or delivery with another application focused.
- Cross-process Keyboard control entry, Escape return or caret restoration; the preflight could not obtain foreground focus and the label OCR failed.
- An installed package. The 0.29.1 release executable is a candidate, not an accepted package; signing, installer, upgrade and removal are separate gates.
- Any macOS, X11, Wayland, GNOME or KDE behavior. No target is claimed as natively qualified.

## Cleanup

The harness creates one private desktop per run and closes it. The scratch directories under `%LOCALAPPDATA%\Temp\opencode\utterlane-iced-*` and `utterlane-hud-keyboard-*` are intentionally retained for evidence; delete only after the run directory is copied and hashed. No host animation, tray, login or shortcut setting is changed by `--hud-motion` or `--launch`.
