# Handoff: KDE HUD progress-style compile fix

## Verdict and scope

Branch `fix/kde-hud-progress-style` starts from clean `main` `942ae51e5b469ed9b6e920b7ed652745b4431dba` (Desktop `0.51.4`; last published tag `v0.50.0`). It fixes the second Linux x64 release build failure, where `native/kde-hud/wire.h` declared `progressStyle` without a C++ type, and bumps Desktop to `0.51.5`. It is committed locally only; nothing was merged, pushed, tagged, or released. The failed `v0.51.3` and `v0.51.4` tags remain untouched at `5e23ce7` and `942ae51`, and neither has a release.

## Failed release attempts before this branch

| Attempt | Tag and commit | Failure | Residual state |
| --- | --- | --- | --- |
| `v0.51.3` | tag object `e639837583bc16b75512fd5f4a00b06b3ebf21ef` at `5e23ce7547755d09cf57eeaee153560d25023324` | Desktop release run `51460732641` Linux x64 job failed compiling `crates/platform-actions/src/linux_portal/gio/gnome/wlroots_client.rs` (`E0308`, `Option<String>` matched against `&str` patterns). Fixed in `v0.51.4` base and guarded by the new Desktop CI feature check. | Tag kept, no release, run went incomplete; only Windows and macOS x64 artifacts existed. |
| `v0.51.4` | tag object `6579b3888ebc66052d380e99bb196297f0715569` at `942ae51e5b469ed9b6e920b7ed652745b4431dba` | Desktop release run `51473996003` Linux x64 job `159069975941` failed building `native/kde-hud/wire.h`: `progressStyle` did not name a type (line 64), undeclared at lines 68 and 105. The C++ source used `const progressStyle = ...` with no type. | Tag kept, no release; at capture macOS arm64 had succeeded and Windows/macOS x64 were still running. |

## Commits and version ledger

| Item | Value |
| --- | --- |
| Branch base and release boundary | `942ae51e5b469ed9b6e920b7ed652745b4431dba` (`main`), Desktop `0.51.4`; last published tag `v0.50.0`; failed tags `v0.51.3` and `v0.51.4` untouched |
| Production fix | `9613ad27838506869697875f7f7c473f79d491f9` `fix(ui): declare KDE HUD progress style with explicit QString type` — changes `native/kde-hud/wire.h` to `const QString progressStyle = ...`; compatible fix, patch `0.51.4 -> 0.51.5` |
| Version bump | `8d097fce0003d7c90218cb5c616607b821713e1c` `chore(release): bump Utterlane Desktop to 0.51.5` — updates `crates/desktop/Cargo.toml` and `utterlane-desktop` entries in `crates/desktop/Cargo.lock`, `crates/iced-app/Cargo.lock`, `crates/app/headless/Cargo.lock`; bookkeeping, none |
| Handoff documentation | This docs-only commit; none |
| SemVer plan | `.utl-build/fix-kde-hud-progress-style/evidence/semver-plan.json`, SHA-256 `FC70653606DA7548C64AB4CE8E3D9C224F39443E226FAC0E06AF6641892E9B51`; `semver_bump.py verify --expected 0.51.5` passed (patch 1, none 0, final `0.51.5`) |

`crates/update` and `crates/updater` remain `0.1.0`; `native/release-update.json` keeps `engine_min_app_version` `0.51.0` and empty migration lists; engine pins remain CrispASR `c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9` and ggml `b2c04a757044b418009c9ec7b36485429f0b714e`. No `v0.51.x` test fixtures or historical docs were rewritten.

## Fix and native HUD audit

