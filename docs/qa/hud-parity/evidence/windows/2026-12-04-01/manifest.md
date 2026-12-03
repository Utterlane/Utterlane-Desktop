# Windows HUD QA run 03 · 2026-12-04

Independent QA evidence for the [W8 matrix](../../../matrix.md) against the published **0.29.1** candidate. This run supersedes run 02 for the canonical Windows evidence. It uses the exact release executable supplied by the lead, a private Win32 desktop, a synthetic presentation state and no microphone.

## Candidate

| Field | Value |
| --- | --- |
| release | Utterlane Desktop **0.29.1** |
| source main | `58e0c9bc28304e1a13b40d2b5378fe49edc14887` (`chore(release): bump Desktop to 0.29.1`) |
| QA merge | `ac41dc5c7d56afc21b308fdce6d6dfbdf332bf30` (`Merge main into the HUD parity QA branch`) |
| product-code delta from main | empty; the merge and QA commits change docs/tests only |
| executable | `<local-temp>/utterlane-0287-release-target/release/utterlane.exe` |
| executable SHA-256 | `589b635db5d4f2b0c358896a367702cb69e9f8f1123454a564f8c95603ddf622` |
| profile | release; supplied by the lead, not rebuilt by QA |
| source-test toolchain | cargo 1.100.1, rustc 1.100.1 |
| previous Windows evidence | [run 02](../2026-12-03-02/manifest.md) (0.28.11 debug); run 01 remains historical |

## Environment

| Field | Value |
| --- | --- |
| OS | Windows 11 Pro 10.0.22631, x86_64 |
| display server / compositor | Win32, DWM 10.0.22631 |
| session | private desktop, never switched to the input desktop |
| scale | 200% DPI; 44 logical units measured 88 physical px |
| OS animation policy | `SPI_GETCLIENTAREAANIMATION=0`; read, not changed |
| themes | light and dark |
| audio | no microphone; presentation seeded without capture |
| tray / shortcuts | `--no-tray`; `--no-shortcuts` in the motion journey |
| environment record | [environment.txt](environment.txt), SHA-256 `e40c397c0a739e9ccd1ff175c52a563a3507af81e6ff17fde691c96639934d5a` |

## Fixtures

| Fixture | SHA-256 |
| --- | --- |
| `synthetic-meter-v1.json` | `62328f40edf8f6354c40d2995c5246e52c0d3d766e725d40316692aa2cf7f41f` |
| `hud-motion-v1.json` | `e6c4bae590c77a61b9992d18e0571e0ec453a71b40b6fcc26f55d59912242fc1` |

The independent oracle reported `PASS` for both and for the eight checkpoint positions. Output: [fixture-check.txt](fixture-check.txt), SHA-256 `170c0c42e30b39c1eadbed1d0e16477131ea7cefed8578c10bdfe0f87f0dacb3`.

## Commands and results

```powershell
$RELEASE_EXE = "<local-temp>/utterlane-0287-release-target/release/utterlane.exe"

python -B tests/hud_parity_fixture.py
# PASS meter ...; PASS scenario ...

python -B crates/iced-app/tests/windows_iced_smoke.py --self-test
# PASS probe

python -B crates/iced-app/tests/windows_iced_smoke.py $RELEASE_EXE --hud-motion
# PASS light-hud-motion
# PASS dark-hud-motion

python -B crates/iced-app/tests/windows_iced_smoke.py $RELEASE_EXE --launch
# PASS launch-normal-on
# PASS launch-normal-off
# PASS launch-login-on
# PASS launch-login-off

python -B crates/iced-app/tests/windows_hud_keyboard_focus.py --preflight
# UNVERIFIED: Windows did not give the external editor foreground focus on this never-selected desktop.
# exit 77

python -B crates/iced-app/tests/windows_hud_keyboard_focus.py $RELEASE_EXE
# Visible Keyboard control button present in the capture; Tesseract OCR returned only "Bs".
# No unique label hit; the witness stopped before entry, Escape or caret checks.
# exit 1

cargo test --locked --offline --manifest-path crates/hud-core/Cargo.toml
# 6 passed + 4 passed (10 total), 0 failed

cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml
# 146 passed, 0 failed, 0 ignored

cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib
# 36 passed, 0 failed, 1 ignored

cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib win::hud::tests::nonactivating_hud_lifecycle_on_private_desktop -- --exact --ignored
# 1 passed, 0 failed
```

The console summary is in [harness-results.txt](harness-results.txt), SHA-256 `3162a2639eab6a0e18682912fe8870518e9d41d13215ad9fe3b8734cc900717f`. The source tests ran on the merged tree `ac41dc5`, whose product-code delta from `58e0c9b` is empty.

