use super::*;
use arboard::SetExtWindows;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::RefCell;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Controls::{
    EM_GETLIMITTEXT, EM_GETPASSWORDCHAR, EM_GETSEL, EM_REPLACESEL,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

mod hud;
pub use hud::{configure_hud, show_hud};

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

/// Replace the clipboard only when the user explicitly chooses Copy. Do not retrieve, back up, or restore unrelated clipboard data.
pub fn copy_text(text: &str) -> io::Result<()> {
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

fn process_birth(pid: u32) -> Option<u64> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut times = [FILETIME::default(); 4];
        let [created, exit, kernel, user] = &mut times;
        let ok = GetProcessTimes(handle, created, exit, kernel, user);
        CloseHandle(handle);
        (ok != 0)
            .then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

/// Snapshot only the foreign foreground control; never activate a window, inspect field text, or attach input queues.
pub fn capture_target() -> io::Result<Option<Target>> {
    Ok(snapshot(""))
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

fn snapshot(text: &str) -> Option<Target> {
    unsafe {
        let window = GetForegroundWindow();
        let mut process = 0;
        let thread = GetWindowThreadProcessId(window, &mut process);
        if window.is_null() || thread == 0 || process == GetCurrentProcessId() {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(thread, &mut info) == 0
            || info.hwndActive != window
            || info.hwndFocus.is_null()
            || info.hwndCaret != info.hwndFocus
            || info.flags & !GUI_CARETBLINKING != 0
            || GetAncestor(info.hwndFocus, GA_ROOT) != window
        {
            return None;
        }
        let mut focus_pid = 0;
        if GetWindowThreadProcessId(info.hwndFocus, &mut focus_pid) != thread
            || focus_pid != process
        {
            return None;
        }
        let birth = process_birth(process)?;
        // A caret can have identical screen coordinates at different offsets in a scrolled field. Only the original collapsed selection is an insertion destination.
        if !accepts_text(info.hwndFocus, text) {
            return None;
        }
        let selection = collapsed_offset(send(info.hwndFocus, EM_GETSEL, 0, 0)?)?;
        let rect = info.rcCaret;
        let mut after = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // A slow Edit message may coincide with a focus change within the same window. Recheck the actual focused control and caret after all cross-process probes.
        if GetGUIThreadInfo(thread, &mut after) == 0
            || after.hwndActive != window
            || after.hwndFocus != info.hwndFocus
            || after.hwndCaret != info.hwndFocus
            || after.flags & !GUI_CARETBLINKING != 0
            || [
                after.rcCaret.left,
                after.rcCaret.top,
                after.rcCaret.right,
                after.rcCaret.bottom,
            ] != [rect.left, rect.top, rect.right, rect.bottom]
            || GetForegroundWindow() != window
        {
            return None;
        }
        Some(Target {
            window: window as usize,
            focus: info.hwndFocus as usize,
            thread,
            process,
            birth,
            caret: [rect.left, rect.top, rect.right, rect.bottom],
            selection,
            change_epoch: None,
            text_length: None,
        })
    }
}

// All messages are documented system messages below WM_USER, marshalled by Windows across processes. Never send a pointer-bearing message to another thread of this process.
fn send(hwnd: HWND, message: u32, wp: usize, lp: isize) -> Option<usize> {
    let mut result = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            message,
            wp,
            lp,
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            150,
            &mut result,
        )
    };
    (ok != 0).then_some(result)
}

fn eligible_edit(class: &[u16], style: i32, enabled: bool, text: &str) -> bool {
    const NATIVE_EDIT: &[u16] = &[b'E' as u16, b'd' as u16, b'i' as u16, b't' as u16];
    const UNSUITABLE: i32 =
        ES_PASSWORD | ES_READONLY | ES_NUMBER | ES_UPPERCASE | ES_LOWERCASE | ES_OEMCONVERT;
    class == NATIVE_EDIT
        && enabled
        && style & UNSUITABLE == 0
        && (style & ES_MULTILINE != 0 || !text.contains(['\r', '\n']))
}

fn accepts_text(hwnd: HWND, text: &str) -> bool {
    unsafe {
        let mut class = [0u16; 64];
        let len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        let style = GetWindowLongW(hwnd, GWL_STYLE);
        let enabled =
            IsWindowVisible(hwnd) != 0 && IsWindowEnabled(hwnd) != 0 && IsWindowUnicode(hwnd) != 0;
        style != 0
            && eligible_edit(&class[..len as usize], style, enabled, text)
            && send(hwnd, EM_GETPASSWORDCHAR, 0, 0) == Some(0)
    }
}

fn collapsed_offset(selection: usize) -> Option<u32> {
    let selection = selection as u32;
    (selection != u32::MAX && (selection & 0xffff) == (selection >> 16))
        .then_some(selection & 0xffff)
}

/// Address an unchanged native Unicode Win32 `Edit` control at a collapsed selection. Rich or browser editors may reuse a control between documents; fall back to Copy if the original document cannot be verified. Run off the UI thread.
pub fn insert_text(target: &Target, text: &str) -> Insertion {
    if text.is_empty() || text.contains('\0') {
        return Insertion::Fallback(Fallback::InvalidText);
    }
    let current = || {
        let mut current = snapshot(text)?;
        if target.text_length.is_some() {
            current.text_length = Some(send(current.focus as HWND, WM_GETTEXTLENGTH, 0, 0)?);
        }
        current.change_epoch = target.change_epoch.map(|_| TARGET_CHANGES.load(Ordering::Acquire));
        Some(current)
    };
    route(target, current().as_ref(), |original| {
        let hwnd = original.focus as HWND;
        let denied = Insertion::Fallback(Fallback::UnsupportedControl);
        let normalized = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n");
        let encoded: Vec<u16> = normalized.encode_utf16().chain(Some(0)).collect();
        let (Some(length), Some(limit)) = (
            send(hwnd, WM_GETTEXTLENGTH, 0, 0),
            send(hwnd, EM_GETLIMITTEXT, 0, 0),
        ) else {
            return denied;
        };
        if encoded.len() - 1 > limit.saturating_sub(length) {
            return denied;
        }
        // Perform all potentially slow probes first, then recheck identity immediately before the addressed message. No SendInput, focus restoration, WM_PASTE or clipboard writes.
        route(original, current().as_ref(), |_| {
            if send(hwnd, EM_REPLACESEL, 1, encoded.as_ptr() as isize).is_some() {
                Insertion::Submitted
            } else {
                Insertion::Unconfirmed
            }
        })
    })
}

const TRAY_MESSAGE: u32 = WM_APP + 37;
const EXIT_MESSAGE: u32 = WM_APP + 38;
const REBIND_MESSAGE: u32 = WM_APP + 39;
const DISCARD_KEY_MESSAGE: u32 = WM_APP + 40;

// Reserve the replacement before releasing the old shortcut. Two IDs per command let both coexist during that transaction.
struct Hotkeys {
    bindings: Bindings,
    ids: [Option<i32>; 3],
}

impl Hotkeys {
    fn new(bindings: Bindings) -> Self {
        Self {
            bindings,
            ids: [None; 3],
        }
    }

    fn replace(
        &mut self,
        shortcut: Shortcut,
        chord: Chord,
        mut reserve: impl FnMut(i32, Chord) -> io::Result<()>,
        mut release: impl FnMut(i32) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut next = self.bindings;
        next.set(shortcut, chord)?;
        let slot = shortcut as usize;
        let old = self.ids[slot];
        if old.is_some() && self.bindings.get(shortcut) == chord {
            return Ok(());
        }
        let first = 1 + slot as i32;
        let id = if old == Some(first) { first + 3 } else { first };
        reserve(id, chord)?;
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
            let chord = self.bindings.get(shortcut);
            self.ids[shortcut as usize].is_some_and(|id| id as usize == wp)
                && (lp as u32 & 0xffff) == chord.modifiers
                && lp as u32 >> 16 == u32::from(chord.key)
        })
    }

    fn register_all(
        &mut self,
        mut register: impl FnMut(&mut Self, Shortcut, Chord) -> io::Result<()>,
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
    chord: Chord,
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
    capture: impl FnOnce() -> Option<Target>,
    pointer: impl FnOnce() -> Option<PointerAnchor>,
) -> PlatformEvent {
    match shortcut {
        Shortcut::Record => PlatformEvent::Action(Intent::ToggleRecording(capture())),
        Shortcut::Notes => PlatformEvent::Action(Intent::Notes),
        Shortcut::Recents => PlatformEvent::HistoryPicker {
            target: capture(),
            pointer: pointer(),
        },
    }
}

fn fresh_trigger(trigger: u32, last_input: u32, now: u32) -> bool {
    // Windows message/input clocks are 32-bit millisecond ticks. A delayed trigger still opens the picker or toggles recording, but cannot acquire an insertion ticket.
    now.wrapping_sub(trigger) <= 200 && (last_input.wrapping_sub(trigger) as i32) <= 0
}

fn shortcut_target(track_changes: bool) -> Option<Target> {
    unsafe {
        let time = GetMessageTime() as u32;
        let epoch = TARGET_CHANGES.load(Ordering::Acquire);
        let mut target = snapshot("")?;
        if track_changes {
            if !DISPATCH.try_with(|slot| slot.borrow().as_ref().is_some_and(|dispatch| dispatch.target_events.is_some())).ok()? {
                return None;
            }
            target.text_length = Some(send(target.focus as HWND, WM_GETTEXTLENGTH, 0, 0)?);
            target.change_epoch = Some(epoch);
        }
        let mut input = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // Only the last input timestamp, never the key value or text.
        (InSendMessage() == 0
            && GetLastInputInfo(&mut input) != 0
            && fresh_trigger(time, input.dwTime, GetTickCount()))
        .then_some(target)
    }
}

static TARGET_CHANGES: AtomicU64 = AtomicU64::new(0);

struct TargetEvents(Vec<HWINEVENTHOOK>);

impl TargetEvents {
    fn register() -> Option<Self> {
        let mut hooks = Self(Vec::new());
        for event in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_FOCUS, EVENT_OBJECT_VALUECHANGE] {
            // Observe changes only. Never query, store or forward foreign text or keys.
            let hook = unsafe {
                SetWinEventHook(event, event, null_mut(), Some(on_target_change), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)
            };
            if hook.is_null() {
                return None;
            }
            hooks.0.push(hook);
        }
        Some(hooks)
    }
}