- `native/kde-hud/wire.h:64`: `const progressStyle` became `const QString progressStyle`. The conditional default remains `barber_pole`; `progressStyle` still rejects values other than `barber_pole` and `simplified`; `bar.style` projection is unchanged.
- Audited all C++/Qt/Objective-C source under `native/` for the same untyped `const` declaration; `native/kde-hud/wire.h` was the only match after the fix.
- Reviewed progress-style paths in `native/kde-hud/host.cpp`, `HudView.qml`, `fixture-peer.cpp`, `verify.cjs`, `native/gnome-hud` JS/protocol, `native/wayland-hud/src/surface.rs`, `crates/platform-actions/src/gnome_hud.rs`, and macOS AppKit `panel/progress.rs`; no other missing or invalid type found. JavaScript syntax checks passed for the GNOME files and `native/kde-hud/view-state.js`.
- **Desktop CI assessment:** existing Linux CI dependencies are only Rust plus `libasound2-dev`, `libwayland-dev`, `libx11-dev`, `libxcb1-dev`, `libxkbcommon-dev`, `libxkbcommon-x11-dev` and `pkg-config`. Compiling `native/kde-hud` needs Qt 6.8+, Qt DBus/Gui/Quick/QuickControls2, LayerShellQt 6 and Wayland development packages plus a C++ build (`scripts/build_unix_release.py plan --platform linux-x64` lists `qt6-base-dev`, `qt6-declarative-dev`, `qt6-wayland`, `liblayershellqtinterface-dev`, `layer-shell-qt` and QML modules). That is not a lightweight check using existing dependencies, and the Node `verify.cjs` check is source-level rather than a C++ compile. No new CI job was added to avoid a heavier, potentially flaky install/build; the native Linux release build remains the compile gate.

## Verification

| Check | Result | Notes |
| --- | --- | --- |
| `node --test native/kde-hud/verify.cjs` | 11 passed, 0 failed | Includes progress-style default and Simplified stripe checks; log in evidence |
| `python -B native/kde-hud/test_lifecycle.py` | 8 tests OK, 2 skipped | Explicit-profile lifecycle; log in evidence |
| `node --disable-warning=MODULE_TYPELESS_PACKAGE_JSON --test native/gnome-hud/protocol.test.js` | 18 passed, 0 failed | GNOME protocol and progress-style coverage |
| `python -B native/gnome-hud/package.test.py` | 2 passed | Packaged lifecycle and reproducible archive |
| `cargo +1.100.1 metadata --locked --offline` for desktop, iced-app, app/headless, update, updater | all exit 0 | Resolved `utterlane-desktop 0.51.5` in consuming manifests; `update` and `utterlane-updater` `0.1.0`; tomllib readback confirmed manifest and three lockfiles at `0.51.5` |
| `python -B scripts/build_scratch.py --scratch 'C:\lr-kde-fix' run --peak-bytes 3221225472 --toolchain 1.100.1 -- check --manifest-path crates/desktop/Cargo.toml` | exit 0 | Actual command `cargo +1.100.1 check --locked --offline --manifest-path crates/desktop/Cargo.toml`; `utterlane-desktop v0.51.5`; receipt `1a9db9bf2f1f404eb8d9ee411d37aab7` |
| `python ... semver_bump.py verify --plan ... --expected 0.51.5` | `PASS plan final is 0.51.5` | Plan reviewed; one functional patch commit |
| `git diff --check` | clean | Fix + lockfile + docs diff checked |

## Limits and next gates

- **Uncompiled C++ locally:** this Windows host has no Qt 6/LayerShellQt headers or CMake Qt environment (`qmake` unavailable; no `cl`/`clang++`), so `native/kde-hud/wire.h` was not compiled here. The fix was verified by source audit and the existing portable KDE tests; the authoritative compile check is the Linux x64 release job after merge and tag.
- **Independent review and release authorization:** `v0.51.5` is prepared locally only. Obtain independent review, then merge/push/tag/release under separate authorization; leave `v0.51.3` and `v0.51.4` tags and their failed runs untouched, and clean up only the exact worktree `.worktrees/fix-kde-hud-progress-style` while keeping the branch when authorized.
- **Release notes:** updated draft is at `%LOCALAPPDATA%\UtterlaneDesktop\release-store\v0.51.5-github-actions\release-notes.md`; final tagged commit, hosted run URL and 15-asset verification remain to be filled after the `v0.51.5` release workflow succeeds.
