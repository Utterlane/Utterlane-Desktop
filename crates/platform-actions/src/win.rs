use super::*;
use arboard::SetExtWindows;
use std::cell::RefCell;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Controls::{
    EM_GETLIMITTEXT, EM_GETPASSWORDCHAR, EM_GETSEL, EM_REPLACESEL,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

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
    Ok(snapshot())
}

fn snapshot() -> Option<Target> {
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
        if GetForegroundWindow() != window {
            return None;
        }
        let rect = info.rcCaret;
        Some(Target {
            window: window as usize,
            focus: info.hwndFocus as usize,
            thread,
            process,
            birth,
            caret: [rect.left, rect.top, rect.right, rect.bottom],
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

/// Conservative native insertion for an unchanged, editable Unicode Win32 `Edit` control at a collapsed selection. Browsers, rich editors, protected fields, and ambiguous destinations fall back to an explicit Copy. Run off the UI thread.
pub fn insert_text(target: &Target, text: &str) -> Insertion {
    if text.is_empty() || text.contains('\0') {
        return Insertion::Fallback(Fallback::InvalidText);
    }
    route(target, snapshot().as_ref(), |original| {
        let hwnd = original.focus as HWND;
        let mut class = [0u16; 64];
        let (len, style, enabled) = unsafe {
            (
                GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32),
                GetWindowLongW(hwnd, GWL_STYLE),
                IsWindowEnabled(hwnd) != 0 && IsWindowUnicode(hwnd) != 0,
            )
        };
        let denied = Insertion::Fallback(Fallback::UnsupportedControl);
        if !eligible_edit(&class[..len as usize], style, enabled, text)
            || send(hwnd, EM_GETPASSWORDCHAR, 0, 0) != Some(0)
        {
            return denied;
        }
        let Some(selection) = send(hwnd, EM_GETSEL, 0, 0) else {
            return denied;
        };
        if selection as u32 == u32::MAX || (selection & 0xffff) != ((selection >> 16) & 0xffff) {
            return denied;
        }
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
        route(original, snapshot().as_ref(), |_| {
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
const MODIFIERS: u32 = MOD_ALT | MOD_SHIFT;

fn key(shortcut: Shortcut) -> u16 {
    match shortcut {
        Shortcut::Record => VK_F8,
        Shortcut::Notes => VK_F9,
        Shortcut::Recents => VK_F10,
    }
}

fn hotkey_intent(
    wp: usize,
    lp: isize,
    active: &[Shortcut],
    capture: impl FnOnce() -> Option<Target>,
) -> Option<Intent> {
    let shortcut = active.iter().find(|&&s| usize::from(key(s)) == wp)?;
    if (lp as u32 & 0xffff) != MODIFIERS || lp as u32 >> 16 != u32::from(key(*shortcut)) {
        return None;
    }
    Some(match shortcut {
        Shortcut::Record => Intent::ToggleRecording(capture()),
        Shortcut::Notes => Intent::Notes,
        Shortcut::Recents => Intent::Recents,
    })
}

fn fresh_trigger(trigger: u32, last_input: u32, now: u32) -> bool {
    // Windows message/input clocks are 32-bit millisecond ticks. Compare signed differences across wrap; a late F8 still toggles capture, just without an insertion ticket.
    now.wrapping_sub(trigger) <= 200 && (last_input.wrapping_sub(trigger) as i32) <= 0
}

fn shortcut_target() -> Option<Target> {
    unsafe {
        let time = GetMessageTime() as u32;
        let target = snapshot()?;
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

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn only_registered_exact_chords_dispatch_and_only_record_inspects_focus() {
        let active = [Shortcut::Record, Shortcut::Notes, Shortcut::Recents];
        let packed = |vk: u16| ((u32::from(vk) << 16) | (MOD_ALT | MOD_SHIFT)) as isize;
        let no_capture = || -> Option<Target> { panic!("unexpected target capture") };
        assert_eq!(
            hotkey_intent(VK_F8.into(), packed(VK_F8), &active, || None),
            Some(Intent::ToggleRecording(None))
        );
        assert_eq!(
            hotkey_intent(VK_F9.into(), packed(VK_F9), &active, no_capture),
            Some(Intent::Notes)
        );
        assert_eq!(
            hotkey_intent(VK_F10.into(), packed(VK_F10), &active, no_capture),
            Some(Intent::Recents)
        );
        assert_eq!(
            hotkey_intent(VK_F9.into(), packed(VK_F9), &active[..1], no_capture),
            None
        );
        assert_eq!(
            hotkey_intent(VK_F8.into(), packed(VK_F9), &active, no_capture),
            None
        );
        assert_eq!(
            hotkey_intent(
                VK_F8.into(),
                packed(VK_F8) ^ MOD_ALT as isize,
                &active,
                no_capture
            ),
            None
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
        assert!(!eligible_edit(
            &"Chrome_RenderWidgetHostHWND"
                .encode_utf16()
                .collect::<Vec<_>>(),
            0,
            true,
            "Abc"
        ));
    }
}

struct Dispatch {
    sender: Sender<Intent>,
    active: Vec<Shortcut>,
    taskbar_created: u32,
    tray_enabled: bool,
}

// RegisterHotKey targets our own hidden window. The receiver only queues discrete configured shortcuts/tray commands; there is no keyboard hook.
thread_local! { static DISPATCH: RefCell<Option<Dispatch>> = const { RefCell::new(None) }; }

fn emit(intent: Intent) {
    DISPATCH.with_borrow(|s| {
        if let Some(s) = s {
            let _ = s.sender.send(intent);
        }
    });
}

fn tray_icon(hwnd: HWND, action: u32) -> bool {
    let mut icon = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
        uCallbackMessage: TRAY_MESSAGE,
        hIcon: unsafe { LoadIconW(null_mut(), IDI_APPLICATION) },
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
            (3, w!("Quit")),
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
            let intent = DISPATCH.with_borrow(|s| {
                s.as_ref()
                    .and_then(|s| hotkey_intent(wp, lp, &s.active, shortcut_target))
            });
            if let Some(intent) = intent {
                emit(intent);
            }
        }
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
}

impl PlatformActions {
    /// Initial availability is returned after registration. A collision disables only that binding. Dispatch is asynchronous via an unbounded std channel carrying small, user-triggered intents.
    pub fn start(options: Options, sender: Sender<Intent>) -> io::Result<Self> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let shutdown = Arc::new(unsafe { OwnedHandle::from_raw_handle(event) });
        let worker_event = shutdown.clone();
        let (ready, startup) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("platform-actions".into())
            .spawn(move || run(options, sender, ready, worker_event))?;
        match startup.recv() {
            Ok((window, availability)) => Ok(Self {
                availability,
                window,
                shutdown,
                worker: Some(worker),
            }),
            Err(_) => Err(worker
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("platform thread panicked")))
                .err()
                .unwrap_or_else(|| io::Error::other("platform actions did not start"))),
        }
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
    sender: Sender<Intent>,
    ready: Sender<(usize, Availability)>,
    shutdown: Arc<OwnedHandle>,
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
        let registered = if options.shortcuts {
            register_each(|s| {
                let vk = key(s);
                if RegisterHotKey(hwnd, i32::from(vk), MODIFIERS | MOD_NOREPEAT, u32::from(vk)) != 0
                {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error().to_string())
                }
            })
        } else {
            Registrations::default()
        };
        DISPATCH.set(Some(Dispatch {
            sender,
            active: registered.active.clone(),
            tray_enabled: options.tray,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        }));
        let tray_available = options.tray && tray_icon(hwnd, NIM_ADD);
        let report = Availability {
            shortcut_failures: registered.failures.clone(),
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
        registered.release(|s| {
            UnregisterHotKey(hwnd, i32::from(key(s)));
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
