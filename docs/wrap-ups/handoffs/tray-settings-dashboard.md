# Utterlane Desktop - tray Settings entry and Dashboard label handoff

Date: 2026-12-07

Repository: `C:/git/Utterlane-Desktop`, branch `feat/tray-settings`, branched from `origin/main` at `9a321cd`. No merge and no push were made.

Candidate: `b438457` (feature, release bump, native menu dump and the two handoff commits); the handoff itself is a docs-only commit on top. `origin/main` advanced to `2441df64` while the branch was open (HUD keyboard-control icon and an idle-timer settings fix; no file overlap with this branch), so the integrator can merge or rebase cleanly.

Scope: the native tray/menu-bar menu on Windows, Linux (X11 and Wayland sessions) and macOS; a new **Settings** entry that opens the in-app Settings surface and brings it forward; the existing workspace entry renamed from **Restore Utterlane** to **Utterlane Dashboard**; menu construction, tests and documentation.

Version: `platform-actions` 0.7.0 (new `TrayEntry`/`Activation` API, `Intent::Settings`, `activate_window`) and `utterlane` 0.33.0 (new user-facing entry), each a minor bump for one qualifying functional commit.

Verdict: source-complete on all three platforms. Windows menu construction, labels, ids and the command-to-surface path are verified by native and headless tests. Linux X11/Wayland and macOS are source-complete only: their native menus were not exercised in this checkout.

## Menu diff per platform

| Platform | Menu before | Menu after | Settings activation |
| --- | --- | --- | --- |
| Windows, Win32 popup from the notification-area icon | Restore Utterlane, Show HUD, Quit Utterlane | Utterlane Dashboard, Settings, Show HUD, Quit Utterlane | Restore when minimized, `SetForegroundWindow`, one `AttachThreadInput` retry on the foreground thread, then raise without activation and report `Requested` |
| Linux, StatusNotifierItem `com.canonical.dbusmenu` (one adapter for X11 and Wayland sessions) | Restore Utterlane, Show HUD, Quit Utterlane | Utterlane Dashboard, Settings, Show HUD, Quit Utterlane | X11: EWMH `_NET_ACTIVE_WINDOW` with source indication 1 and a stacking raise. Wayland: the toolkit exposes no activation request, so the compositor alone decides whether the window is raised |
| macOS, NSStatusItem menu | Restore Utterlane, Show HUD, Quit Utterlane | Utterlane Dashboard, Settings, Show HUD, Quit Utterlane | `NSApplication activateIgnoringOtherApps:`, deminiaturize, `makeKeyAndOrderFront`; reports `Requested` when AppKit does not make the window key |

All three menus are built from one table, `platform_actions::TrayEntry::ALL`, with stable row ids 1-4 and one intent per row. The rename therefore cannot survive on one platform while another keeps the old label, and an unknown native id is never dispatched.

## What the Settings entry does and does not do

- It calls the same `App::open_settings` used by the workspace sidebar and HUD gear, with the workspace Settings button as the invoker. The tray command and the in-app command reach the same window; a second command reuses it instead of opening a duplicate.
- It never calls `restore()`, so a workspace tucked into the tray stays tucked away. It never sends `Request::Toggle`, `Request::Notes` or a HUD keyboard-control intent, so an active take keeps running and keeps its own delivery target.
- It is skipped while the application is quitting or while the Settings-owned file picker is in front.
- Raising the window moves the OS focus as any user-initiated window activation would. If shortcut dictation is in flight, the final paste still follows the focus at completion, which is the existing behaviour and not a change made by this entry.

## Journeys and evidence