impl Drop for TargetEvents {
    fn drop(&mut self) {
        for hook in self.0.drain(..) {
            unsafe { UnhookWinEvent(hook) };
        }
        TARGET_CHANGES.fetch_add(1, Ordering::Release);
    }
}

unsafe extern "system" fn on_target_change(
    _: HWINEVENTHOOK, event: u32, window: HWND, _: i32, _: i32, _: u32, _: u32,
) {
    if event != EVENT_OBJECT_VALUECHANGE || unsafe { GetAncestor(window, GA_ROOT) == GetForegroundWindow() } {
        TARGET_CHANGES.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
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
        let chord = Bindings::default().get(Shortcut::Record);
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
        assert_eq!(keys.ids.into_iter().flatten().collect::<Vec<_>>(), [1, 3]);
    }

    #[test]
    fn only_registered_exact_chords_dispatch_including_after_rebinding() {
        let mut keys = Hotkeys::new(Bindings::default());
        let packed = |vk: u16, mods: u32| ((u32::from(vk) << 16) | mods) as isize;
        let ctrl_space = packed(VK_SPACE, MOD_CONTROL);
        let record = Shortcut::Record;
        assert_eq!(keys.resolve(1, ctrl_space), None);
        keys.replace(
            record,
            keys.bindings.get(record),
            |_, _| Ok(()),
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(keys.resolve(1, ctrl_space), Some(record));
        assert_eq!(keys.resolve(1, packed(VK_SPACE, MOD_ALT)), None);
        assert_eq!(keys.resolve(2, ctrl_space), None);
        let new_chord = "Alt+F7".parse().unwrap();
        assert!(
            keys.replace(
                record,
                new_chord,
                |_, _| Err(io::Error::other("in use")),
                |_| panic!("released working binding")
            )
            .is_err()
        );
        assert_eq!(keys.resolve(1, ctrl_space), Some(record));
        keys.replace(record, new_chord, |_, _| Ok(()), |_| Ok(()))
            .unwrap();
        assert_eq!(keys.resolve(1, ctrl_space), None);
        assert_eq!(keys.resolve(4, packed(VK_F7, MOD_ALT)), Some(record));
    }

    #[test]
    fn history_carries_the_trigger_target_and_pointer_in_a_single_event() {
        let ticket = crate::tests::target();
        let pointer = PointerAnchor {
            x: 91,
            y: 92,
            left: 0,
            top: 10,
            right: 500,
            bottom: 300,
        };
        assert_eq!(
            shortcut_event(Shortcut::Recents, || Some(ticket.clone()), || Some(pointer)),
            PlatformEvent::HistoryPicker {
                target: Some(ticket),
                pointer: Some(pointer)
            }
        );
        assert_eq!(
            shortcut_event(Shortcut::Notes, || panic!(), || panic!()),
            PlatformEvent::Action(Intent::Notes)
        );
    }

    #[test]
    fn stale_queued_shortcut_never_targets_the_new_foreground_application() {
        assert!(fresh_trigger(100, 99, 106));
        assert!(fresh_trigger(u32::MAX - 2, u32::MAX - 3, 8));
        assert!(!fresh_trigger(100, 101, 106)); // Later user input; the focused app could have changed.
        assert!(!fresh_trigger(100, 99, 2_000)); // UI thread stalled with the trigger still queued.
    }

    #[test]
    fn edit_controls_that_would_transform_or_hide_text_must_fall_back() {
        let edit: Vec<_> = "Edit".encode_utf16().collect();
        assert!(eligible_edit(&edit, ES_MULTILINE, true, "two\nlines"));
        assert!(!eligible_edit(&edit, 0, true, "two\nlines"));
        for style in [
            ES_PASSWORD,
            ES_READONLY,
            ES_NUMBER,
            ES_UPPERCASE,
            ES_LOWERCASE,
            ES_OEMCONVERT,
        ] {
            assert!(!eligible_edit(&edit, style, true, "Abc"));
        }
        assert!(!eligible_edit(&edit, 0, false, "Abc"));
        for name in ["Chrome_RenderWidgetHostHWND", "RichEdit20W", "RICHEDIT50W", "RichEditD2DPT"] {
            let class: Vec<_> = name.encode_utf16().collect();
            assert!(!eligible_edit(&class, 0, true, "Abc"));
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
    target_events: Option<TargetEvents>,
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
    chord: Chord,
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

fn tray_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            emit(Intent::Restore);
            return;
        }
        let entries = [
            (1, w!("Restore Utterlane")),
            (2, w!("Show HUD")),
            (3, w!("Quit Utterlane")),
        ];
        let built = entries
            .into_iter()
            .all(|(id, label)| AppendMenuW(menu, MF_STRING, id, label) != 0);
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
            1
        };
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        match command {
            1 => emit(Intent::Restore),
            2 => emit(Intent::ShowHud),
            3 => emit(Intent::Quit),
            _ => (),
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            let shortcut =
                DISPATCH.with_borrow(|s| s.as_ref().and_then(|s| s.keys.resolve(wp, lp)));
            if let Some(shortcut) = shortcut {
                let event = shortcut_event(shortcut, || shortcut_target(shortcut == Shortcut::Record), || pointer_anchor().ok());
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
    pub fn rebind(&mut self, shortcut: Shortcut, chord: Chord) -> io::Result<()> {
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
            target_events: options.shortcuts.then(TargetEvents::register).flatten(),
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
