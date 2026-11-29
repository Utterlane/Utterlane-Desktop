use super::{Command, Outcome};
use windows_sys::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentProcessId,
    UI::{Shell::*, WindowsAndMessaging::GetWindowThreadProcessId},
};

#[derive(Default)]
pub(super) struct Backend {
    shown: Option<usize>,
}

fn permitted(window: usize) -> Outcome {
    if !ours(window) {
        return Outcome::Unavailable;
    }
    let mut status = 0;
    if unsafe { SHQueryUserNotificationState(&mut status) } < 0 {
        return Outcome::Unavailable;
    }
    if status == QUNS_ACCEPTS_NOTIFICATIONS {
        Outcome::Managed
    } else {
        Outcome::Blocked
    }
}

fn ours(window: usize) -> bool {
    let mut pid = 0;
    window != 0
        && unsafe {
            GetWindowThreadProcessId(window as HWND, &mut pid) != 0 && pid == GetCurrentProcessId()
        }
}

fn wide<const N: usize>(text: &str) -> [u16; N] {
    let mut result = [0; N];
    for (slot, ch) in result.iter_mut().take(N - 1).zip(text.encode_utf16()) {
        *slot = ch;
    }
    result
}

fn modify(window: usize, body: &str) -> bool {
    if !ours(window) {
        return false;
    }
    // Reuse Utterlane's already-registered tray icon. No new window, focus change, sound or replay after quiet time.
    let data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window as HWND,
        uID: 1,
        uFlags: if body.is_empty() {
            NIF_INFO
        } else {
            NIF_INFO | NIF_REALTIME
        },
        dwInfoFlags: NIIF_INFO | NIIF_NOSOUND | NIIF_RESPECT_QUIET_TIME,
        szInfoTitle: wide("Utterlane · Recording reminder"),
        szInfo: wide(body),
        ..Default::default()
    };
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
}

impl Backend {
    pub fn run(&mut self, command: Command, window: usize) -> Outcome {
        if command == Command::OpenSystemSettings {
            // Only a separate, explicit user gesture may foreground Windows Settings. Do not modify registry or notification policy.
            use std::ptr::{null, null_mut};
            use windows_sys::{Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL, core::w};
            let result = unsafe {
                ShellExecuteW(
                    null_mut(),
                    w!("open"),
                    w!("ms-settings:notifications"),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                )
            };
            return if result as isize > 32 {
                Outcome::SettingsOpened
            } else {
                Outcome::Unavailable
            };
        }
        let status = permitted(window);
        if command == Command::RequestPermission || status != Outcome::Managed {
            return status;
        }
        let Command::Show(reminder) = command else {
            unreachable!()
        };
        if modify(window, &reminder.body()) {
            self.shown = Some(window);
            Outcome::Submitted
        } else {
            Outcome::Failed
        }
    }
    pub fn clear(&mut self) {
        if let Some(window) = self.shown.take() {
            modify(window, "");
        }
    }
}