## Timed morph witnesses

The harness samples the client width every 4 ms, records `(ms, width)`, requires at least three intermediate widths, requires the sequence to move toward its target, and requires the first movement to the final width to be at most 250 ms. A full skip is rejected by the intermediate-width requirement.

| Theme | OS animations | Direction | Intermediate samples | Settle (ms) | Result |
| --- | --- | --- | --- | --- | --- |
| light | off | collapse | 21 | 160.7 | PASS |
| light | off | reveal | 21 | 159.5 | PASS |
| dark | off | collapse | 20 | 160.8 | PASS |
| dark | off | reveal | 22 | 163.6 | PASS |

The dot is 88 physical px (44 logical) and the expanded bar 800 physical px (400 logical). The retired `animate_hud` preference was `true` in the light workspace and `false` in the dark workspace; both animated. The idle dot centre measured `(36, 135, 99)` in light and `(35, 135, 99)` in dark, within ±3 per channel of the approved `#238763`.

## C9 Keyboard control · UNVERIFIED

The 0.29.1 HUD visibly contains the **Keyboard control** button in [keyboard-control.png](keyboard-control.png), but C9 is **neither a pass nor a product failure**:

- The standalone editor preflight returned **exit 77** because Windows did not give the separate editor foreground focus on a never-selected private desktop.
- The full witness returned **exit 1** before clicking the button: Tesseract OCR did not uniquely locate the visible label (the TSV contains only `Bs`). It therefore did not test entry, Tab traversal, Escape, focus restoration or the caret.
- The failure path also produced a `CloseDesktop` invalid-handle traceback after the driver error; the app and editor child processes closed. This is a harness cleanup issue on the failure path.

See [keyboard-witness.md](keyboard-witness.md), SHA-256 `77aa9a49b9852066ebe39659f324ff4e7d2467d786dec7db92ef6d0590792d9c`, for the exact limits and return gate. Do not promote C9 from this run.

## Cell verdicts

