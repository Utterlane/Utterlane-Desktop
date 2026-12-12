use super::*;
use arboard::SetExtWindows;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::RefCell;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

mod hud;
pub use hud::{
    HudKeyboardFocus, begin_hud_keyboard_control, configure_hud, ensure_hud_visible_on_top,
    hud_presence, show_hud,
};

/// [left, top, width, height] in the same window-scaled logical desktop units that Iced uses for get_position and move_to. Query afresh after a DPI/display change.
pub fn hud_work_area(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<[f32; 4]> {
    use windows_sys::Win32::{
        Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
        UI::HiDpi::GetDpiForWindow,
    };
    let hwnd = own_window(window)?;
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        logical_work_area(info.rcWork, GetDpiForWindow(hwnd))
    }
}

fn logical_work_area(rect: RECT, dpi: u32) -> io::Result<[f32; 4]> {
    if dpi == 0 || rect.right <= rect.left || rect.bottom <= rect.top {
        return Err(io::Error::other(
            "Invalid HUD window DPI or monitor work area",
        ));
    }
    let scale = 96.0 / f64::from(dpi);
    Ok([
        f64::from(rect.left),
        f64::from(rect.top),
        f64::from(rect.right) - f64::from(rect.left),
        f64::from(rect.bottom) - f64::from(rect.top),
    ]
    .map(|n| (n * scale) as f32))
}

/// Replace the clipboard without reading or retaining unrelated clipboard data.
pub(super) fn copy_text(text: &str) -> io::Result<()> {
    if text.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clipboard text contains NUL",
        ));
    }
    arboard::Clipboard::new()
        .map_err(io::Error::other)?
        .set()
        .exclude_from_cloud()
        .exclude_from_history()
        .text(text)
        .map_err(io::Error::other)
}

/// Send Windows' ordinary paste chord to the foreground input queue. The receiving app decides what to do with it.
pub(super) fn paste_clipboard() -> Insertion {
    send_paste_chord(|key| unsafe { GetAsyncKeyState(i32::from(key)) < 0 }, send_input)
}

fn send_input(inputs: &[INPUT]) -> u32 {
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    }
}

fn send_paste_chord(
    is_down: impl FnMut(u16) -> bool,
    mut send: impl FnMut(&[INPUT]) -> u32,
) -> Insertion {
    // SendInput does not reset physical keys. Avoid turning Paste into a different shortcut or releasing a key the user still holds.
    if [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(is_down) {
        return Insertion::Fallback(Fallback::InputBlocked);
    }
    let inputs = [(VK_CONTROL, false), (b'V' as u16, false), (b'V' as u16, true), (VK_CONTROL, true)]
        .map(|(key, release)| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    dwFlags: if release { KEYEVENTF_KEYUP } else { 0 },
                    ..Default::default()
                },
            },
        });
    match send(&inputs) {
        4 => Insertion::Submitted,
        0 => Insertion::Fallback(Fallback::InputBlocked),
        // Never repeat V after a partial submission; release only the keys this batch pressed.
        n => {
            let remaining = if n == 1 { &inputs[3..] } else { &inputs[n.max(2) as usize..] };
            send(remaining);
            Insertion::Unconfirmed
        }
    }
}

pub(super) fn type_text(text: &str) -> Insertion {
    send_unicode_text(text, send_input)
}

fn send_unicode_text(text: &str, mut send: impl FnMut(&[INPUT]) -> u32) -> Insertion {
    let Ok(count) = u32::try_from(text.encode_utf16().count().saturating_mul(2)) else {
        return Insertion::Fallback(Fallback::InputBlocked);
    };
    let mut inputs = Vec::new();
    if inputs.try_reserve_exact(count as usize).is_err() {
        return Insertion::Fallback(Fallback::InputBlocked);
    }
    // VK_PACKET carries a UTF-16 code unit in wScan; paired packets preserve the order of supplementary characters without consulting the keyboard layout.
    for unit in text.encode_utf16() {
        for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wScan: unit,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            });
        }
    }
    match send(&inputs) {
        sent if sent == count => Insertion::Submitted,
        0 => Insertion::Fallback(Fallback::InputBlocked),
        sent => {
            // An odd prefix left one down packet unmatched. Attempt only its release, never retransmit the remaining text.
            if sent % 2 == 1
                && let Some(release) = inputs.get(sent as usize)
            {
                send(std::slice::from_ref(release));
            }
            Insertion::Unconfirmed
        }
    }
}

pub fn pointer_anchor() -> io::Result<PointerAnchor> {
    unsafe {
        let mut point = POINT::default();
        if GetCursorPos(&mut point) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(anchor_at(point)?.0)
    }
}

