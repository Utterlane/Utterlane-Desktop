# Handoff: Linux wlroots progress-style build fix

## Verdict and scope

Branch `fix/wlroots-progress-style` is a fresh worktree branch from clean `main` `5e23ce7547755d09cf57eeaee153560d25023324` (Desktop `0.51.3`; last published tag `v0.50.0`; the failed `v0.51.3` tag remains untouched at `5e23ce7` with no release). It fixes the Linux-only compile error that failed Desktop release run `51460732641`, adds the missing Linux feature compile check to Desktop CI, and bumps Desktop to `0.51.4`. This preparation step is not merged, pushed, tagged, or released; independent review and explicit merge/push/tag/release authorization follow.

The failure was `E0308` at `crates/platform-actions/src/linux_portal/gio/gnome/wlroots_client.rs:561-568`: `decode_snapshot` matched `Option<String>` from `field(c"progressStyle")` against `Some("barber_pole")` and `Some("simplified")`. The file compiles only on Linux with `--features wlroots-hud`; Desktop CI only checked default features, so its Linux compile job stayed green while the release Unix build failed.

## Commits and version ledger

| Item | Value |
| --- | --- |
| Branch base and release boundary | `5e23ce7547755d09cf57eeaee153560d25023324` on `main`, Desktop `0.51.3`; last published tag `v0.50.0`; failed tag `v0.51.3` untouched |
| Production fix | `8595a4e384d8a136b8f4820fb0ac34d5f4a45e1b` `fix(actions): compile wlroots progress style decode on Linux` — adds `.as_deref()` before matching in `crates/platform-actions/src/linux_portal/gio/gnome/wlroots_client.rs`; compatible fix, patch `0.51.3 -> 0.51.4`; decoding semantics unchanged |
| CI update | `4cff381d47165f05c3855cc8ba11f9a58803172f` `ci: check wlroots-hud feature in Desktop CI` — adds the Linux compile-job step `cargo check --locked --features wlroots-hud --manifest-path crates/platform-actions/Cargo.toml`; tooling only, none (`0.51.4 -> 0.51.4`) |
| Version bump | `4e2ae70b2b0f917216b2e42ded4e4ce49c590138` `chore(release): bump Utterlane Desktop to 0.51.4` — changes `crates/desktop/Cargo.toml` and the `utterlane-desktop` entries in `crates/desktop/Cargo.lock`, `crates/iced-app/Cargo.lock` and `crates/app/headless/Cargo.lock` from `0.51.3` to `0.51.4`; lockfiles regenerated with offline `cargo metadata`; bookkeeping, none |
| Handoff documentation | This docs-only commit; none |
| SemVer plan | `.utl-build/fix-wlroots-progress-style/evidence/semver-plan.json`, SHA-256 `C8F2B2C03BF0B33D6A2E01637CF820CD28CFC85C576B477F79D7174456212910`; `semver_bump.py verify --expected 0.51.4` passed (counts for the fix and CI commits: patch 1, none 1; docs and version bookkeeping add none) |

`crates/update` and `crates/updater` remain at `0.1.0`; `native/release-update.json` keeps `engine_min_app_version` at `0.51.0` and empty migration lists; existing `v0.51.x` test fixtures and historical docs were not rewritten. Engine pins remain CrispASR `c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9` and ggml `b2c04a757044b418009c9ec7b36485429f0b714e`.

## Verification

| Check | Result | Scope and evidence |
| --- | --- | --- |
| Original release failure | `E0308` mismatched types, Linux x64 job `159025133488` in run `51460732641` | Actual Linux `--features wlroots-hud` compile; log retained in `%LOCALAPPDATA%\UtterlaneDesktop\release-store\v0.51.3-github-actions\failed-jobs.log` |
| `cargo check --locked --offline --features wlroots-hud --manifest-path crates/platform-actions/Cargo.toml` | exit 0 via build-scratch, Cargo 1.100.1 | Windows host; the exact command exits 0, but `target_os = "linux"` excludes `wlroots_client.rs` on this host. True Linux compile is the new Linux CI job after push/merge. |
| `cargo test --locked --offline --manifest-path crates/platform-actions/Cargo.toml` | exit 0: **82 passed, 0 failed, 1 ignored** (ignored: Windows private-desktop HUD lifecycle) | Includes `gnome_hud::tests::progress_style_defaults_to_barber_pole_and_serializes_simplified` and `native_hud_sources_carry_simplified_style_without_stripes`; no new executable test was added because the bug is Linux-only compile typing and the existing wire semantics tests pass |
| Desktop CI YAML parse | PyYAML `safe_load` passed; new step command exact | `.github/workflows/desktop-ci.yml` `linux-build-check` job |
| Locked offline `cargo metadata` | exit 0 for desktop, iced-app, app/headless, update and updater | Resolved `utterlane-desktop` `0.51.4` in desktop, iced-app and app/headless; `update` and `utterlane-updater` `0.1.0`; tomllib readback confirmed manifest and all three lockfiles at `0.51.4` |
| `cargo check --locked --offline --manifest-path crates/desktop/Cargo.toml` | exit 0 via build-scratch, Cargo 1.100.1 | `utterlane-desktop v0.51.4` checked |
| `git diff --check` | clean | Branch changes only |

## Limits, release notes and next gates

- **Linux compile still required after push/merge:** this Windows host cannot compile the Linux cfg; the new Linux CI step (`Check platform-actions wlroots HUD backend`) must pass before merging/tagging, and the Desktop release workflow's Linux x64 job must succeed on the final tag commit. WSL Ubuntu is present but its disk attachment is unavailable, so no local Linux verification was possible.
- **Native runtime:** no wlroots HUD runtime behavior was exercised; the change is compile-only plus `.as_deref()` with identical mapping (`barber_pole` -> `BarberPole`, `simplified` -> `Simplified`, missing -> `BarberPole`, unknown -> error).
- **Release naming:** prepare `0.51.4`; leave `v0.51.3` tag untouched (no release exists for it). The next tag/release must use `v0.51.4` at the final merged commit; the standard 15-asset set remains unchanged (`Utterlane-Desktop-0.51.4-*` app/Unix manifests/sources, four `Utterlane-CrispASR-crispasr-c6f65f1146d8-ggml-b2c04a757044-*` engine archives, and `Utterlane-Desktop-0.51.4-update.json`).
- **Prepared release notes:** updated draft at `%LOCALAPPDATA%\UtterlaneDesktop\release-store\v0.51.4-github-actions\release-notes.md`; insert the successful hosted run URL and final tag/commit evidence after the release workflow completes.
