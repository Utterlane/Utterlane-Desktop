# Linux build and HUD verification

The two Linux compile regressions at `26fd7ca1414197b6cdc4a9294c62a7d7a8b278a9` are fixed in the two-parent merge `18a55ce14ad4237b3898bfe57b4cfd4d81b77988`. The follow-up merge `326d92d07c411002bbd0858fad96213f361af456` changed only the Desktop CI workflow to select `ubuntu-latest`. The GUI is `0.35.3`, `platform-actions` is `0.7.1`, and the CLI remains `0.31.3`.

**Linux compile check.** The same workflow on [unfixed source](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48692564547/job/149671485303) fails on the missing `Activation` import. [Restoring only that import](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48691922446/job/149669273451) lets `platform-actions` pass and exposes the `ashpd` `OpenUriRequest` import error in `iced-app`. On the [fixed head](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48692112453), both locked checks pass; `platform-actions` reports 64 passed and 2 ignored. Windows passes with its job definition unchanged.

**Native build.** The VM built `18a55ce` from its pristine archive with `cargo build --locked --offline --manifest-path crates/iced-app/Cargo.toml`. The recorded executable SHA-256 is `1732464a419b09af17cf3324edd5b916da3a6ee5583d9b01fcdde638aae981eb`. The workflow-only merge has identical product sources. The following observations on that executable are a limited native witness, not HUD parity acceptance. The full screenshots, trace excerpts, hashes, and receipt are in the private QA evidence store.

| Journey | Native observation | Status |
| --- | --- | --- |
| Xorg/Openbox with picom | Idle 44×44 → hovered 400×40 → collapsed 44×44. | Smoke passes; no measured 115 ms threshold. |
| Xorg/Openbox without picom | Stop/restart picom on the same binary. The idle HUD gains an opaque black backing without a compositor and is transparent after picom returns. | Reproduced session requirement. |
| Direct GNOME 50.1 Wayland | Shell and Mutter ran on `hyperv_drm` with software rendering; the paired extension was enabled and active. | Environment verified before VM restart. |
| GNOME initial Show and idle dot, light and dark | Shell completed authenticated `Open`, then issued `Close` before reporting a mapped HUD. The workspace showed the unavailable-HUD notice in each app theme. | Failed to show; workspace notice verified. |
| GNOME explicit raise and top-most; 115 ms hover; expansion and collapse; drag; edge resize; scale; keyboard access; nonactivation and focus | There was no mapped HUD to interact with after the disconnect. | Not qualified. |
| KDE Plasma and sway | Outside this native batch. | Not run. |

**Confirmed defect.** The visible layout calls `Clutter.Actor.raise_top()` in [`hud.js`](../../../native/gnome-hud/utterlane-hud@utterlane.github.io/hud.js). Introspection on GNOME 50.1 confirms that method is absent, while the parent actor's `set_child_above_sibling` is available. The Shell closed the paired session immediately after the app returned a visible initial state. The production extension handles presentation errors by detaching; the original pairing and package checks were left intact.

**Open checks.** Qualify a separate GNOME compatibility fix through the standard paired package and repeat the direct native matrix, including a real focused editor. The first native run establishes fallback notice visibility only; recording, Stop, recovery, and caret preservation remain unverified. Resume KDE or sway only with separate authorization.
