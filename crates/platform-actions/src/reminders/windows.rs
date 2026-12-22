use super::{Command, Outcome};
use windows_sys::Win32::{
    Foundation::HWND,
    System::Threading::GetCurrentProcessId,
    UI::{Shell::*, WindowsAndMessaging::GetWindowThreadProcessId},
};

const REMINDER_TITLE: &str = "Utterlane · Recording reminder";

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoticeSlot {
    Reminder,
    Update,
}

#[derive(Default)]
pub(super) struct Backend {
    shown: Option<(NoticeSlot, usize)>,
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

fn modify(window: usize, title: &str, body: &str) -> bool {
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
        szInfoTitle: wide(title),
        szInfo: wide(body),
        ..Default::default()
    };
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
}

impl Backend {
    pub fn run(&mut self, command: Command, window: usize) -> Outcome {
        if matches!(command, Command::OpenSystemSettings) {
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
        if matches!(command, Command::RequestPermission) {
            return permitted(window);
        }
        let status = permitted(window);
        if status != Outcome::Managed {
            return status;
        }
        match command {
            Command::Show(reminder) => {
                if modify(window, REMINDER_TITLE, &reminder.body()) {
                    self.shown = Some((NoticeSlot::Reminder, window));
                    Outcome::Submitted
                } else {
                    Outcome::Failed
                }
            }
            Command::ShowUpdate(notice) => {
                if modify(window, notice.title(), &notice.body()) {
                    self.shown = Some((NoticeSlot::Update, window));
                    Outcome::Submitted
                } else {
                    Outcome::Failed
                }
            }
            Command::RequestPermission | Command::OpenSystemSettings => unreachable!(),
        }
    }

    pub fn clear_reminders(&mut self) {
        if matches!(self.shown, Some((NoticeSlot::Reminder, _)))
            && let Some((_, window)) = self.shown.take()
        {
            modify(window, REMINDER_TITLE, "");
        }
    }

    pub fn clear_updates(&mut self) {
        if matches!(self.shown, Some((NoticeSlot::Update, _)))
            && let Some((_, window)) = self.shown.take()
        {
            modify(window, "Utterlane · Update available", "");
        }
    }
}
