//! Desktop intents, clipboard actions, and transcript delivery. Shortcut registration is opt-in.

use std::io;
use std::sync::{Mutex, mpsc::Sender};

mod bindings;
mod pointer;
pub mod reminders;
pub use bindings::{Bindings, Chord};
pub use hud_core::{Ensure as HudEnsure, Presence as HudPresence, ProgressBarStyle, TopMost as HudTopMost};
pub use hud_core::live_modes;
pub use pointer::PointerAnchor;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{
    HudKeyboardFocus, PlatformActions, activate_window, begin_hud_keyboard_control, configure_hud,
    ensure_hud_visible_on_top, hud_picker_anchor, hud_presence, hud_work_area, place_picker,
    pointer_anchor, show_hud,
};
#[cfg(windows)]
use win as native;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::{
    HudAction, HudCaptureState, MacHudPanel, MacHudPresentation, MacHudProgress, PlatformActions,
    activate_window, place_picker, pointer_anchor,
};
#[cfg(target_os = "macos")]
use mac as native;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "mac/hud_controls.rs"]
#[allow(dead_code)] // Some contract items are only called by the AppKit consumer.
mod mac_hud_controls;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", all(windows, test)))]
mod linux_portal;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "mac/unicode.rs"]
mod mac_unicode;
#[cfg(any(target_os = "linux", all(test, windows)))]
#[cfg_attr(all(windows, test), allow(dead_code))]
// Compile the actual X11 queries but run only the in-process routing tests on this host.
mod x11;
#[cfg(target_os = "linux")]
pub use linux::PlatformActions;
#[cfg(target_os = "linux")]
pub use x11::{
    HudKeyboardFocus, activate_window, begin_hud_keyboard_control, configure_hud,
    ensure_hud_visible_on_top, hud_picker_anchor, hud_presence, pointer_anchor, show_hud,
};
#[cfg(target_os = "linux")]
use x11 as native;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod native {
    use super::*;

    pub(super) fn copy_text(_: &str) -> io::Result<()> {
        Err(unsupported())
    }

    pub(super) fn paste_clipboard() -> Insertion {
        Insertion::Fallback(Fallback::UnsupportedPlatform)
    }
}

// Keep other application-owned clipboard commands out of the interval between writing the text and sending Paste. The desktop can still read the clipboard asynchronously.
static CLIPBOARD_WRITER: Mutex<()> = Mutex::new(());

pub fn copy_text(text: &str) -> io::Result<()> {
    let _writer = CLIPBOARD_WRITER.lock().map_err(|_| io::Error::other("Clipboard service stopped"))?;
    native::copy_text(text)
}

pub fn paste_text(text: &str) -> Insertion {
    copy_and_paste(text, native::copy_text, native::paste_clipboard)
}

/// Whether this build has a direct Unicode input adapter. The OS or receiving application may still decline input.
pub const fn supports_direct_text_input() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Submit direct Unicode input to the currently focused application, without using the clipboard or changing focus. Empty text is a no-op. Control characters other than tab and line breaks are rejected before submission. The receiving application decides how to handle the input.
pub fn type_text(text: &str) -> Insertion {
    if text.is_empty() {
        return Insertion::Submitted;
    }

    #[cfg(any(windows, target_os = "macos"))]
    return type_text_with(text, native::type_text);

    // XTEST sends mapped keycodes, not Unicode text. The active input method and grabs can reinterpret those keys even when the entire batch has a mapping.
    #[cfg(not(any(windows, target_os = "macos")))]
    return Insertion::Fallback(Fallback::UnsupportedPlatform);
}

#[cfg(any(windows, target_os = "macos"))]
fn type_text_with(text: &str, submit: impl FnOnce(&str) -> Insertion) -> Insertion {
    // Controls such as U+0008 can edit existing text even when sent as Unicode, not as a physical key. Refuse the whole batch before sending anything.
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Insertion::Fallback(Fallback::InputBlocked);
    }
    // Keep independently requested direct batches from interleaving, including during a partial Windows release or a multievent Quartz submission.
    static TEXT_WRITER: Mutex<()> = Mutex::new(());
    let Ok(_writer) = TEXT_WRITER.lock() else {
        return Insertion::Fallback(Fallback::InputBlocked);
    };
    submit(text)
}

fn copy_and_paste(
    text: &str,
    copy: impl FnOnce(&str) -> io::Result<()>,
    paste: impl FnOnce() -> Insertion,
) -> Insertion {
    let Ok(_writer) = CLIPBOARD_WRITER.lock() else {
        return Insertion::Fallback(Fallback::ClipboardUnavailable);
    };
    if copy(text).is_err() {
        return Insertion::Fallback(Fallback::ClipboardUnavailable);
    }
    paste()
}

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
                    #[cfg(target_os = "macos")]
                    PlatformEvent::KeyboardLayoutChanged => return,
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
    KeyboardControl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    ToggleRecording,
    Notes,
    Recents,
    Restore,
    /// Open the same Settings surface as the in-app control and bring it forward.
    Settings,
    ShowHud,
    KeyboardControl,
    Quit,
    /// Explorer restarted and could not restore the icon. Make the workspace reachable again.
    TrayUnavailable,
}