pub fn hud_picker_anchor(window: &(impl HasWindowHandle + ?Sized), height: u32, _: f32) -> io::Result<PointerAnchor> {
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    let hwnd = own_window(window)?;
    let mut rect = RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return Err(io::Error::last_os_error());
        }
        let center = POINT {
            x: rect.left + (rect.right - rect.left) / 2,
            y: rect.top + (rect.bottom - rect.top) / 2,
        };
        let dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            return Err(io::Error::other("HUD DPI unavailable"));
        }
        let to_pixels = |logical| (f64::from(logical) * f64::from(dpi) / 96.).ceil() as i32;
        Ok(anchor_at(center)?.0.adjacent_to(rect.left, rect.top, rect.bottom, to_pixels(8), to_pixels(height)))
    }
}

fn anchor_at(
    point: POINT,
) -> io::Result<(PointerAnchor, windows_sys::Win32::Graphics::Gdi::HMONITOR)> {
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
            return Err(io::Error::other("Pointer monitor or work area unavailable"));
        }
        let area = info.rcWork;
        Ok((
            PointerAnchor {
                x: point.x,
                y: point.y,
                left: area.left,
                top: area.top,
                right: area.right,
                bottom: area.bottom,
            },
            monitor,
        ))
    }
}

/// Call from Iced's `window::run` with the popup's borrowed window and its desired outer size in logical units. Moves only this process's UI-thread window without activating it. This avoids scaling absolute desktop coordinates with the old monitor's DPI.
pub fn place_picker(
    window: &(impl HasWindowHandle + ?Sized),
    anchor: PointerAnchor,
    width: u32,
    height: u32,
) -> io::Result<()> {
    let hwnd = own_window(window)?;
    position_popup(hwnd, anchor, width, height)
}

fn own_window(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<HWND> {
    let handle = window.window_handle().map_err(io::Error::other)?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a Win32 popup",
        ));
    };
    let hwnd = handle.hwnd.get() as HWND;
    unsafe {
        let mut process = 0;
        if GetWindowThreadProcessId(hwnd, &mut process) != GetCurrentThreadId()
            || process != GetCurrentProcessId()
            || GetAncestor(hwnd, GA_ROOT) != hwnd
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected an owned top-level window on its event thread",
            ));
        }
        Ok(hwnd)
    }
}

