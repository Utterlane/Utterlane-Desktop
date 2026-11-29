//! Desktop intents and destination-bound transcript delivery. Registration is opt-in, and Copy is always a separate user action.

use std::io;
use std::sync::mpsc::Sender;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{PlatformActions, capture_target, copy_text, insert_text};

#[derive(Debug, Default, Clone, Copy)]
pub struct Options {
    pub shortcuts: bool,
    pub tray: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Record,
    Notes,
    Recents,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// Keep this ticket on the take being started. A subsequent Stop shortcut must not replace its destination.
    ToggleRecording(Option<Target>),
    Notes,
    Recents,
    Restore,
    ShowHud,
    Quit,
    /// Explorer restarted and could not restore the icon. Make the workspace reachable again.
    TrayUnavailable,
}

/// An ephemeral snapshot; never persist it or use it after app restart. Contains no window titles or field contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    window: usize,
    focus: usize,
    thread: u32,
    process: u32,
    birth: u64,
    caret: [i32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    TargetChanged,
    UnsupportedControl,
    InvalidText,
    UnsupportedPlatform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insertion {
    /// The addressed control processed the replace-selection request. This is not a receipt that its application saved the edit.
    Submitted,
    /// Nothing was sent. Keep the original transcript and offer explicit Copy.
    Fallback(Fallback),
    /// Delivery was attempted, but the receiver did not confirm processing. Do not automatically retry.
    Unconfirmed,
}

#[cfg(any(windows, test))]
fn route(
    original: &Target,
    current: Option<&Target>,
    submit: impl FnOnce(&Target) -> Insertion,
) -> Insertion {
    if current != Some(original) {
        return Insertion::Fallback(Fallback::TargetChanged);
    }
    submit(original)
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct Registrations {
    active: Vec<Shortcut>,
    failures: Vec<(Shortcut, String)>,
}

#[cfg(any(windows, test))]
fn register_each(mut register: impl FnMut(Shortcut) -> Result<(), String>) -> Registrations {
    let mut registrations = Registrations::default();
    for shortcut in [Shortcut::Record, Shortcut::Notes, Shortcut::Recents] {
        match register(shortcut) {
            Ok(()) => registrations.active.push(shortcut),
            Err(error) => registrations.failures.push((shortcut, error)),
        }
    }
    registrations
}

#[cfg(any(windows, test))]
impl Registrations {
    fn release(self, unregister: impl FnMut(Shortcut)) {
        self.active.into_iter().for_each(unregister);
    }
}

#[derive(Debug, Default)]
pub struct Availability {
    pub shortcut_failures: Vec<(Shortcut, String)>,
    pub tray_available: bool,
}

#[cfg(not(windows))]
pub struct PlatformActions {
    pub availability: Availability,
}
#[cfg(not(windows))]
impl PlatformActions {
    pub fn start(_: Options, _: Sender<Intent>) -> io::Result<Self> {
        Err(unsupported())
    }
    pub fn stop(self) -> io::Result<()> {
        Err(unsupported())
    }
}
#[cfg(not(windows))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Desktop platform actions are not implemented on this platform",
    )
}
#[cfg(not(windows))]
pub fn capture_target() -> io::Result<Option<Target>> {
    Err(unsupported())
}
#[cfg(not(windows))]
pub fn insert_text(_: &Target, _: &str) -> Insertion {
    Insertion::Fallback(Fallback::UnsupportedPlatform)
}
#[cfg(not(windows))]
pub fn copy_text(_: &str) -> io::Result<()> {
    Err(unsupported())
}

#[cfg(test)]
mod tests;