| Cell | Status | Evidence | SHA-256 | Gate |
| --- | --- | --- | --- | --- |
| C1 capture state | PART | [hud-motion-light-timing.json](hud-motion-light-timing.json), [hud-motion-dark-timing.json](hud-motion-dark-timing.json), [iced-tests.txt](iced-tests.txt) | `41bc9b7099cfb9392d997e70d57c1095ccac4ccf1b19a25382e3176b43f4cfb5`, `07737e936772166e4de684de9a6a4bc48587dd71291ea02b1c9d025b0d2ae816`, `23769f7d3e72055b88f27bee1e96a71eea01c13e5d5e96fcc7f9685d9e99bc95` | G-QA-TRANSPORT; no native state sequence. |
| C2 waveform | PART | [hud-core-tests.txt](hud-core-tests.txt), [iced-tests.txt](iced-tests.txt) | `c1a9e931bf70542982a4d593fd7b8153df5b1640b0622ffe46057a128f90a714`, `23769f7d3e72055b88f27bee1e96a71eea01c13e5d5e96fcc7f9685d9e99bc95` | G-QA-TRANSPORT; no native meter trace. |
| C3 dot | PART | [hud-motion-light-dot.png](hud-motion-light-dot.png), [hud-motion-dark-dot.png](hud-motion-dark-dot.png), [hud-motion-light-timing.json](hud-motion-light-timing.json) | `94e4999d10c76a3563bda598136757931df8bc958015305d174bd55d9be0a728`, `949638da8e18173b335e8c79583c1553988a49e4745725e87698052ca2741915`, `41bc9b7099cfb9392d997e70d57c1095ccac4ccf1b19a25382e3176b43f4cfb5` | G-INPUT-DESKTOP for tap/hold/hover/red recording. |
| C4 collapse | **PASS** | [hud-motion-light-timing.json](hud-motion-light-timing.json), [hud-motion-dark-timing.json](hud-motion-dark-timing.json), [hud-motion-light-expanded.png](hud-motion-light-expanded.png), [hud-motion-dark-expanded.png](hud-motion-dark-expanded.png) | `41bc9b7099cfb9392d997e70d57c1095ccac4ccf1b19a25382e3176b43f4cfb5`, `07737e936772166e4de684de9a6a4bc48587dd71291ea02b1c9d025b0d2ae816`, `0bdc0ed7792eb6c2106f5b65ff7492012070dec83a110da8f23379816d99ba42`, `8d506ddc74f01fef5c105ceb77e0a776dba0df1131a083e401b8cf363fcbe898` | None for the keyboard-triggered morph on the exact release executable. |
| C5 progress | PART | [iced-tests.txt](iced-tests.txt) | `23769f7d3e72055b88f27bee1e96a71eea01c13e5d5e96fcc7f9685d9e99bc95` | G-QA-TRANSPORT; no native finishing state. |
| C6 scale | PART | [iced-tests.txt](iced-tests.txt), [launch-normal-on-hud.png](launch-normal-on-hud.png) | `23769f7d3e72055b88f27bee1e96a71eea01c13e5d5e96fcc7f9685d9e99bc95`, `7856ec261a53d6bac0cb44adb6e517350cad4451605856e4b4073015b14be0ef` | G-INPUT-DESKTOP for the grip menu; no native menu operation. |
| C7 drag | PART | [iced-tests.txt](iced-tests.txt) | `23769f7d3e72055b88f27bee1e96a71eea01c13e5d5e96fcc7f9685d9e99bc95` | G-INPUT-DESKTOP; no real pointer. |
| C8 edge resize | PART | [iced-tests.txt](iced-tests.txt) | `23769f7d3e72055b88f27bee1e96a71eea01c13e5d5e96fcc7f9685d9e99bc95` | G-INPUT-DESKTOP; no native handle drag. |
| C9 keyboard | **UNVERIFIED** | [keyboard-control.png](keyboard-control.png), [keyboard-witness.md](keyboard-witness.md), [keyboard-preflight-driver.log](keyboard-preflight-driver.log), [keyboard-witness-driver.log](keyboard-witness-driver.log) | `7856ec261a53d6bac0cb44adb6e517350cad4451605856e4b4073015b14be0ef`, `77aa9a49b9852066ebe39659f324ff4e7d2467d786dec7db92ef6d0590792d9c`, `3409ed28c0d6696ac5fecb00a5ee47b202b84dc40ac1e434527997188790b675`, `ae974376dd72b29f598337caf1f6654636f9eb8f34a96530f9924c8b60be53ce` | **G-INPUT-DESKTOP**: editor preflight exit 77; full witness stopped at the OCR label locator. No cross-process entry/Escape/caret witness. |
| C10 global shortcut | PART | [platform-actions-tests.txt](platform-actions-tests.txt) | `500fe2d09be1f45b4265933f8b8fda1f82a9a65a571ef7f1a5c4029ea62d6d00` | G-INPUT-DESKTOP; no physical chord. |
| C11 tray | PART | [launch-normal-on-hud.png](launch-normal-on-hud.png), [launch-login-on-hud.png](launch-login-on-hud.png), [launch-normal-on-driver.log](launch-normal-on-driver.log), [launch-normal-off-driver.log](launch-normal-off-driver.log), [launch-login-on-driver.log](launch-login-on-driver.log), [launch-login-off-driver.log](launch-login-off-driver.log) | `7856ec261a53d6bac0cb44adb6e517350cad4451605856e4b4073015b14be0ef`, `84ee3b854f4d0783831b7811c9d6ce782f23029b5ec30931e63044564ba7449a`, `8287ef3206b88d9b1a15c7784133f2b864ad4c9c038dfb94c8ba9accfa214274`, `6879e974b910748ff9a49a203381ff40d15e80b01dd862daf76360571ed6f872`, `2900c0be3c6b971834ed0408db3ef766525c510aa33646b1679222788480b911`, `86df8d5c9b8a033ea7d10283c915bcf234b870c608dc9877c9d080d0ec5faa0b` | G-INPUT-DESKTOP; no Explorer tray. |
| C12 focus theft | PART | [platform-hud-lifecycle.txt](platform-hud-lifecycle.txt), [hud-motion-light-driver.log](hud-motion-light-driver.log), [hud-motion-dark-driver.log](hud-motion-dark-driver.log) | `8b15ff31399eeb3c582213e8a06208aefcf6a1f3c8abe81ff683d22ebb4305a9`, `be7ca8e57c9e39ef11eb8cf474f4a98cb93b30bc2b8cf8603578128d6bf88c75`, `6c7a8dc219171708f876b1caf42f680537a0b0adccc933d7283041e52454b2dc` | Source lifecycle test on the merged tree; no ordinary pointer actions on the release executable. G-INPUT-DESKTOP. |
| C13 fallback | PART | [launch-normal-off-driver.log](launch-normal-off-driver.log), [launch-login-off-driver.log](launch-login-off-driver.log) | `6879e974b910748ff9a49a203381ff40d15e80b01dd862daf76360571ed6f872`, `86df8d5c9b8a033ea7d10283c915bcf234b870c608dc9877c9d080d0ec5faa0b` | No forced HUD/shortcut failure. |

## Artifact hashes