| ID | Start -> action | Expected | Evidence | Status |
| --- | --- | --- | --- | --- |
| T1 Windows menu construction | Build the popup menu from the shared table | Four rows in order, Settings and Utterlane Dashboard present, no Restore Utterlane | `tray_menu_rows_dump_the_shared_labels_and_ids` reads the labels back with `GetMenuStringW` | PASS |
| T2 Shared table | Read `TrayEntry::ALL` | Labels, ids and intents agree; no recording intent | `tray_menu_table_names_settings_and_the_dashboard_without_touching_a_take` | PASS |
| T3 Linux menu wire | Generate the D-Bus replies | Layout, grouped properties and click mapping name the same rows | `linux_portal::menu` unit tests | PASS (device-independent text) |
| T4 macOS menu rows | Build the AppKit row list | Four tags and titles in order | `menu_bar_rows_follow_the_shared_tray_table` | Source-complete only; the test cannot run on Windows |
| T5 Settings reaches the surface | Tray command -> app | Same window and invoker as the in-app command; repeat reuses it | `tray_settings_reaches_the_same_surface_and_window_as_the_workspace_command` | PASS on the bumped tree |
| T6 Active take untouched | Tucked workspace with an active take -> tray Settings | Settings opens; take, capture generation and page unchanged; no request sent | `tray_settings_keeps_a_tucked_workspace_and_an_active_take_untouched` | PASS on the bumped tree |
| T7 Design reference | Click the simulated desktop Dashboard button | Workspace returns | `tests/mockup_home.py`, `tests/mockup_settings.py`, `tests/mockup_recording_watch.py`, `tests/mockup_theme.py` and `tests/mockup_hud.py` on Edge | PASS, both themes |

## Verification runs

- `cargo test --manifest-path crates/platform-actions/Cargo.toml`: 73 passed, 1 ignored (the optional GIO wire check), including the native Win32 menu dump and the shared table test.
- `cargo test --manifest-path crates/iced-app/Cargo.toml tray_settings`: 2 passed, 179 filtered out, after the 0.33.0/0.7.0 bump and with the consuming lockfile updated.
- Full `cargo test --manifest-path crates/iced-app/Cargo.toml`: 179 passed, 1 ignored, 1 failed. The failure was the known intermittent `preferences::tests::hud_menu_steps_through_saved_presets_without_wrapping` (Windows access denied writing a preference file); the same test passed in isolation on the same candidate, matching the existing handoff's recorded flake.
- `cargo metadata --offline --locked --manifest-path crates/platform-actions/Cargo.toml`: exit 0. The same check for `crates/iced-app` cannot run offline on this host because the registry cache lacks the macOS-only `core-foundation v0.10.1` source; the lock was updated for the two path packages and the locked test build above proves it consistent.
- Build batches ran through `scripts/build_scratch.py` with `--locked --offline`. A parallel cold build hung repeatedly in `rustc` for `xet-runtime 1.8.1`; `CARGO_BUILD_JOBS=1` completed the same lane. One scratch root (`C:\ub`) and one batch in `C:\ub2` are unresolved because their writer marker survived the kill and the wrapper refuses to close them without a maintenance window.

## Known limits

- The Windows private desktop used for these tests has no Explorer notification area, so the real tray click and the foreground handoff were not exercised; only the native menu bytes and the app-side command path were.
- Linux X11 was not exercised: the window manager's `_NET_ACTIVE_WINDOW` decision, the stacking raise and the D-Bus menu were not observed on a live StatusNotifier host.
- Wayland cannot be asked to activate a window by this application: winit exposes no `xdg-activation` request. The Settings window still opens and the compositor may focus or raise it; otherwise it stays behind the active application.
- macOS AppKit activation and the menu-bar rows are source-complete only; they need a native run.
- The popup menu's own row order is asserted from the shared table; the native menu was not photographed.

## Files

- `crates/platform-actions/src/lib.rs`: `TrayEntry`, `Activation`, `Intent::Settings`, re-exports.
- `crates/platform-actions/src/win.rs`, `mac.rs`, `x11.rs`: menu construction from the table and native activation.
- `crates/platform-actions/src/linux_portal/menu.rs` (new), `linux_portal.rs`, `linux_portal/gio/tray.rs`: D-Bus menu generation from the table.
- `crates/iced-app/src/app.rs`: `Intent::Settings` dispatch, tray Settings command and activation, two tests.
- `crates/platform-actions/src/tests.rs`: shared table test.
- `docs/design-kit/README.md`, `docs/qa/hud-parity/matrix.md`, `docs/qa/hud-parity/targets/macos.md`, `docs/mockup-design/index.html`, `tests/mockup_*.py`, `TODO.md`: renamed label, documented menu and the remaining native checks.

## Next observation

Open the real tray on Windows Explorer, a Linux StatusNotifier host (X11 and Wayland) and the macOS menu bar with an active synthetic take; choose **Settings** and confirm the in-app dialog is frontmost, the take still runs and its delivery target is unchanged; then choose **Utterlane Dashboard** and confirm the workspace returns on its previous page.