/// Bring one of our own top-level windows forward after an explicit user command.
///
/// Windows only lets the foreground process change the foreground window. The tray menu
/// is owned by this process while it is open, which is usually enough. A refused request
/// is retried once with the foreground thread's input queue attached — the documented
/// alternative to synthesising an Alt keystroke — and, if Windows still keeps the focus
/// where it is, the window is raised without activation and `Requested` is reported.
pub fn activate_window(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<Activation> {
    let hwnd = own_window(window)?;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        if GetForegroundWindow() == hwnd {
            return Ok(Activation::Activated);
        }
        if SetForegroundWindow(hwnd) != 0 && GetForegroundWindow() == hwnd {
            return Ok(Activation::Activated);
        }
        let foreground = GetForegroundWindow();
        let mut process = 0;
        let foreground_thread = if foreground.is_null() {
            0
        } else {
            GetWindowThreadProcessId(foreground, &mut process)
        };
        let ui_thread = GetCurrentThreadId();
        let attached = foreground_thread != 0
            && foreground_thread != ui_thread
            && AttachThreadInput(foreground_thread, ui_thread, 1) != 0;
        let activated = SetForegroundWindow(hwnd) != 0 && GetForegroundWindow() == hwnd;
        if attached {
            AttachThreadInput(foreground_thread, ui_thread, 0);
        }
        if activated {
            return Ok(Activation::Activated);
        }
        // Keep the request visible even when the keyboard focus stays elsewhere.
        SetWindowPos(
            hwnd,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        Ok(Activation::Requested)
    }
}

fn position_popup(hwnd: HWND, anchor: PointerAnchor, width: u32, height: u32) -> io::Result<()> {
    unsafe {
        let (current, monitor) = anchor_at(POINT {
            x: anchor.x,
            y: anchor.y,
        })?;
        let (mut dpi_x, mut dpi_y) = (0, 0);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) < 0
            || dpi_x == 0
            || dpi_y == 0
        {
            return Err(io::Error::other("Pointer monitor DPI unavailable"));
        }
        let pixels =
            |size: u32, dpi: u32| u32::try_from((u64::from(size) * u64::from(dpi) + 48) / 96).ok();
        let rect = pixels(width, dpi_x)
            .zip(pixels(height, dpi_y))
            .and_then(|(w, h)| current.placement(w, h));
        let (x, y, w, h) = rect.ok_or_else(|| io::Error::other("Invalid popup dimensions"))?;
        let (w, h) = (
            i32::try_from(w).map_err(io::Error::other)?,
            i32::try_from(h).map_err(io::Error::other)?,
        );
        // A DPI-change handler can resize during the first move onto a different display. Reapply at most once at the destination scale.
        for _ in 0..2 {
            if SetWindowPos(
                hwnd,
                null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut actual = RECT::default();
            if GetWindowRect(hwnd, &mut actual) == 0 {
                return Err(io::Error::last_os_error());
            }
            if (actual.left, actual.top, actual.right, actual.bottom) == (x, y, x + w, y + h) {
                return Ok(());
            }
        }
        Err(io::Error::other(
            "Window constraints prevented pointer placement",
        ))
    }
}

const TRAY_MESSAGE: u32 = WM_APP + 37;
const EXIT_MESSAGE: u32 = WM_APP + 38;
const REBIND_MESSAGE: u32 = WM_APP + 39;
const DISCARD_KEY_MESSAGE: u32 = WM_APP + 40;

// Reserve the replacement before releasing the old shortcut. Two IDs per command let both coexist during that transaction.
struct Hotkeys {
    bindings: Bindings,
    ids: [Option<i32>; Shortcut::COUNT],
}

impl Hotkeys {
    fn new(bindings: Bindings) -> Self {
        Self {
            bindings,
            ids: [None; Shortcut::COUNT],
        }
    }

    fn replace(
        &mut self,
        shortcut: Shortcut,
        chord: Option<Chord>,
        mut reserve: impl FnMut(i32, Chord) -> io::Result<()>,
        mut release: impl FnMut(i32) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut next = self.bindings;
        next.replace(shortcut, chord)?;
        let slot = shortcut as usize;
        let old = self.ids[slot];
        let Some(binding) = chord else {
            if let Some(old) = old {
                release(old)?;
            }
            self.ids[slot] = None;
            self.bindings = next;
            return Ok(());
        };
        if old.is_some() && self.bindings.get(shortcut) == chord {
            return Ok(());
        }
        let first = 1 + slot as i32;
        let id = if old == Some(first) { first + Shortcut::COUNT as i32 } else { first };
        reserve(id, binding)?;
        if let Some(old) = old
            && let Err(error) = release(old)
        {
            release(id)?;
            return Err(error);
        }
        self.ids[slot] = Some(id);
        self.bindings = next;
        Ok(())
    }

    fn resolve(&self, wp: usize, lp: isize) -> Option<Shortcut> {
        Shortcut::ALL.into_iter().find(|&shortcut| {
            self.ids[shortcut as usize].is_some_and(|id| id as usize == wp)
                && self.bindings.get(shortcut).is_some_and(|chord| {
                    (lp as u32 & 0xffff) == chord.modifiers
                        && lp as u32 >> 16 == u32::from(chord.key)
                })
        })
    }

    fn register_all(
        &mut self,
        mut register: impl FnMut(&mut Self, Shortcut, Option<Chord>) -> io::Result<()>,
    ) -> Vec<(Shortcut, String)> {
        Shortcut::ALL
            .into_iter()
            .filter_map(|s| {
                register(self, s, self.bindings.get(s))
                    .err()
                    .map(|error| (s, error.to_string()))
            })
            .collect()
    }
}

fn rebind_native(
    keys: &mut Hotkeys,
    hwnd: HWND,
    shortcut: Shortcut,
    chord: Option<Chord>,
) -> io::Result<()> {
    keys.replace(
        shortcut,
        chord,
        |id, chord| {
            if unsafe {
                RegisterHotKey(
                    hwnd,
                    id,
                    chord.modifiers | MOD_NOREPEAT,
                    u32::from(chord.key),
                )
            } == 0
            {
                let error = io::Error::last_os_error();
                Err(io::Error::new(
                    error.kind(),
                    format!(
                        "{}: {chord} could not be registered: {error}",
                        shortcut.label()
                    ),
                ))
            } else {
                Ok(())
            }
        },
        |id| {
            if unsafe { UnregisterHotKey(hwnd, id) } == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        },
    )
}

fn shortcut_event(
    shortcut: Shortcut,
    pointer: impl FnOnce() -> Option<PointerAnchor>,
) -> PlatformEvent {
    match shortcut {
        Shortcut::Record => PlatformEvent::Action(Intent::ToggleRecording),
        Shortcut::Notes => PlatformEvent::Action(Intent::Notes),
        Shortcut::Recents => PlatformEvent::HistoryPicker {
            pointer: pointer(),
        },
        Shortcut::KeyboardControl => PlatformEvent::Action(Intent::KeyboardControl),
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    #[test]
    fn direct_text_submits_utf16_packets_in_one_batch_and_never_resends_text() {
        let expected_packets = [0x00e9, 0xd83c, 0xdf0d, 0x0065, 0x0301]
            .into_iter()
            .flat_map(|unit| {
                [
                    (unit, KEYEVENTF_UNICODE),
                    (unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                ]
            })
            .collect::<Vec<_>>();
        for (sent, expected, cleanup) in [
            (10, Insertion::Submitted, None),
            (0, Insertion::Fallback(Fallback::InputBlocked), None),
            (4, Insertion::Unconfirmed, None),
            (5, Insertion::Unconfirmed, Some(0xdf0d)),
        ] {
            let mut calls = Vec::new();
            let result = send_unicode_text("é🌍e\u{301}", |inputs| {
                calls.push(
                    inputs
                        .iter()
                        .map(|event| {
                            assert_eq!(event.r#type, INPUT_KEYBOARD);
                            let key = unsafe { event.Anonymous.ki };
                            assert_eq!(key.wVk, 0);
                            (key.wScan, key.dwFlags)
                        })
                        .collect::<Vec<_>>(),
                );
                if calls.len() == 1 {
                    sent
                } else {
                    inputs.len() as u32
                }
            });
            assert_eq!(result, expected);
            assert_eq!(calls[0], expected_packets);
            assert_eq!(calls.len(), 1 + usize::from(cleanup.is_some()));
            if let Some(unit) = cleanup {
                assert_eq!(calls[1], [(unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)]);
            }
        }
    }

    #[test]
    fn paste_submits_one_chord_and_never_resends_a_partial_keypress() {
        use super::*;

        for (sent, expected, cleanup) in [
            (4, Insertion::Submitted, &[][..]),
            (0, Insertion::Fallback(Fallback::InputBlocked), &[][..]),
            (1, Insertion::Unconfirmed, &[VK_CONTROL][..]),
            (2, Insertion::Unconfirmed, &[b'V' as u16, VK_CONTROL][..]),
            (3, Insertion::Unconfirmed, &[VK_CONTROL][..]),
        ] {
            let mut calls = Vec::new();
            let result = send_paste_chord(|_| false, |inputs| {
                calls.push(inputs.iter().map(|event| {
                    let key = unsafe { event.Anonymous.ki };
                    (key.wVk, key.dwFlags)
                }).collect::<Vec<_>>());
                if calls.len() == 1 { sent } else { inputs.len() as u32 }
            });
            assert_eq!(result, expected);
            assert_eq!(calls[0], [(VK_CONTROL, 0), (b'V' as u16, 0), (b'V' as u16, KEYEVENTF_KEYUP), (VK_CONTROL, KEYEVENTF_KEYUP)]);
            assert_eq!(calls.len(), if cleanup.is_empty() { 1 } else { 2 });
            if let Some(keys) = calls.get(1) {
                assert_eq!(*keys, cleanup.iter().map(|&key| (key, KEYEVENTF_KEYUP)).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn paste_does_not_inject_or_release_when_a_modifier_is_held() {
        for held in [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN] {
            assert_eq!(
                send_paste_chord(|key| key == held, |_| panic!("a physical modifier must not be changed")),
                Insertion::Fallback(Fallback::InputBlocked)
            );
        }
    }

    #[test]
    fn hud_work_area_matches_iced_signed_window_scale() {
        let rect = super::RECT {
            left: -2400,
            top: -150,
            right: -60,
            bottom: 1290,
        };
        assert_eq!(
            super::logical_work_area(rect, 144).unwrap(),
            [-1600.0, -100.0, 1560.0, 960.0]
        );
        assert!(super::logical_work_area(rect, 0).is_err());
        assert!(super::logical_work_area(super::RECT::default(), 96).is_err());
    }
    use super::*;

    #[test]
    fn record_default_is_control_space_not_a_layout_specific_character() {
        let chord = Shortcut::Record.default_chord();
        assert_eq!((chord.key, chord.modifiers), (VK_SPACE, MOD_CONTROL));
    }

    #[test]
    fn startup_conflicts_only_remove_the_failed_registration_from_dispatch_and_cleanup() {
        let mut keys = Hotkeys::new(Bindings::default());
        let failures = keys.register_all(|keys, shortcut, chord| {
            keys.replace(
                shortcut,
                chord,
                |_, _| {
                    if shortcut == Shortcut::Notes {
                        Err(io::Error::other("already taken"))
                    } else {
                        Ok(())
                    }
                },
                |_| panic!("released before registering"),
            )
        });
        assert_eq!(failures, [(Shortcut::Notes, "already taken".to_string())]);
        assert_eq!(keys.ids.into_iter().flatten().collect::<Vec<_>>(), [1, 3, 4]);
    }

    #[test]
    fn only_registered_exact_chords_dispatch_including_after_rebinding() {
        let mut keys = Hotkeys::new(Bindings::default());
        let packed = |vk: u16, mods: u32| ((u32::from(vk) << 16) | mods) as isize;
        let ctrl_space = packed(VK_SPACE, MOD_CONTROL);
        let record = Shortcut::Record;
        let control = Shortcut::KeyboardControl;
        let alt_shift_k = packed(u16::from(b'K'), MOD_ALT | MOD_SHIFT);
        assert_eq!(keys.resolve(1, ctrl_space), None);
        keys.replace(
            record,
            keys.bindings.get(record),
            |_, _| Ok(()),
            |_| panic!(),
        )
        .unwrap();
        keys.replace(control, keys.bindings.get(control), |_, _| Ok(()), |_| panic!()).unwrap();
        assert_eq!(keys.resolve(1, ctrl_space), Some(record));
        assert_eq!(keys.resolve(1, packed(VK_SPACE, MOD_ALT)), None);
        assert_eq!(keys.resolve(2, ctrl_space), None);
        let new_chord = "Alt+F7".parse().unwrap();
        assert!(
            keys.replace(
                record,
                Some(new_chord),
                |_, _| Err(io::Error::other("in use")),
                |_| panic!("released working binding")
            )
            .is_err()
        );
        assert_eq!(keys.resolve(1, ctrl_space), Some(record));
        keys.replace(record, Some(new_chord), |_, _| Ok(()), |_| Ok(()))
            .unwrap();
        assert_eq!(keys.resolve(1, ctrl_space), None);
        assert_eq!(keys.resolve(5, packed(VK_F7, MOD_ALT)), Some(record));
        assert_eq!(keys.resolve(4, alt_shift_k), Some(control));
    }

    #[test]
    fn history_carries_the_pointer_in_a_single_event() {
        let pointer = PointerAnchor {
            x: 91,
            y: 92,
            left: 0,
            top: 10,
            right: 500,
            bottom: 300,
        };
        assert_eq!(
            shortcut_event(Shortcut::Recents, || Some(pointer)),
            PlatformEvent::HistoryPicker {
                pointer: Some(pointer)
            }
        );
        assert_eq!(
            shortcut_event(Shortcut::Notes, || panic!()),
            PlatformEvent::Action(Intent::Notes)
        );
    }

    #[test]
    fn recording_shortcut_does_not_inspect_the_focused_field() {
        assert_eq!(
            shortcut_event(Shortcut::Record, || panic!("pointer query")),
            PlatformEvent::Action(Intent::ToggleRecording)
        );
    }

    #[test]
    fn tray_menu_rows_dump_the_shared_labels_and_ids() {
        use super::*;

        let menu = unsafe { CreatePopupMenu() };
        assert!(!menu.is_null());
        assert!(append_tray_entries(menu));
        unsafe {
            assert_eq!(
                GetMenuItemCount(menu),
                i32::try_from(TrayEntry::ALL.len()).unwrap()
            );
            let dump = TrayEntry::ALL.map(|entry| {
                let mut label = [0u16; 64];
                let length = GetMenuStringW(
                    menu,
                    u32::from(entry.id()),
                    label.as_mut_ptr(),
                    i32::try_from(label.len()).unwrap(),
                    MF_BYCOMMAND,
                );
                assert!(length > 0, "row {} has no native label", entry.id());
                (
                    entry.id(),
                    String::from_utf16_lossy(&label[..length as usize]),
                )
            });
            // The native rows are the shared table, not a second copy of the labels.
            assert_eq!(dump, TrayEntry::ALL.map(|entry| (entry.id(), entry.label().to_owned())));
            assert_eq!(dump[1], (2, "Settings".to_owned()));
            assert_eq!(dump[0], (1, "Utterlane Dashboard".to_owned()));
            assert!(!dump.iter().any(|(_, label)| label == "Restore Utterlane"));
            // Evidence for the QA record: the exact native rows, read back from Win32.
            println!("{dump:?}");
            DestroyMenu(menu);
        }
    }


}

struct Dispatch {
    sender: EventSink,
    keys: Hotkeys,
    pending: Arc<Mutex<Mailbox>>,
    taskbar_created: u32,
    tray_enabled: bool,
    discard: Option<DiscardKeyHook>,
}

struct DiscardKeyHook {
    handle: HHOOK,
    key: u32,
    generation: u32,
    down: bool,
}

impl Drop for DiscardKeyHook {
    fn drop(&mut self) {
        unsafe { UnhookWindowsHookEx(self.handle) };
    }
}

unsafe extern "system" fn discard_key_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let event = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        let _ = DISPATCH.try_with(|slot| {
            let Ok(mut slot) = slot.try_borrow_mut() else { return };
            let Some(dispatch) = slot.as_mut() else { return };
            let Some(hook) = &mut dispatch.discard else { return };
            if event.vkCode != hook.key || event.flags & LLKHF_INJECTED != 0 {
                return;
            }
            match message as u32 {
                WM_KEYUP | WM_SYSKEYUP => hook.down = false,
                WM_KEYDOWN if !std::mem::replace(&mut hook.down, true) => {
                    let outside_workspace = unsafe {
                        let mut process = 0;
                        GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
                        process != 0 && process != GetCurrentProcessId()
                    };
                    let modified = [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
                        .into_iter()
                        .any(|key| unsafe { GetAsyncKeyState(i32::from(key)) < 0 });
                    if outside_workspace && !modified {
                        let age = unsafe { GetTickCount() }.wrapping_sub(event.time);
                        if age <= 500 && let Some(at) = std::time::Instant::now()
                            .checked_sub(std::time::Duration::from_millis(u64::from(age)))
                        {
                            dispatch.sender.send(PlatformEvent::RecordingDiscard {
                                generation: hook.generation, key: hook.key as u16, at,
                            });
                        }
                    }
                }
                WM_SYSKEYDOWN => hook.down = true,
                _ => (),
            }
        });
    }
    // The foreign app retains its ordinary keyboard input. No other key event is retained or forwarded by Utterlane.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

struct Rebind {
    shortcut: Shortcut,
    chord: Option<Chord>,
    reply: Sender<io::Result<()>>,
}

#[derive(Default)]
struct Mailbox {
    request: Option<Rebind>,
    discard_request: Option<Option<(u16, u32)>>,
    closed: bool,
}

// Ordinary shortcuts use RegisterHotKey. The pass-through discard-key observer only exists while a live HUD can display its warning.
thread_local! { static DISPATCH: RefCell<Option<Dispatch>> = const { RefCell::new(None) }; }

fn emit(intent: Intent) {
    DISPATCH.with_borrow(|s| {
        if let Some(s) = s {
            s.sender.send(PlatformEvent::Action(intent));
        }
    });
}

fn tray_icon(hwnd: HWND, action: u32) -> bool {
    // The graphical host embeds the Utterlane mark as resource 1. Standalone consumers may omit it.
    let mut mark = unsafe { LoadIconW(GetModuleHandleW(null()), 1usize as *const u16) };
    if mark.is_null() {
        mark = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
    }
    let mut icon = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
        uCallbackMessage: TRAY_MESSAGE,
        hIcon: mark,
        ..Default::default()
    };
    // NOTIFYICONDATAW is packed on 32-bit Windows; build the array separately instead of borrowing a potentially unaligned field.
    let mut tip = [0u16; 128];
    for (slot, unit) in tip.iter_mut().zip("Utterlane".encode_utf16()) {
        *slot = unit;
    }
    icon.szTip = tip;
    unsafe { Shell_NotifyIconW(action, &icon) != 0 }
}

/// Append every shared tray row to a popup menu. Kept separate from showing the menu so
/// the native labels and identifiers can be inspected without a notification area, and so
/// Windows cannot drift from the table the other desktops use.
fn append_tray_entries(menu: HMENU) -> bool {
    TrayEntry::ALL.into_iter().all(|entry| {
        // AppendMenuW borrows a NUL-terminated UTF-16 string; the table stores UTF-8.
        let mut label: Vec<u16> = entry.label().encode_utf16().collect();
        label.push(0);
        unsafe { AppendMenuW(menu, MF_STRING, usize::from(entry.id()), label.as_ptr()) != 0 }
    })
}

fn tray_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            // Without a native menu the click still has one useful destination.
            emit(TrayEntry::Dashboard.intent());
            return;
        }
        let built = append_tray_entries(menu);
        let mut cursor = POINT::default();
        let command = if built && GetCursorPos(&mut cursor) != 0 {
            SetForegroundWindow(hwnd);
            TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
                cursor.x,
                cursor.y,
                0,
                hwnd,
                null(),
            )
        } else {
            i32::from(TrayEntry::Dashboard.id())
        };
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        // TrackPopupMenu returns the chosen row id, or zero when the menu was dismissed.
        if command > 0
            && let Some(entry) = u16::try_from(command).ok().and_then(TrayEntry::from_id)
        {
            emit(entry.intent());
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            let shortcut =
                DISPATCH.with_borrow(|s| s.as_ref().and_then(|s| s.keys.resolve(wp, lp)));
            if let Some(shortcut) = shortcut {
                let event = shortcut_event(shortcut, || pointer_anchor().ok());
                DISPATCH.with_borrow(|s| {
                    if let Some(s) = s {
                        s.sender.send(event)
                    }
                });
            }
        }
        REBIND_MESSAGE => DISPATCH.with_borrow_mut(|s| {
            if let Some(s) = s {
                let request = s
                    .pending
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .request
                    .take();
                if let Some(request) = request {
                    let result = rebind_native(&mut s.keys, hwnd, request.shortcut, request.chord);
                    let _ = request.reply.send(result);
                }
            }
        }),
        DISCARD_KEY_MESSAGE => DISPATCH.with_borrow_mut(|state| {
            if let Some(state) = state {
                let request = state.pending.lock().unwrap_or_else(|error| error.into_inner())
                    .discard_request.take();
                let Some(binding) = request else { return };
                state.discard.take();
                let Some((key, generation)) = binding else { return };
                let handle = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(discard_key_hook), GetModuleHandleW(null()), 0) };
                if handle.is_null() {
                    state.sender.send(PlatformEvent::RecordingDiscardUnavailable(generation));
                } else {
                    state.discard = Some(DiscardKeyHook {
                        handle, key: u32::from(key), generation,
                        down: unsafe { GetAsyncKeyState(i32::from(key)) < 0 },
                    });
                }
            }
        }),
        TRAY_MESSAGE if wp == 1 => match lp as u32 {
            WM_LBUTTONUP => emit(Intent::Restore),
            WM_RBUTTONUP => tray_menu(hwnd),
            _ => (),
        },
        EXIT_MESSAGE | WM_CLOSE => unsafe {
            EndMenu();
            PostQuitMessage(0);
        },
        _ => {
            let recreate = DISPATCH.with_borrow(|s| {
                s.as_ref().is_some_and(|s| {
                    s.tray_enabled && s.taskbar_created != 0 && s.taskbar_created == msg
                })
            });
            if recreate {
                if !tray_icon(hwnd, NIM_ADD) {
                    emit(Intent::TrayUnavailable);
                }
            } else {
                return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            }
        }
    }
    0
}

pub struct PlatformActions {
    pub availability: Availability,
    window: usize,
    shutdown: Arc<OwnedHandle>,
    worker: Option<JoinHandle<io::Result<()>>>,
    shortcuts_enabled: bool,
    pending: Arc<Mutex<Mailbox>>,
    requested_discard: Option<(u16, u32)>,
}

impl PlatformActions {
    pub(crate) fn reminder_window(&self) -> usize {
        if self.availability.tray_available {
            self.window
        } else {
            0
        }
    }

    /// Initial availability is returned after registration. A collision disables only that binding. Dispatch is asynchronous via an unbounded std channel carrying small, user-triggered intents.
    pub fn start(options: Options, sender: Sender<Intent>) -> io::Result<Self> {
        Self::launch(options, Bindings::default(), EventSink::Legacy(sender))
    }

    pub fn start_with_bindings(
        options: Options,
        bindings: Bindings,
        sender: Sender<PlatformEvent>,
    ) -> io::Result<Self> {
        Self::launch(options, bindings, EventSink::Contextual(sender))
    }

    fn launch(options: Options, bindings: Bindings, sender: EventSink) -> io::Result<Self> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let shutdown = Arc::new(unsafe { OwnedHandle::from_raw_handle(event) });
        let worker_event = shutdown.clone();
        let (ready, startup) = mpsc::channel();
        let pending = Arc::new(Mutex::new(Mailbox::default()));
        let worker_pending = pending.clone();
        let worker = thread::Builder::new()
            .name("platform-actions".into())
            .spawn(move || {
                run(
                    options,
                    bindings,
                    sender,
                    ready,
                    worker_event,
                    worker_pending,
                )
            })?;
        match startup.recv() {
            Ok((window, availability)) => Ok(Self {
                availability,
                window,
                shutdown,
                worker: Some(worker),
                shortcuts_enabled: options.shortcuts,
                pending,
                requested_discard: None,
            }),
            Err(_) => Err(worker
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("platform thread panicked")))
                .err()
                .unwrap_or_else(|| io::Error::other("platform actions did not start"))),
        }
    }

    /// Observe only the selected unmodified key while the live HUD can give a confirmation warning.
    pub fn watch_recording_discard(&mut self, binding: Option<(u16, u32)>) -> io::Result<()> {
        if !self.shortcuts_enabled || self.requested_discard == binding {
            return Ok(());
        }
        let mut pending = self.pending.lock().unwrap_or_else(|error| error.into_inner());
        if pending.closed {
            return Err(io::Error::other("Shortcut service stopped"));
        }
        let previous = pending.discard_request.replace(binding);
        if unsafe { PostMessageW(self.window as HWND, DISCARD_KEY_MESSAGE, 0, 0) } == 0 {
            pending.discard_request = previous;
            return Err(io::Error::last_os_error());
        }
        self.requested_discard = binding;
        Ok(())
    }

    /// A failed edit leaves the existing registration active. Serialize settings requests on a controller worker; never use unacknowledged edits to refresh the displayed shortcut.
    pub fn rebind(&mut self, shortcut: Shortcut, chord: Option<Chord>) -> io::Result<()> {
        if !self.shortcuts_enabled {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Global shortcuts are disabled",
            ));
        }
        let (reply, response) = mpsc::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|err| err.into_inner());
            if pending.closed {
                return Err(io::Error::other("Shortcut service stopped"));
            }
            pending.request = Some(Rebind {
                shortcut,
                chord,
                reply,
            });
            if unsafe { PostMessageW(self.window as HWND, REBIND_MESSAGE, 0, 0) } == 0 {
                let error = io::Error::last_os_error();
                pending.request.take();
                return Err(error);
            }
        }
        response
            .recv()
            .map_err(|_| io::Error::other("Shortcut service stopped"))??;
        self.availability
            .shortcut_failures
            .retain(|(failed, _)| *failed != shortcut);
        Ok(())
    }

    pub fn stop(mut self) -> io::Result<()> {
        self.finish()
    }
    fn finish(&mut self) -> io::Result<()> {
        if let Some(worker) = self.worker.take() {
            if !worker.is_finished() {
                // A full thread message queue must not strand registered hotkeys. The event wakes the main pump independently; the window message interrupts a modal tray menu.
                unsafe {
                    SetEvent(self.shutdown.as_raw_handle());
                    PostMessageW(self.window as HWND, EXIT_MESSAGE, 0, 0);
                }
            }
            return worker
                .join()
                .map_err(|_| io::Error::other("platform thread panicked"))?;
        }
        Ok(())
    }
}

