use super::{Command, Outcome};
use std::{
    ffi::{CString, c_char, c_int},
    ptr,
};

unsafe extern "C" {
    fn utterlane_reminder(permission_request: bool, body: *const c_char) -> c_int;
    fn utterlane_clear_reminder();
}

#[derive(Default)]
pub(super) struct Backend {
    touched: bool,
}
impl Backend {
    pub fn run(&mut self, command: Command, _: usize) -> Outcome {
        let body = match command {
            Command::Show(reminder) => {
                Some(CString::new(reminder.body()).expect("fixed notification copy"))
            }
            Command::RequestPermission => None,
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
        };
        self.touched |= body.is_some();
        // The bridge copies the fixed text into an NSString before returning. No Rust object or borrowed pointer is captured by a completion handler.
        match unsafe {
            utterlane_reminder(
                body.is_none(),
                body.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            )
        } {
            1 => Outcome::Granted,
            2 => Outcome::Submitted,
            3 => Outcome::Blocked,
            4 => Outcome::Failed,
            _ => Outcome::Unavailable,
        }
    }
    pub fn clear(&mut self) {
        if std::mem::take(&mut self.touched) {
            unsafe {
                utterlane_clear_reminder();
            }
        }
    }
}
