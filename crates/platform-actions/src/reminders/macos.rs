use super::{Command, Outcome};
use std::{
    ffi::{CString, c_char, c_int},
    ptr,
};

unsafe extern "C" {
    fn utterlane_reminder(permission_request: bool, body: *const c_char) -> c_int;
    fn utterlane_clear_reminder();
    fn utterlane_update(permission_request: bool, body: *const c_char) -> c_int;
    fn utterlane_clear_update();
}

fn map_result(value: c_int) -> Outcome {
    match value {
        1 => Outcome::Granted,
        2 => Outcome::Submitted,
        3 => Outcome::Blocked,
        4 => Outcome::Failed,
        _ => Outcome::Unavailable,
    }
}

#[derive(Default)]
pub(super) struct Backend {
    reminder_touched: bool,
    update_touched: bool,
    update_permission_requested: bool,
}
impl Backend {
    pub fn run(&mut self, command: Command, _: usize) -> Outcome {
        match command {
            Command::OpenSystemSettings => {
                // Launch only the system settings pane, and only after the user explicitly selects that action. This never grants permission.
                return if std::process::Command::new("/usr/bin/open")
                    .arg("x-apple.systempreferences:com.apple.preference.notifications")
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    Outcome::SettingsOpened
                } else {
                    Outcome::Unavailable
                };
            }
            Command::RequestPermission => {
                // The bridge copies the fixed text into an NSString before returning. No Rust object or borrowed pointer is captured by a completion handler.
                return map_result(unsafe { utterlane_reminder(true, ptr::null()) });
            }
            Command::Show(reminder) => {
                self.reminder_touched = true;
                let body = CString::new(reminder.body()).expect("fixed notification copy");
                return map_result(unsafe { utterlane_reminder(false, body.as_ptr()) });
            }
            Command::ShowUpdate(notice) => {
                self.update_touched = true;
                let body = CString::new(notice.body()).expect("fixed notification copy");
                // Ask for authorization only the first time an enabled update notification is needed.
                let request_permission = !self.update_permission_requested;
                self.update_permission_requested = true;
                // If a bridge reports granted without delivering, continue with submission
                // instead of dropping the first update notification.
                let outcome = map_result(unsafe { utterlane_update(request_permission, body.as_ptr()) });
                if outcome == Outcome::Granted && request_permission {
                    return map_result(unsafe { utterlane_update(false, body.as_ptr()) });
                }
                return outcome;
            }
        }
    }
    pub fn clear_reminders(&mut self) {
        if std::mem::take(&mut self.reminder_touched) {
            unsafe {
                utterlane_clear_reminder();
            }
        }
    }
    pub fn clear_updates(&mut self) {
        if std::mem::take(&mut self.update_touched) {
            unsafe {
                utterlane_clear_update();
            }
        }
    }
}
