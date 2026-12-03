# Windows HUD QA run 01 · 2026-12-03

> **Superseded for C4.** [Run 02](../2026-12-03-02/manifest.md) replaces the width-set-only collapse witness with chronological samples, monotonicity and a measured settle time. Run 01 remains the first native width-set witness and the original launch/test bundle.

Independent QA evidence for the [W8 matrix](../../../matrix.md). This run used a private Win32 desktop and a synthetic meter/state seed only. It did not open a microphone, start a real take, register a host shortcut or open the Explorer tray.

## Candidate

| Field | Value |
| --- | --- |
| product source | `3711880f08ae104fd89a4e8f987acd2f8e73df81` |
| product delta from `e72e253` | empty; the plan commit changed only `PRD.md` and `TODO.md` |
| QA harness commit | `45673bb956c64722ef1caaa50603c5ec97399b19` (`test(hud): witness HUD motion with the host animation policy`) |
| QA scaffold | the branch tip that contains this manifest; docs and evidence do not change the product binary |
| executable | `crates/iced-app/target/debug/utterlane.exe` |
| executable SHA-256 | `ef7631d1ae0b8c54a5a4f4334bc4e6493a7567ef785018883c367d18f0a283ba` |
| build | `cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml` |
| build result | exit 0, `Finished dev profile ... in 50.03s`; three dead-code warnings, no errors |
| toolchain | cargo 1.100.1, rustc 1.100.1 |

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
| full environment record | [environment.txt](environment.txt), SHA-256 `0fa97e9ca7d5ead4932ba99581f36583af6b7928783b23dc7ff5dea676a7b780` |

## Fixtures

| Fixture | SHA-256 |
| --- | --- |
| `synthetic-meter-v1.json` | `62328f40edf8f6354c40d2995c5246e52c0d3d766e725d40316692aa2cf7f41f` |
| `hud-motion-v1.json` | `e6c4bae590c77a61b9992d18e0571e0ec453a71b40b6fcc26f55d59912242fc1` |

The independent oracle reported `PASS` for both and for the eight checkpoint positions. Output: [fixture-check.txt](fixture-check.txt), SHA-256 `170c0c42e30b39c1eadbed1d0e16477131ea7cefed8578c10bdfe0f87f0dacb3`.

## Commands and results

```powershell
cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml
# exit 0; Finished dev profile in 50.03s

cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml
# 149 passed; 0 failed; 0 ignored; finished in 0.89s

cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib
# 32 passed; 0 failed; 1 ignored; finished in 0.04s

cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib win::hud::tests::nonactivating_hud_lifecycle_on_private_desktop -- --exact --ignored
# 1 passed; 0 failed; finished in 0.18s

python -B tests/hud_parity_fixture.py
# PASS meter ...; PASS scenario ...

python -B crates/iced-app/tests/windows_iced_smoke.py --self-test
# PASS probe

python -B crates/iced-app/tests/windows_iced_smoke.py crates/iced-app/target/debug/utterlane.exe --hud-motion
# PASS light-hud-motion
# PASS dark-hud-motion

python -B crates/iced-app/tests/windows_iced_smoke.py crates/iced-app/target/debug/utterlane.exe --launch
# PASS launch-normal-on
# PASS launch-normal-off
# PASS launch-login-on
# PASS launch-login-off
```

The harness printed the candidate hash before each journey and the private desktop name. The console summary is in [harness-results.txt](harness-results.txt), SHA-256 `c6c4d34bc38d28598631641c5e3caf8565f9b51a67fb9465c8a823f3ace5e4a3`. The driver logs retain the exact width sets.

## Collapse witnesses

| Theme | OS animations | Collapse widths (physical px) | Reveal widths (physical px) | Result |
| --- | --- | --- | --- | --- |
| light | off | 88, 119, 120, 223, 432, 565, 566, 657, 733, 781, 800 | 88, 112, 152, 214, 278, 342, 409, 495, 553, 626, 627, 691, 742, 768, 795, 800 | PASS |
| dark | off | 88, 99, 119, 156, 187, 235, 286, 357, 428, 505, 591, 645, 720, 779, 800 | 88, 109, 141, 179, 180, 263, 327, 328, 412, 413, 530, 612, 706, 754, 782, 798, 800 | PASS |

The retired `animate_hud` preference was `true` in the light workspace and `false` in the dark workspace. Both themes animated. At 200% DPI the dot is 44 logical units (88 px) and the expanded bar is 400 logical units (800 px). The idle dot centre measured `(35, 135, 99)` in light and `(35, 133, 98)` in dark, within the ±3 tolerance of the approved `#238763`.