impl Drop for PlatformActions {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn run(
    options: Options,
    bindings: Bindings,
    sender: EventSink,
    ready: Sender<(usize, Availability)>,
    shutdown: Arc<OwnedHandle>,
    pending: Arc<Mutex<Mailbox>>,
) -> io::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class_name: Vec<u16> = format!("Utterlane.PlatformActions.{}", GetCurrentThreadId())
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(io::Error::last_os_error());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            w!("Utterlane"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            let error = io::Error::last_os_error();
            UnregisterClassW(class_name.as_ptr(), instance);
            return Err(error);
        }
        let mut keys = Hotkeys::new(bindings);
        let shortcut_failures = if options.shortcuts {
            keys.register_all(|keys, s, chord| rebind_native(keys, hwnd, s, chord))
        } else {
            Vec::new()
        };
        let taskbar_created = if options.tray {
            RegisterWindowMessageW(w!("TaskbarCreated"))
        } else {
            0
        };
        DISPATCH.set(Some(Dispatch {
            sender,
            keys,
            pending: pending.clone(),
            tray_enabled: options.tray,
            taskbar_created,
            discard: None,
        }));
        let tray_available = taskbar_created != 0 && tray_icon(hwnd, NIM_ADD);
        let report = Availability {
            shortcut_failures,
            tray_available,
        };
        let mut result = Ok(());
        if ready.send((hwnd as usize, report)).is_ok() {
            let mut msg = MSG::default();
            let event = shutdown.as_raw_handle();
            loop {
                match MsgWaitForMultipleObjectsEx(
                    1,
                    &event,
                    INFINITE,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                ) {
                    WAIT_OBJECT_0 => break,
                    WAIT_FAILED => {
                        result = Err(io::Error::last_os_error());
                        break;
                    }
                    _ => (),
                }
                if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        break;
                    }
                    DispatchMessageW(&msg);
                }
            }
        }
        {
            let mut pending = pending.lock().unwrap_or_else(|err| err.into_inner());
            pending.closed = true;
            pending.request.take();
        }
        if tray_available && WaitForSingleObject(shutdown.as_raw_handle(), 0) != WAIT_OBJECT_0 {
            emit(Intent::TrayUnavailable);
        }
        DISPATCH.with_borrow(|s| {
            if let Some(s) = s {
                for id in s.keys.ids.iter().flatten() {
                    UnregisterHotKey(hwnd, *id);
                }
            }
        });
        if options.tray {
            tray_icon(hwnd, NIM_DELETE);
        }
        DISPATCH.set(None);
        DestroyWindow(hwnd);
        UnregisterClassW(class_name.as_ptr(), instance);
        result
    }
}