| File | SHA-256 |
| --- | --- |
| candidate-release.json | `2727f6b8694b11df534d0dfaca3f6699df0f1486fc25c64c7d96558bddd2478e` |
| environment.txt | `e40c397c0a739e9ccd1ff175c52a563a3507af81e6ff17fde691c96639934d5a` |
| fixture-check.txt | `170c0c42e30b39c1eadbed1d0e16477131ea7cefed8578c10bdfe0f87f0dacb3` |
| harness-results.txt | `3162a2639eab6a0e18682912fe8870518e9d41d13215ad9fe3b8734cc900717f` |
| hud-core-tests.txt | `c1a9e931bf70542982a4d593fd7b8153df5b1640b0622ffe46057a128f90a714` |
| iced-tests.txt | `23769f7d3e72055b88f27bee1e96a71eea01c13e5d5e96fcc7f9685d9e99bc95` |
| platform-actions-tests.txt | `500fe2d09be1f45b4265933f8b8fda1f82a9a65a571ef7f1a5c4029ea62d6d00` |
| platform-hud-lifecycle.txt | `8b15ff31399eeb3c582213e8a06208aefcf6a1f3c8abe81ff683d22ebb4305a9` |
| hud-motion-light-dot.png | `94e4999d10c76a3563bda598136757931df8bc958015305d174bd55d9be0a728` |
| hud-motion-light-expanded.png | `0bdc0ed7792eb6c2106f5b65ff7492012070dec83a110da8f23379816d99ba42` |
| hud-motion-light-timing.json | `41bc9b7099cfb9392d997e70d57c1095ccac4ccf1b19a25382e3176b43f4cfb5` |
| hud-motion-light-driver.log | `be7ca8e57c9e39ef11eb8cf474f4a98cb93b30bc2b8cf8603578128d6bf88c75` |
| hud-motion-dark-dot.png | `949638da8e18173b335e8c79583c1553988a49e4745725e87698052ca2741915` |
| hud-motion-dark-expanded.png | `8d506ddc74f01fef5c105ceb77e0a776dba0df1131a083e401b8cf363fcbe898` |
| hud-motion-dark-timing.json | `07737e936772166e4de684de9a6a4bc48587dd71291ea02b1c9d025b0d2ae816` |
| hud-motion-dark-driver.log | `6c7a8dc219171708f876b1caf42f680537a0b0adccc933d7283041e52454b2dc` |
| launch-normal-on-hud.png | `7856ec261a53d6bac0cb44adb6e517350cad4451605856e4b4073015b14be0ef` |
| launch-login-on-hud.png | `84ee3b854f4d0783831b7811c9d6ce782f23029b5ec30931e63044564ba7449a` |
| launch-normal-on-driver.log | `8287ef3206b88d9b1a15c7784133f2b864ad4c9c038dfb94c8ba9accfa214274` |
| launch-normal-off-driver.log | `6879e974b910748ff9a49a203381ff40d15e80b01dd862daf76360571ed6f872` |
| launch-login-on-driver.log | `2900c0be3c6b971834ed0408db3ef766525c510aa33646b1679222788480b911` |
| launch-login-off-driver.log | `86df8d5c9b8a033ea7d10283c915bcf234b870c608dc9877c9d080d0ec5faa0b` |
| keyboard-control.png | `7856ec261a53d6bac0cb44adb6e517350cad4451605856e4b4073015b14be0ef` |
| keyboard-control.tsv | `c607bded97ed0a8777369bdf2c6d16719b9dbf0fe9ba044225f911feef84b048` |
| keyboard-preflight-driver.log | `3409ed28c0d6696ac5fecb00a5ee47b202b84dc40ac1e434527997188790b675` |
| keyboard-witness-driver.log | `ae974376dd72b29f598337caf1f6654636f9eb8f34a96530f9924c8b60be53ce` |
| keyboard-witness.md | `77aa9a49b9852066ebe39659f324ff4e7d2467d786dec7db92ef6d0590792d9c` |

The candidate path is sanitized to `<local-temp>`. The witness traceback is redacted to `<qa-worktree>` and `<qa-scratch>`. No transcript, audio, user path or window title is stored in the evidence. The screenshots contain the synthetic UI only.

## Not exercised

- Physical microphone, real model, capture journal, recovery or delivery.
- Real pointer tap/hold/hover/drag/edge resize and the red recording dot.
- Explorer tray, close-to-tray, Restore, Quit confirmation or an installed package.
- Global shortcut registration or delivery with another application focused.
- Cross-process Keyboard control entry, Escape return and caret restoration; the preflight could not obtain foreground focus and the label OCR failed.
- Native X11, macOS, Wayland, GNOME or KDE. No target is claimed as natively qualified.
- Release packaging, signing, notarization, upgrade or removal.

These are the named gates in [the matrix](../../../matrix.md#return-gates). This run promotes only Windows C4 on the exact 0.29.1 release executable. It does not establish parity.
