# HUD always-on-top and Show HUD handoff

## Scope and verdict

This feature closes the Windows loss of the floating controls' top-most band and makes every existing show or raise path request the same visible-on-top state. Windows is source-complete and has a passing real-window private-desktop test that clears `WS_EX_TOPMOST` and proves the ensure operation restores it without activation. macOS AppKit, X11, GNOME, KDE and wlroots are source-complete but still require their native manual checks. The exact external event that first clears a top-most band on a long-running Windows session is not attributed; the verified defect is that the app never repaired a lost band, and every explicit Show HUD only restarted the HUD's linger.

Candidate: branch `fix/hud-always-on-top`, tip on top of `origin/main` `7e30b9f` (this record was first written at `40ba9d6`; later commits only restore explicit X11 trait imports and add this record). This is a fix candidate, not a release.

## Root cause with evidence

Windows applies `window::Level::AlwaysOnTop` while creating the HUD and `show_hud` calls `SetWindowPos(HWND_TOPMOST)` only during that creation. When the HUD already exists, `App::open_hud` returned through `hud_event(Event::Show)` and never called a platform show or raise. The three-second HUD poll queried only the monitor work area. On this Windows host a real 0.30.0 HUD showed `WS_EX_TOPMOST` at launch; after an external `SetWindowPos(HWND_NOTOPMOST)` its extended style stayed without `WS_EX_TOPMOST` for more than eight seconds while the app ran, with no repair. That is the observed persistent visible-but-not-top-most state. The event that clears the band varies with another top-most utility, a full-screen or display transition, resume, or a shell or compositor restart; once cleared, no path restored it.

The other adapters had the same one-call shape. X11 set `_NET_WM_STATE_ABOVE` only while the window was unmapped and its `show_hud` only validated a hidden window. AppKit set `NSFloatingWindowLevel` only at panel construction, and `MacHudPanel::show` returned a content refresh when the panel was already visible. GNOME placed its actor in the Shell chrome group but an explicit show did not raise it above sibling chrome.