/// One product-level tray menu. Every desktop builds its native menu from this table so
/// an entry cannot appear on one platform with a different label, order or command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEntry {
    /// Bring the existing workspace forward. This is the dashboard itself.
    Dashboard,
    /// Open the existing Settings surface and bring it to the foreground.
    Settings,
    /// Show the floating controls.
    ShowHud,
    /// Quit through the ordinary confirmation and recovery path.
    Quit,
}

impl TrayEntry {
    /// Top-to-bottom menu order. The dashboard stays first as the destination people use
    /// most often, Settings joins the destinations, the HUD action stays third and Quit
    /// stays last as the destructive escape.
    pub const ALL: [Self; 4] = [Self::Dashboard, Self::Settings, Self::ShowHud, Self::Quit];

    /// Stable native row identifier shared by Win32 menu ids, AppKit item tags and the
    /// Linux D-Bus menu (0 is reserved for its root submenu). Keep a value stable once
    /// published: a click must map back to the entry that was displayed.
    pub const fn id(self) -> u16 {
        match self {
            Self::Dashboard => 1,
            Self::Settings => 2,
            Self::ShowHud => 3,
            Self::Quit => 4,
        }
    }

    /// Recover the entry from a native row identifier. An unknown id is never dispatched.
    pub const fn from_id(id: u16) -> Option<Self> {
        match id {
            1 => Some(Self::Dashboard),
            2 => Some(Self::Settings),
            3 => Some(Self::ShowHud),
            4 => Some(Self::Quit),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Utterlane Dashboard",
            Self::Settings => "Settings",
            Self::ShowHud => "Show HUD",
            Self::Quit => "Quit Utterlane",
        }
    }

    /// The command each displayed row dispatches. A tray row never starts a take and
    /// never changes an active take's delivery target.
    pub const fn intent(self) -> Intent {
        match self {
            Self::Dashboard => Intent::Restore,
            Self::Settings => Intent::Settings,
            Self::ShowHud => Intent::ShowHud,
            Self::Quit => Intent::Quit,
        }
    }
}

/// Outcome of asking the desktop shell to bring an already-open window forward after an
/// explicit user command, such as the tray Settings entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// The platform confirmed that the window is active or has keyboard focus.
    Activated,
    /// The request reached the desktop shell, which decides whether to honour it.
    Requested,
    /// This window has no activation path on this desktop; the shell alone may raise it.
    Unavailable,
}

/// Extended receiver for the contextual history picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformEvent {
    Action(Intent),
    #[cfg(windows)]
    RecordingDiscard { generation: u32, key: u16, at: std::time::Instant },
    #[cfg(windows)]
    RecordingDiscardUnavailable(u32),
    HistoryPicker {
        pointer: Option<PointerAnchor>,
    },
    /// Replaces the failure list after a keyboard-layout change or loss of the native shortcut service.
    ShortcutStatus(Vec<(Shortcut, String)>),
    #[cfg(target_os = "macos")]
    KeyboardLayoutChanged,
    /// The Linux watcher now lists our item and reports a live tray host.
    #[cfg(target_os = "linux")]
    TrayAvailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    UnsupportedPlatform,
    ClipboardUnavailable,
    InputBlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insertion {
    /// The entire input batch was submitted, or there was nothing to send. This is not a receipt from the receiving application.
    Submitted,
    /// Nothing was sent. Keep the original transcript and offer explicit Copy.
    Fallback(Fallback),
    /// Some input may have been sent without confirmation of the entire batch. Do not automatically retry.
    Unconfirmed,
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

#[cfg(not(any(windows, target_os = "linux")))]
fn hud_unavailable() -> io::Error {
    #[cfg(target_os = "macos")]
    let reason = "Interactive nonactivating floating controls require a nonactivating NSPanel created as such; the supplied Iced NSWindow can become key.";
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let reason = "Nonactivating floating controls are unavailable on this desktop.";
    io::Error::new(io::ErrorKind::Unsupported, reason)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn configure_hud(_: &(impl raw_window_handle::HasWindowHandle + ?Sized)) -> io::Result<()> {
    Err(hud_unavailable())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn show_hud(_: &(impl raw_window_handle::HasWindowHandle + ?Sized)) -> io::Result<()> {
    Err(hud_unavailable())
}

/// The owned AppKit panel implements the same operation directly; an Iced window
/// handle has no nonactivating HUD surface on macOS.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn hud_presence(
    _: &(impl raw_window_handle::HasWindowHandle + ?Sized),
) -> io::Result<HudPresence> {
    Err(hud_unavailable())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn ensure_hud_visible_on_top(
    _: &(impl raw_window_handle::HasWindowHandle + ?Sized),
) -> io::Result<HudEnsure> {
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
    pub fn rebind(&mut self, _: Shortcut, _: Option<Chord>) -> io::Result<()> {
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

/// Desktops without a native adapter have no activation call of their own; the window
/// still opens, and the shell alone decides whether to raise it.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn activate_window(
    _: &(impl raw_window_handle::HasWindowHandle + ?Sized),
) -> io::Result<Activation> {
    Ok(Activation::Unavailable)
}
#[cfg(not(windows))]
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "This native desktop action is unavailable on this platform",
    )
}
#[cfg(test)]
mod tests;
#[cfg(any(target_os = "linux", test))]
pub mod gnome_hud;
