//! Desktop intents and destination-bound transcript delivery. Registration is opt-in, and Copy is always a separate user action.

use std::io;
use std::sync::mpsc::Sender;

mod bindings;
mod pointer;
pub mod reminders;
pub use bindings::{Bindings, Chord};
pub use pointer::PointerAnchor;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{
    PlatformActions, capture_target, configure_hud, copy_text, hud_work_area, insert_text,
    place_picker, pointer_anchor, show_hud,
};
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::{HudAction, HudCaptureState, MacHudPanel, PlatformActions, copy_text, place_picker, pointer_anchor};
#[cfg(all(test, not(target_os = "macos")))]
#[path = "mac/hud_controls.rs"]
mod mac_hud_controls;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", all(windows, test)))]
mod linux_portal;
#[cfg(any(target_os = "linux", all(test, windows)))]
#[cfg_attr(all(windows, test), allow(dead_code))]
// Compile the actual X11 queries but run only the in-process routing tests on this host.
mod x11;
#[cfg(target_os = "linux")]
pub use linux::PlatformActions;
#[cfg(target_os = "linux")]
pub use x11::{copy_text, pointer_anchor};

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[derive(Clone)]
enum EventSink {
    Legacy(Sender<Intent>),
    Contextual(Sender<PlatformEvent>),
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl EventSink {
    fn send(&self, event: PlatformEvent) {
        match self {
            Self::Legacy(sender) => {
                let _ = sender.send(match event {
                    PlatformEvent::Action(intent) => intent,
                    PlatformEvent::HistoryPicker { .. } => Intent::Recents,
                    PlatformEvent::ShortcutStatus(_) => return,
                    #[cfg(windows)]
                    PlatformEvent::RecordingDiscard { .. } | PlatformEvent::RecordingDiscardUnavailable(_) => return,
                    #[cfg(target_os = "linux")]
                    PlatformEvent::TrayAvailable => return,
                });
            }
            Self::Contextual(sender) => {
                let _ = sender.send(event);
            }
        }
    }
}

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

/// Extended receiver for the contextual history picker. The original focus ticket is never reconstructed from the foreground window after the picker opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformEvent {
    Action(Intent),
    #[cfg(windows)]
    RecordingDiscard { generation: u32, key: u16, at: std::time::Instant },
    #[cfg(windows)]
    RecordingDiscardUnavailable(u32),
    HistoryPicker {
        target: Option<Target>,
        pointer: Option<PointerAnchor>,
    },
    /// Replaces the failure list after a keyboard-layout change or loss of the native shortcut service.
    ShortcutStatus(Vec<(Shortcut, String)>),
    /// The Linux watcher now lists our item and reports a live tray host.
    #[cfg(target_os = "linux")]
    TrayAvailable,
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
    selection: u32,
    /// Automatic native delivery also fails closed on observed intervening focus or value events.
    change_epoch: Option<u64>,
    text_length: Option<usize>,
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

#[derive(Debug, Default)]
pub struct Availability {
    pub shortcut_failures: Vec<(Shortcut, String)>,
    pub tray_available: bool,
}

/// No trustworthy usable rectangle is available for this window. Let the native toolkit place it instead of assuming a primary display at (0, 0).
#[cfg(not(windows))]
pub fn hud_work_area(
    _: &(impl raw_window_handle::HasWindowHandle + ?Sized),
) -> io::Result<[f32; 4]> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "The HUD monitor's usable work area is unavailable",
    ))
}

#[cfg(not(windows))]
fn hud_unavailable() -> io::Error {
    #[cfg(target_os = "macos")]
    let reason = "Interactive nonactivating floating controls require a nonactivating NSPanel created as such; the supplied Iced NSWindow can become key.";
    #[cfg(target_os = "linux")]
    let reason = "This Iced window has no verified nonactivating surface. An X11 override-redirect window bypasses window management but cannot preserve keyboard delivery under PointerRoot focus; Wayland requires compositor support.";
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let reason = "Nonactivating floating controls are unavailable on this desktop.";
    io::Error::new(io::ErrorKind::Unsupported, reason)
}

#[cfg(not(windows))]
pub fn configure_hud(_: &(impl raw_window_handle::HasWindowHandle + ?Sized)) -> io::Result<()> {
    Err(hud_unavailable())
}

#[cfg(not(windows))]
pub fn show_hud(_: &(impl raw_window_handle::HasWindowHandle + ?Sized)) -> io::Result<()> {
    Err(hud_unavailable())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub struct PlatformActions {
    pub availability: Availability,
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl PlatformActions {
    pub fn start(_: Options, _: Sender<Intent>) -> io::Result<Self> {
        Err(unsupported())
    }
    pub fn stop(self) -> io::Result<()> {
        Err(unsupported())
    }
    pub fn start_with_bindings(
        _: Options,
        _: Bindings,
        _: Sender<PlatformEvent>,
    ) -> io::Result<Self> {
        Err(unsupported())
    }
    pub fn rebind(&mut self, _: Shortcut, _: Chord) -> io::Result<()> {
        Err(unsupported())
    }
}
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn pointer_anchor() -> io::Result<PointerAnchor> {
    Err(unsupported())
}

/// A desktop may provide pointer geometry independently of safe native placement; leave the toolkit responsible for its normal fallback position.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn place_picker(
    _: &(impl raw_window_handle::HasWindowHandle + ?Sized),
    _: PointerAnchor,
    _: u32,
    _: u32,
) -> io::Result<()> {
    Err(unsupported())
}
#[cfg(not(windows))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "This native desktop action is unavailable on this platform",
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
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn copy_text(_: &str) -> io::Result<()> {
    Err(unsupported())
}

#[cfg(test)]
mod tests;