## Cell verdicts

| Cell | Status | Evidence | SHA-256 | Gate |
| --- | --- | --- | --- | --- |
| C1 capture state | PART | [hud-motion-light-expanded.png](hud-motion-light-expanded.png), [hud-motion-dark-expanded.png](hud-motion-dark-expanded.png), [iced-tests.txt](iced-tests.txt) | `9c64ac939842645feefcc259e6e6d4a014a821f75888ba6414f3ebc35ca9d164`, `bad9ce5f5ae3cd6c9fa178c6fe31dd6fa175f409ca02f4af2820d40a4ec56887`, `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-QA-TRANSPORT; no native state sequence. |
| C2 waveform | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-QA-TRANSPORT; no native meter trace. |
| C3 dot | PART | [hud-motion-light-dot.png](hud-motion-light-dot.png), [hud-motion-dark-dot.png](hud-motion-dark-dot.png), [iced-tests.txt](iced-tests.txt) | `43c5508101493e20ff6ebb1a6902b5d14a8958b52dafa029f8bd8a84f59e5c61`, `382ce34a84301f0c33b6ab632e7f66f17bd0ad501a19525492e578abbe439beb`, `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-INPUT-DESKTOP for tap/hold/hover/red recording. |
| C4 collapse | **PASS** | [hud-motion-light-driver.log](hud-motion-light-driver.log), [hud-motion-dark-driver.log](hud-motion-dark-driver.log), [hud-motion-light-expanded.png](hud-motion-light-expanded.png), [hud-motion-dark-expanded.png](hud-motion-dark-expanded.png) | `db8af2fe113299a66c61b15766674cf6d4639305cc942f82567bca92f52e82cb`, `001852fd8e7d389ae863c0513fdd54973714ae66ffa435083a888457369c928d`, `9c64ac939842645feefcc259e6e6d4a014a821f75888ba6414f3ebc35ca9d164`, `bad9ce5f5ae3cd6c9fa178c6fe31dd6fa175f409ca02f4af2820d40a4ec56887` | None for the keyboard-triggered morph. |
| C5 progress | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-QA-TRANSPORT; no native finishing state. |
| C6 scale | PART | [iced-tests.txt](iced-tests.txt), [launch-normal-on-hud.png](launch-normal-on-hud.png) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4`, `70c5a6cc7aa410dd1730a3a3d9ffac9137dbdb9d1c318067ecc134ead2a2204b` | G-INPUT-DESKTOP for the grip menu; keyboard menu still needs a native focus run. |
| C7 drag | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-INPUT-DESKTOP; no real pointer. |
| C8 edge resize | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-INPUT-DESKTOP; no native handle drag. |
| C9 keyboard | BLOCK | [hud-motion-light-driver.log](hud-motion-light-driver.log), [hud-motion-dark-driver.log](hud-motion-dark-driver.log) | `db8af2fe113299a66c61b15766674cf6d4639305cc942f82567bca92f52e82cb`, `001852fd8e7d389ae863c0513fdd54973714ae66ffa435083a888457369c928d` | W2; Tab reveal is not the visible **Keyboard control** button. |
| C10 global shortcut | PART | [platform-actions-tests.txt](platform-actions-tests.txt) | `dbdda38819bf912212032f384b515008a458a4d4b612a839d229f7e1b3d883af` | G-INPUT-DESKTOP; no physical chord. W2 adds the fourth command. |
| C11 tray | PART | [launch-normal-on-hud.png](launch-normal-on-hud.png), [launch-login-on-hud.png](launch-login-on-hud.png), [launch-normal-on-driver.log](launch-normal-on-driver.log), [launch-normal-off-driver.log](launch-normal-off-driver.log), [launch-login-on-driver.log](launch-login-on-driver.log), [launch-login-off-driver.log](launch-login-off-driver.log) | `70c5a6cc7aa410dd1730a3a3d9ffac9137dbdb9d1c318067ecc134ead2a2204b`, `5dc77c6b3c7c8fe16bbac62fd817815d1a990c352d03ff178cec6e268fa472e6`, `623ff90b855c42cd57be9d7805451280fb8bae377e75a033b8e96375b6003770`, `733bcd02008f64cb7aa5cc1ea9bfb7803eeb446937fe7d3433f30308e2dadebe`, `bb2943211c052c7fbbefdb31d76c450c378021e67afe5119cf461115de38d535`, `93c20146803c5f5b67ca0374ff6a65c19e9cf297edaa29f53df4d75126db9467` | G-INPUT-DESKTOP; no Explorer tray. |
| C12 focus theft | PART | [platform-hud-lifecycle.txt](platform-hud-lifecycle.txt), [hud-motion-light-driver.log](hud-motion-light-driver.log), [hud-motion-dark-driver.log](hud-motion-dark-driver.log) | `343d43ce20a3be5b0685a19a2b7bea695a48989e9c053b6cab74b7943d023c89`, `db8af2fe113299a66c61b15766674cf6d4639305cc942f82567bca92f52e82cb`, `001852fd8e7d389ae863c0513fdd54973714ae66ffa435083a888457369c928d` | Show-only witness; G-INPUT-DESKTOP for ordinary pointer actions. |
| C13 fallback | PART | [launch-normal-off-driver.log](launch-normal-off-driver.log), [launch-login-off-driver.log](launch-login-off-driver.log) | `733bcd02008f64cb7aa5cc1ea9bfb7803eeb446937fe7d3433f30308e2dadebe`, `93c20146803c5f5b67ca0374ff6a65c19e9cf297edaa29f53df4d75126db9467` | No forced HUD/shortcut failure. |

## Artifact hashes

| File | SHA-256 |
| --- | --- |
| candidate-hud-motion.json | `8cd4b84c546f8ad5a73b27f52ebc06066d7092a42cf723b16f819e888f7e5d3c` |
| candidate-launch.json | `921120d20633ff9ed4b62dfde6983d1800204c059aafb95b2625b499947baf07` |
| environment.txt | `0fa97e9ca7d5ead4932ba99581f36583af6b7928783b23dc7ff5dea676a7b780` |
| fixture-check.txt | `170c0c42e30b39c1eadbed1d0e16477131ea7cefed8578c10bdfe0f87f0dacb3` |
| harness-results.txt | `c6c4d34bc38d28598631641c5e3caf8565f9b51a67fb9465c8a823f3ace5e4a3` |
| hud-motion-light-dot.png | `43c5508101493e20ff6ebb1a6902b5d14a8958b52dafa029f8bd8a84f59e5c61` |
| hud-motion-light-expanded.png | `9c64ac939842645feefcc259e6e6d4a014a821f75888ba6414f3ebc35ca9d164` |
| hud-motion-dark-dot.png | `382ce34a84301f0c33b6ab632e7f66f17bd0ad501a19525492e578abbe439beb` |
| hud-motion-dark-expanded.png | `bad9ce5f5ae3cd6c9fa178c6fe31dd6fa175f409ca02f4af2820d40a4ec56887` |
| hud-motion-light-driver.log | `db8af2fe113299a66c61b15766674cf6d4639305cc942f82567bca92f52e82cb` |
| hud-motion-dark-driver.log | `001852fd8e7d389ae863c0513fdd54973714ae66ffa435083a888457369c928d` |
| launch-normal-on-hud.png | `70c5a6cc7aa410dd1730a3a3d9ffac9137dbdb9d1c318067ecc134ead2a2204b` |
| launch-login-on-hud.png | `5dc77c6b3c7c8fe16bbac62fd817815d1a990c352d03ff178cec6e268fa472e6` |
| launch-normal-on-driver.log | `623ff90b855c42cd57be9d7805451280fb8bae377e75a033b8e96375b6003770` |
| launch-normal-off-driver.log | `733bcd02008f64cb7aa5cc1ea9bfb7803eeb446937fe7d3433f30308e2dadebe` |
| launch-login-on-driver.log | `bb2943211c052c7fbbefdb31d76c450c378021e67afe5119cf461115de38d535` |
| launch-login-off-driver.log | `93c20146803c5f5b67ca0374ff6a65c19e9cf297edaa29f53df4d75126db9467` |
| iced-tests.txt | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` |
| platform-actions-tests.txt | `dbdda38819bf912212032f384b515008a458a4d4b612a839d229f7e1b3d883af` |
| platform-hud-lifecycle.txt | `343d43ce20a3be5b0685a19a2b7bea695a48989e9c053b6cab74b7943d023c89` |

The candidate JSON paths were sanitized from the local worktree prefix to `<worktree>` before committing; the executable hash and all other fields are unchanged. No transcript, audio, user path or window title is stored in the evidence. The screenshots contain the synthetic UI only.

## Not exercised

- Physical microphone, real model, capture journal, recovery or delivery.
- Real pointer tap/hold/hover/drag/edge resize and the red recording dot.
- Explorer tray, close-to-tray, Restore, Quit confirmation or an installed package.
- Global shortcut registration or delivery with another application focused.
- macOS, X11, Wayland, GNOME or KDE.
- Release packaging, signing, notarization, upgrade or removal.

These are the named gates in [the matrix](../../../matrix.md#return-gates). This run promotes only Windows C4. It does not establish parity.
