# Windows HUD QA run 02 · 2026-12-03

> **Superseded for the current Windows candidate.** [Run 03](../2026-12-04-01/manifest.md) re-witnesses the published 0.29.1 release executable. Run 02 remains the 0.28.11 debug baseline and the first timed morph evidence.

Independent QA evidence for the [W8 matrix](../../../matrix.md). This run replaces the width-set-only collapse witness in [run 01](../2026-12-03-01/manifest.md) with chronological samples, a monotonicity check and a measured settle time. It still uses a private Win32 desktop, a synthetic presentation state and no microphone.

## Candidate

| Field | Value |
| --- | --- |
| product source | `3711880f08ae104fd89a4e8f987acd2f8e73df81` |
| product delta from `e72e253` | empty; the plan commit changed only `PRD.md` and `TODO.md` |
| QA harness commits | `45673bb956c64722ef1caaa50603c5ec97399b19` (OS policy read, dot colour), `3008772854f040b29d164aa7f7c5aa0875ff230b` (timed morph) |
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
| environment record | [environment.txt](environment.txt), SHA-256 `0fa97e9ca7d5ead4932ba99581f36583af6b7928783b23dc7ff5dea676a7b780` |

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
# 149 passed; 0 failed; 0 ignored; finished in 0.98s

cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib
# 32 passed; 0 failed; 1 ignored; finished in 0.03s

cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml --lib win::hud::tests::nonactivating_hud_lifecycle_on_private_desktop -- --exact --ignored
# 1 passed; 0 failed; finished in 0.15s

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

The console summary is in [harness-results.txt](harness-results.txt), SHA-256 `3620698ca41283831d23508997a6cbadba97d477aaace036e7bec042babfd574`.

## Timed morph witnesses

The harness samples the client width every 4 ms, records `(ms, width)`, requires at least three intermediate widths, requires the sequence to move toward its target, and requires the first movement to the final width to be at most 250 ms. The native window may resize in coarse steps; the test does not demand a per-poll pixel bound. A full skip is rejected by the intermediate-width requirement.

| Theme | OS animations | Direction | Intermediate samples | Settle (ms) | Result |
| --- | --- | --- | --- | --- | --- |
| light | off | collapse | 22 | 159.8 | PASS |
| light | off | reveal | 21 | 161.9 | PASS |
| dark | off | collapse | 21 | 157.5 | PASS |
| dark | off | reveal | 22 | 160.6 | PASS |

The dot is 88 physical px (44 logical) and the expanded bar 800 physical px (400 logical). The retired `animate_hud` preference was `true` in the light workspace and `false` in the dark workspace; both animated. The idle dot centre measured `(38, 137, 101)` in light and `(35, 134, 98)` in dark, within ±3 per channel of the approved `#238763`.

## Cell verdicts

