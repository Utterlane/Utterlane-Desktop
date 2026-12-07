# Tray menu dump and platform status

Date: 2026-12-07. Candidate: branch `feat/tray-settings` (platform-actions 0.7.0, utterlane 0.33.0).

Every desktop builds the tray from `platform_actions::TrayEntry::ALL`. The row ids are the same on every platform so a native click maps back to the entry that was displayed.

| Id | Label | Command |
| --- | --- | --- |
| 1 | Utterlane Dashboard | `Intent::Restore`: bring the existing workspace forward |
| 2 | Settings | `Intent::Settings`: open the in-app Settings surface and raise it |
| 3 | Show HUD | `Intent::ShowHud` |
| 4 | Quit Utterlane | `Intent::Quit`, through the ordinary confirmation |

## Captured Windows menu

The Win32 popup is built by `append_tray_entries` and read back with `GetMenuStringW` in `tray_menu_rows_dump_the_shared_labels_and_ids`. The captured dump is:

```text
[(1, "Utterlane Dashboard"), (2, "Settings"), (3, "Show HUD"), (4, "Quit Utterlane")]
```

Reproduce with:

```powershell
python -B scripts/build_scratch.py --scratch C:\ub3 run --peak-bytes 2147483648 -- test -q --manifest-path crates/platform-actions/Cargo.toml -- --nocapture tray_menu
```

## Linux menu

`crates/platform-actions/src/linux_portal/menu.rs` generates the `com.canonical.dbusmenu` layout, grouped properties and click mapping from the same table; its unit tests assert the exact GVariant text and the id-to-command mapping. This text is device-independent and passes on the Windows test host. The StatusNotifierItem itself was not displayed on a live X11 or Wayland host in this checkout, so the native menu is source-complete only.

## macOS menu

`crates/platform-actions/src/mac.rs` builds the NSMenu rows from the same table and maps item tags back through `TrayEntry::from_id`. `menu_bar_rows_follow_the_shared_tray_table` asserts the AppKit row list, but it can only run on macOS, so the menu-bar item is source-complete only here.

## Native limits

- Windows: the private desktop used for the tests has no Explorer notification area, so the real tray click was not exercised; the menu bytes, the id mapping and the app-side command path were.
- Wayland: the toolkit exposes no activation request (no `xdg-activation`), so the Settings window opens and the compositor alone decides whether to raise it.
- X11: the application sends EWMH `_NET_ACTIVE_WINDOW`; the window manager may refuse or apply focus-stealing prevention.