Ruled out as the sole cause on Windows: window recreation while open (the HUD is not recreated), an owner loss (no owner is set), a display or DPI change rewriting the style (winit's DPI path uses `SWP_NOZORDER`), and the nonactivation subclass (it preserves unrelated style bits). A real display sleep, Explorer restart, exclusive full-screen app and monitor hotplug were not exercised on this host.

## Shared operation and adapters

`hud_core::ensure_visible_on_top` is the single idempotent operation. `hud-core/src/presence.rs` defines `Presence::{Missing, Hidden, Visible}`, `TopMost::{Asserted, NotAsserted, Unknown}`, `Ensure::{Created, Shown, Reasserted, Recreated}` and `HudSurface`. It shows a hidden surface, raises a visible one, verifies a re-assert when the platform can report the band, and falls back to `recreate_top_most` when it cannot.

- Windows `crates/platform-actions/src/win/hud.rs`: `hud_presence`, `ensure_hud_visible_on_top`, `raise_top_most`. It re-applies `HWND_TOPMOST` with `SWP_NOACTIVATE`, verifies `IsWindowVisible` and `WS_EX_TOPMOST`, and leaves recreation to the window owner.
- X11 `crates/platform-actions/src/x11/hud.rs`: `hud_presence`, `ensure_hud_visible_on_top`, `add_above`. It sends `_NET_WM_STATE` add for `_NET_WM_STATE_ABOVE` and `_NET_RESTACK_WINDOW`, records the state for the next presence read, and keeps the pre-map validation path.
- AppKit `crates/platform-actions/src/mac/panel.rs`: `MacHudPanel::presence`, `ensure_visible_top_most`, the visible `show` branch, and the three-second `refresh` audit. The panel now joins all spaces and full-screen spaces.
- GNOME `crates/platform-actions/src/gnome_hud.rs`, `native/gnome-hud/.../hud.js`: a monotonic `raise` counter in the existing snapshot. The extension raises its chrome actor when the counter changes or when it returns from a hidden full-screen, overview or monitor state. KDE and wlroots layer surfaces keep their top-layer role and ignore the counter.
- Iced app `crates/iced-app/src/app/hud.rs` and `app.rs`: `Event::Show`, `Event::CaptureReveal` and `Event::Reveal` now chain `ensure_hud_top_most`; the monitor poll reports the band through `Event::Area(area, on_top)`; `Message::HudEnsure` closes and reopens once after a failed explicit ensure. `State::reopen` now keeps anchor, bar sizes, finishing, force-expand and linger, and `initial_window` keeps the current output height, so recreation preserves position, scale and expansion.

## Entry points

| Entry point | Path | New behavior |
| --- | --- | --- |
| Home Show HUD | `Action::Hud` to `App::open_hud(false)` | Existing HUD raises through the platform ensure; creation uses the same ensure with top-most set |
| Tray Show HUD | `Intent::ShowHud` to `App::open_hud(false)` | Same as Home; a failed ensure recreates once and keeps the take |
| Automatic capture reveal | `Update::ShowHud` to `App::open_hud(true)` | Same ensure plus capture reveal |
| Idle dot tap/hold and HUD keyboard reveal | `Event::Reveal` | Same ensure after the reveal state |
| Internal recreate | `Message::Closed` with a pending recreate | Reopens the HUD with preserved state and live content; no second HUD |

No separate in-app History Show HUD control exists in this revision; History uses the Recents picker, which is not a HUD show command. The tray, Home, capture reveal, dot and keyboard paths above are the complete show/raise set in the source.

## Tests and evidence

Commands run in `C:\git\Utterlane-Desktop\.worktrees\hud-always-on-top`:

- `cargo test --manifest-path crates/hud-core/Cargo.toml --locked --offline` — 11 unit tests and 4 motion-contract tests pass. The presence tests cover missing, hidden, visible, visible-but-not-top-most, refused/ignored re-assert with preserved recreation, and an owner that cannot recreate.
- `cargo test --manifest-path crates/platform-actions/Cargo.toml --locked --offline` — 75 passed, 1 ignored (the real private-desktop test). The run includes the X11 atom contract and the GNOME raise-serial test.
- `cargo test --manifest-path crates/platform-actions/Cargo.toml --locked --offline win::hud::tests::nonactivating_hud_lifecycle_on_private_desktop -- --ignored --exact --nocapture` — 1 passed. This creates a real Win32 window on a private desktop, asserts `WS_EX_TOPMOST`, clears it with `HWND_NOTOPMOST`, calls `ensure_hud_visible_on_top`, asserts the style returns and the active window does not change.
- `cargo test --manifest-path crates/iced-app/Cargo.toml --locked --offline --bin utterlane -- --exact app::hud::tests::recreation_keeps_placement_scale_and_expansion_intent --test-threads=1` — 1 passed. This was run twice: the first run exposed that `State::reopen` reset `area`, so the new window started at the default position; preserving `area` fixed it and the rerun passed.
- `cargo test --manifest-path crates/iced-app/Cargo.toml --locked --offline --bin utterlane -- app::hud::tests --test-threads=1` — 24 passed, 0 failed. This is the full HUD module in one process, including launch preference and keyboard tests.
- `cargo check --manifest-path crates/iced-app/Cargo.toml --locked --offline --tests` — exit 0, 2m 00s, observed peak 1.6 GB, in the `C:\us` build-scratch lane. This compiles the app integration and the new recreation test.
- A runtime 0.30.0 observation on this host recorded `WS_EX_TOPMOST` at launch and no repair after an external clear for 8+ seconds. That run used temporary data and was stopped; it is diagnostic evidence, not a candidate test.

The complete iced-app suite (189 tests) was not run locally: the HUD module's 24 tests passed in one process, and the remaining modules were not linked or executed in this batch. CI runs every iced-app test case in its own process.

## Level 6 journey and failure matrix

| ID | Promise | Start to action | Expected and invariants | Observed | Evidence | Status |
| --- | --- | --- | --- | --- | --- | --- |
| H1 | Windows HUD stays in the top-most band over a long session | Open HUD, clear the band externally, keep the app running | The three-second audit reads the band and re-asserts it; capture and content continue | Top-most restored by explicit ensure; periodic audit compiled, not observed through a real 3 s loss | private-desktop test; source audit | partial |
| H2 | Home Show HUD brings a visible lost HUD back | Home button when HUD exists and is not top-most | One ensure call sets `HWND_TOPMOST` and does not activate; no second HUD | Platform call verified directly; full button-to-window journey not clicked in this batch | `ensure_hud_visible_on_top` test | partial |
| H3 | Tray Show HUD does the same | Tray menu Show HUD | Same ensure and preserved take | Source route shares `open_hud`/`hud_event`; tray click not exercised | source trace | not run |
| H4 | Idle dot and keyboard reveal do the same | Dot tap/hold or keyboard focus reveal | Same ensure; 115 ms hover and app motion unchanged | Source route added; pointer/keyboard journey not exercised | source trace | not run |
| H5 | Recreation preserves position, scale, expansion and content | Force an ensure failure while visible | New window uses saved area, anchor/bars/output; active take caption and meter reappear; no second HUD | The Iced HUD test now runs: area, anchor, bars, finishing, force-expand and linger survive `reopen`, and the first window size keeps the output height | 24 HUD tests pass; `hud-core` fake recreate test | pass (Windows unit) |
| H6 | Non-activating behavior survives the repair | Clear band on a visible nonactivating HUD, call ensure | `GetActiveWindow` stays on the previous window; no keyboard capture | Passed on the private desktop | native test | pass (Windows) |
| H7 | Approved motion and hover unchanged | Open HUD, hover, expand, start capture | 115 ms hover, 180 ms app reveal, no OS motion gate | No animation code changed; not re-run in this batch | diff review | not run |
| H8 | macOS AppKit panel stays floating and full-space visible | Show HUD while visible; full-screen space; display change | Level re-stated, ordered front, all-space behavior, no key focus | Source only | source diff | not run |
| H9 | X11 `_NET_WM_STATE_ABOVE` is re-asserted | Show HUD while viewable; WM raises another window | Add-above and restack messages; no focus steal | Source only; X11 tests are protocol contracts | source diff, atom test | not run |
| H10 | GNOME/KDE/wlroots remain above normal windows | Show HUD from extension/helper | GNOME raises its chrome actor; layer-shell stays top; no duplicate surface | Source only | source diff, raise-serial test | not run |

## Review follow-up (2026-12-10)

An independent review found that the first X11 pass could not prove a raise: it wrote the window-manager-owned `_NET_WM_STATE` property after sending the request, so `hud_presence` reported the application's value instead of the compositor's. The property write is removed; the ensure call reports the band as unverified once and the next three-second audit reads the real property. The X11 raise now uses `_NET_WM_STATE_ADD` and a normal `ConfigureWindow` `Above` request, not the pager-only `_NET_RESTACK_WINDOW` message. A hidden existing X11 window now returns an error so the owner recreates it through Iced rather than pretending a window it cannot map is shown. `initial_window` now honors an anchor without a work area, so X11 recreation returns to the dragged position even though its work-area query is unavailable. Two consecutive failed audits mark the surface lost; the next explicit Show recreates it. A second `HudEnsure` error after `close` reports instead of looping. On macOS the existing three-second poll now follows the app's intent to show the panel, not `isVisible`, so a system or space hide can be repaired while a user Hide stops the tick.

The full HUD module was rerun after the fixes: 24 passed, 0 failed, including the order that production uses for `initial_window` before `reopen`.

## Known defects and untested paths

Known defects: none newly identified in the Windows repair path. The periodic audit cannot recreate by itself; it re-asserts every three seconds and, after two consecutive failures, marks the surface as lost. The next explicit Show then recreates it once with top-most set at creation. A repeated refusal after recreation waits for another explicit Show, so the audit cannot enter a recreation loop.

Untested paths: the exact first clearing event on a long Windows run, a real sleep/resume, a real monitor hotplug or DPI change, an Explorer or DWM restart, an exclusive full-screen app, the full Iced app test suite, a real Home or tray click, macOS AppKit, X11 under a window manager, GNOME 46/48/50, Plasma 6 and sway/wlroots. Native qualification remains for those targets.

## Build and storage note

The first managed iced-app test build hit the known 260-character MSVC link path (`LNK1104`) in the default scratch root. Retrying under `C:\us` removed the path failure. After reclaiming the failed targets the host had about 12 GB free, so the HUD test build was admitted with a 6 GB seed and the default 5 GiB reserve; the observed peak was 1.9 GB. The check batch was closed after its receipt; the HUD test batch target is retained for receipt `42f0d291df1c4efcbd271931ae66af5b`. No source checkout, accepted executable or peer worktree was removed.