| Cell | Status | Evidence | SHA-256 | Gate |
| --- | --- | --- | --- | --- |
| C1 capture state | PART | [hud-motion-light-timing.json](hud-motion-light-timing.json), [hud-motion-dark-timing.json](hud-motion-dark-timing.json), [iced-tests.txt](iced-tests.txt) | `4e622421792139458794c39716bf7ca9fb092a0659b87bef902a6bb266e49003`, `f26c5bcbc61bb439cdde5bdf9ad3d472addc48b312eebdab14d01ef14905d7ac`, `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-QA-TRANSPORT; no native state sequence. |
| C2 waveform | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-QA-TRANSPORT; no native meter trace. |
| C3 dot | PART | [hud-motion-light-dot.png](hud-motion-light-dot.png), [hud-motion-dark-dot.png](hud-motion-dark-dot.png), [hud-motion-light-timing.json](hud-motion-light-timing.json), [hud-motion-dark-timing.json](hud-motion-dark-timing.json) | `15049a2ecea7d7495305ad4021748f514631867ea17034080ef5d695e616bac5`, `e3f94bdde2e639d0f041660680eb0501cb3273a72a23cb330a796e30bb2c6564`, `4e622421792139458794c39716bf7ca9fb092a0659b87bef902a6bb266e49003`, `f26c5bcbc61bb439cdde5bdf9ad3d472addc48b312eebdab14d01ef14905d7ac` | G-INPUT-DESKTOP for tap/hold/hover/red recording. |
| C4 collapse | **PASS** | [hud-motion-light-timing.json](hud-motion-light-timing.json), [hud-motion-dark-timing.json](hud-motion-dark-timing.json), [hud-motion-light-expanded.png](hud-motion-light-expanded.png), [hud-motion-dark-expanded.png](hud-motion-dark-expanded.png) | `4e622421792139458794c39716bf7ca9fb092a0659b87bef902a6bb266e49003`, `f26c5bcbc61bb439cdde5bdf9ad3d472addc48b312eebdab14d01ef14905d7ac`, `ecc27093590855bbac9391951ca71ca62a48cd5fc7b95f88f2cbd7f37375c124`, `bad9ce5f5ae3cd6c9fa178c6fe31dd6fa175f409ca02f4af2820d40a4ec56887` | None for the keyboard-triggered morph. |
| C5 progress | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-QA-TRANSPORT; no native finishing state. |
| C6 scale | PART | [iced-tests.txt](iced-tests.txt), [launch-normal-on-hud.png](launch-normal-on-hud.png) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4`, `70c5a6cc7aa410dd1730a3a3d9ffac9137dbdb9d1c318067ecc134ead2a2204b` | G-INPUT-DESKTOP for the grip menu; keyboard menu still needs a native focus run. |
| C7 drag | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-INPUT-DESKTOP; no real pointer. |
| C8 edge resize | PART | [iced-tests.txt](iced-tests.txt) | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` | G-INPUT-DESKTOP; no native handle drag. |
| C9 keyboard | BLOCK | [hud-motion-light-driver.log](hud-motion-light-driver.log), [hud-motion-dark-driver.log](hud-motion-dark-driver.log) | `d40fc2be29a7b91f0f407066a9f142ad5dc0f6d02989276397ef0cc87e140013`, `080701db64d6b27ed0241ca2043b577128a8f657892e34cda8ffc934b9408c70` | W2; Tab reveal is not the visible **Keyboard control** button. |
| C10 global shortcut | PART | [platform-actions-tests.txt](platform-actions-tests.txt) | `dbdda38819bf912212032f384b515008a458a4d4b612a839d229f7e1b3d883af` | G-INPUT-DESKTOP; no physical chord. W2 adds the fourth command. |
| C11 tray | PART | [launch-normal-on-hud.png](launch-normal-on-hud.png), [launch-login-on-hud.png](launch-login-on-hud.png), [launch-normal-on-driver.log](launch-normal-on-driver.log), [launch-normal-off-driver.log](launch-normal-off-driver.log), [launch-login-on-driver.log](launch-login-on-driver.log), [launch-login-off-driver.log](launch-login-off-driver.log) | `70c5a6cc7aa410dd1730a3a3d9ffac9137dbdb9d1c318067ecc134ead2a2204b`, `5dc77c6b3c7c8fe16bbac62fd817815d1a990c352d03ff178cec6e268fa472e6`, `962dce3265c23c6719c9578526015c9f68e3cb00e7058580979b9c5927a9184f`, `8d182fcd176b63d6eb80b6b44395d300051b72486df948d774da473af74d9567`, `e3f5144f7137f2df76eb727bd7fe3d4983603399e591a97f443b85d2df0ef5cd`, `19e7a281f245fc20551bb4c744ab5a7f9e8659ec313f275534b0d4b94c023985` | G-INPUT-DESKTOP; no Explorer tray. |
| C12 focus theft | PART | [platform-hud-lifecycle.txt](platform-hud-lifecycle.txt), [hud-motion-light-driver.log](hud-motion-light-driver.log), [hud-motion-dark-driver.log](hud-motion-dark-driver.log) | `24e0f9dfffac04367e5ae18d38775b909a1967ecbb308374f92228613d3d1e22`, `d40fc2be29a7b91f0f407066a9f142ad5dc0f6d02989276397ef0cc87e140013`, `080701db64d6b27ed0241ca2043b577128a8f657892e34cda8ffc934b9408c70` | Show-only witness; G-INPUT-DESKTOP for ordinary pointer actions. |
| C13 fallback | PART | [launch-normal-off-driver.log](launch-normal-off-driver.log), [launch-login-off-driver.log](launch-login-off-driver.log) | `8d182fcd176b63d6eb80b6b44395d300051b72486df948d774da473af74d9567`, `19e7a281f245fc20551bb4c744ab5a7f9e8659ec313f275534b0d4b94c023985` | No forced HUD/shortcut failure. |

## Artifact hashes

| File | SHA-256 |
| --- | --- |
| candidate-hud-motion.json | `3b0af6f8f6d175ff92dd6e0da0fa4c5acad342b32d2e882ee08b284e4c590c4c` |
| candidate-launch.json | `93be6df975a9eb260662b1ee19c20a0538ac7936fd0354d6ff59e13c5059fcfc` |
| environment.txt | `0fa97e9ca7d5ead4932ba99581f36583af6b7928783b23dc7ff5dea676a7b780` |
| fixture-check.txt | `170c0c42e30b39c1eadbed1d0e16477131ea7cefed8578c10bdfe0f87f0dacb3` |
| harness-results.txt | `3620698ca41283831d23508997a6cbadba97d477aaace036e7bec042babfd574` |
| hud-motion-light-dot.png | `15049a2ecea7d7495305ad4021748f514631867ea17034080ef5d695e616bac5` |
| hud-motion-light-expanded.png | `ecc27093590855bbac9391951ca71ca62a48cd5fc7b95f88f2cbd7f37375c124` |
| hud-motion-light-timing.json | `4e622421792139458794c39716bf7ca9fb092a0659b87bef902a6bb266e49003` |
| hud-motion-light-driver.log | `d40fc2be29a7b91f0f407066a9f142ad5dc0f6d02989276397ef0cc87e140013` |
| hud-motion-dark-dot.png | `e3f94bdde2e639d0f041660680eb0501cb3273a72a23cb330a796e30bb2c6564` |
| hud-motion-dark-expanded.png | `bad9ce5f5ae3cd6c9fa178c6fe31dd6fa175f409ca02f4af2820d40a4ec56887` |
| hud-motion-dark-timing.json | `f26c5bcbc61bb439cdde5bdf9ad3d472addc48b312eebdab14d01ef14905d7ac` |
| hud-motion-dark-driver.log | `080701db64d6b27ed0241ca2043b577128a8f657892e34cda8ffc934b9408c70` |
| launch-normal-on-hud.png | `70c5a6cc7aa410dd1730a3a3d9ffac9137dbdb9d1c318067ecc134ead2a2204b` |
| launch-login-on-hud.png | `5dc77c6b3c7c8fe16bbac62fd817815d1a990c352d03ff178cec6e268fa472e6` |
| launch-normal-on-driver.log | `962dce3265c23c6719c9578526015c9f68e3cb00e7058580979b9c5927a9184f` |
| launch-normal-off-driver.log | `8d182fcd176b63d6eb80b6b44395d300051b72486df948d774da473af74d9567` |
| launch-login-on-driver.log | `e3f5144f7137f2df76eb727bd7fe3d4983603399e591a97f443b85d2df0ef5cd` |
| launch-login-off-driver.log | `19e7a281f245fc20551bb4c744ab5a7f9e8659ec313f275534b0d4b94c023985` |
| iced-tests.txt | `6a48dc1d84a3bb4d1034cbd61f22057705ab15878ab8ba99e3fddc1ffd3870e4` |
| platform-actions-tests.txt | `dbdda38819bf912212032f384b515008a458a4d4b612a839d229f7e1b3d883af` |
| platform-hud-lifecycle.txt | `24e0f9dfffac04367e5ae18d38775b909a1967ecbb308374f92228613d3d1e22` |

The candidate JSON paths were sanitized from the local worktree prefix to `<worktree>` before committing; the executable hash and all other fields are unchanged. No transcript, audio, user path or window title is stored in the evidence. The screenshots contain the synthetic UI only.

## Not exercised

- Physical microphone, real model, capture journal, recovery or delivery.
- Real pointer tap/hold/hover/drag/edge resize and the red recording dot.
- Explorer tray, close-to-tray, Restore, Quit confirmation or an installed package.
- Global shortcut registration or delivery with another application focused.
- macOS, X11, Wayland, GNOME or KDE.
- Release packaging, signing, notarization, upgrade or removal.

These are the named gates in [the matrix](../../../matrix.md#return-gates). This run promotes only Windows C4. It does not establish parity.
