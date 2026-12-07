use super::*;
use arboard::SetExtApple;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, sel,
};
use objc2_app_kit::{
    NSApplication, NSEvent, NSMenu, NSMenuItem, NSScreen, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength, NSView, NSWindow,
};
use objc2_foundation::{NSArray, NSObject, NSPoint, NSRect, NSSize, NSString, ns_string};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::c_void;

mod hud_controls;
mod hotkeys;
mod panel;
mod unicode;
pub use hud_controls::{HudAction, HudCaptureState};
pub use panel::{MacHudPanel, MacHudPresentation, MacHudProgress};

fn main_thread() -> io::Result<MainThreadMarker> {
    MainThreadMarker::new()
        .ok_or_else(|| io::Error::other("AppKit requires the running application's main thread"))
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "UtterlanePlatformMenuTarget"]
    #[thread_kind = MainThreadOnly]
    #[ivars = EventSink]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(utterlaneMenuCommand:))]
        fn invoke(&self, sender: &NSMenuItem) {
            // Unknown or stale tags are ignored: a row must map back to the entry that
            // was actually displayed, and the shared table is that only source.
            let Some(entry) = u16::try_from(sender.tag())
                .ok()
                .and_then(TrayEntry::from_id)
            else {
                return;
            };
            self.ivars().send(PlatformEvent::Action(entry.intent()));
        }
    }
);

struct Tray {
    item: Retained<NSStatusItem>,
    // The action target on NSMenuItem is weak. Retain it until the item has been removed from the system status bar.
    _target: Retained<MenuTarget>,
}

/// The native menu-bar rows in top-to-bottom order. Building them from `TrayEntry` keeps
/// the AppKit labels and tags identical to the other desktop menus.
fn menu_entries() -> impl Iterator<Item = (isize, &'static str)> {
    TrayEntry::ALL
        .into_iter()
        // AppKit tags are NSInteger. The shared ids are small positive row numbers.
        .map(|entry| (entry.id() as isize, entry.label()))
}

impl Tray {
    fn install(sender: EventSink) -> io::Result<Self> {
        let mtm = main_thread()?;
        if !NSApplication::sharedApplication(mtm).isRunning() {
            return Err(io::Error::other(
                "Start the menu bar item after AppKit's event loop has started",
            ));
        }
        let allocated = mtm.alloc::<MenuTarget>().set_ivars(sender);
        let target: Retained<MenuTarget> = unsafe { msg_send![super(allocated), init] };
        let menu = NSMenu::new(mtm);
        for (tag, title) in menu_entries() {
            // The action is defined above with exactly one NSMenuItem sender. The retained target and menu outlive these entries.
            let entry = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(title),
                    Some(sel!(utterlaneMenuCommand:)),
                    ns_string!(""),
                )
            };
            entry.setTag(tag);
            unsafe { entry.setTarget(Some(&target)) };
            menu.addItem(&entry);
        }
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        let tray = Self {
            item,
            _target: target,
        };
        let button = tray
            .item
            .button(mtm)
            .ok_or_else(|| io::Error::other("Menu bar button unavailable"))?;
        button.setTitle(ns_string!("Utterlane"));
        tray.item.setMenu(Some(&menu));
        if tray.item.statusBar().is_none() || !tray.item.isVisible() {
            return Err(io::Error::other("The menu bar item is not visible"));
        }
        Ok(tray)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

/// Recover the AppKit window that owns a supplied raw handle.
fn appkit_window(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<Retained<NSWindow>> {
    let handle = window.window_handle().map_err(io::Error::other)?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an AppKit view",
        ));
    };
    // The view outlives the activation call; `window()` only borrows it.
    let view = unsafe { &*(handle.ns_view.as_ptr() as *const NSView) };
    view.window()
        .ok_or_else(|| io::Error::other("The AppKit view has no window"))
}

/// Bring one of our own windows forward after an explicit user command: activate the
/// application, restore it from the Dock, make it the key window and order it to the
/// front. AppKit requires the main thread, so callers run this from the event loop.
pub fn activate_window(window: &(impl HasWindowHandle + ?Sized)) -> io::Result<Activation> {
    let mtm = main_thread()?;
    let window = appkit_window(window)?;
    if window.isMiniaturized() {
        window.deminiaturize(None);
    }
    // `activate()` is macOS 14 and later; the ignoring-other-apps call is the only way to
    // request activation on every supported macOS version. It is a request: the Dock and
    // the user's focus still win.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    window.makeKeyAndOrderFront(None);
    if window.isKeyWindow() {
        Ok(Activation::Activated)
    } else {
        Ok(Activation::Requested)
    }
}

pub struct PlatformActions {
    pub availability: Availability,
    _tray: Option<Tray>,
    shortcuts: Option<hotkeys::Hotkeys>,
    _keyboard_layout: hotkeys::KeyboardLayout,
}

impl PlatformActions {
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
        let tray = if options.tray {
            Tray::install(sender.clone()).ok()
        } else {
            None
        };
        let mut shortcut_failures = Vec::new();
        let mut shortcuts = None;
        let keyboard_layout = hotkeys::KeyboardLayout::observe(sender.clone())?;
        if options.shortcuts {
            match hotkeys::Hotkeys::install(bindings, sender) {
                Ok(mut hotkeys) => {
                    for shortcut in Shortcut::ALL {
                        if let Err(error) = hotkeys.rebind(shortcut, bindings.get(shortcut)) {
                            shortcut_failures.push((shortcut, error.to_string()));
                        }
                    }
                    shortcuts = Some(hotkeys);
                }
                Err(error) => shortcut_failures.extend(Shortcut::ALL.map(|s| (s, error.to_string()))),
            }
        }
        Ok(Self {
            availability: Availability {
                shortcut_failures,
                tray_available: tray.is_some(),
            },
            _tray: tray,
            shortcuts,
            _keyboard_layout: keyboard_layout,
        })
    }
    pub fn stop(self) -> io::Result<()> {
        Ok(())
    }
    pub fn rebind(&mut self, shortcut: Shortcut, chord: Option<Chord>) -> io::Result<()> {
        self.shortcuts.as_mut().ok_or_else(unsupported)?.rebind(shortcut, chord)?;
        self.availability.shortcut_failures.retain(|(failed, _)| *failed != shortcut);
        Ok(())
    }

    pub fn refresh_keyboard_layout(&mut self) -> Option<Vec<(Shortcut, String)>> {
        self.availability.shortcut_failures = self.shortcuts.as_mut()?.refresh_layout();
        Some(self.availability.shortcut_failures.clone())
    }
}

fn displays() -> io::Result<(Retained<NSArray<NSScreen>>, f64)> {
    let screens = NSScreen::screens(main_thread()?);
    let primary = screens
        .firstObject()
        .ok_or_else(|| io::Error::other("No displays available"))?;
    let primary_top = primary.frame().origin.y + primary.frame().size.height;
    Ok((screens, primary_top))
}

fn work_area(screen: &NSScreen, primary_top: f64) -> [i32; 4] {
    let area = screen.visibleFrame();
    let scale = screen.backingScaleFactor();
    [
        (area.origin.x * scale).ceil() as i32,
        ((primary_top - area.origin.y - area.size.height) * scale).ceil() as i32,
        ((area.origin.x + area.size.width) * scale).floor() as i32,
        ((primary_top - area.origin.y) * scale).floor() as i32,
    ]
}

fn screen_at(screens: &NSArray<NSScreen>, p: NSPoint) -> Option<Retained<NSScreen>> {
    screens.iter().find(|screen| {
        let frame = screen.frame();
        hud_controls::contains_pointer(
            [
                frame.origin.x,
                frame.origin.y,
                frame.size.width,
                frame.size.height,
            ],
            p.x,
            p.y,
        )
    })
}

/// Uses AppKit on the main thread. Match Winit's desktop pixel representation: flip the vertical axis around the primary display, then scale by the pointer display's backing factor.
pub fn pointer_anchor() -> io::Result<PointerAnchor> {
    let (screens, primary_top) = displays()?;
    let p = NSEvent::mouseLocation();
    let screen =
        screen_at(&screens, p).ok_or_else(|| io::Error::other("Pointer monitor unavailable"))?;
    Ok(anchor_for(&screen, primary_top, p))
}

fn anchor_for(screen: &NSScreen, primary_top: f64, p: NSPoint) -> PointerAnchor {
    let [left, top, right, bottom] = work_area(screen, primary_top);
    let scale = screen.backingScaleFactor();
    PointerAnchor {
        x: (p.x * scale).floor() as i32,
        y: ((primary_top - p.y) * scale).floor() as i32,
        left,
        top,
        right,
        bottom,
    }
}

/// Position the window containing this Iced view. Setting a frame does not order the window forward or make it key.
pub fn place_picker(
    window: &(impl HasWindowHandle + ?Sized),
    anchor: PointerAnchor,
    width: u32,
    height: u32,
) -> io::Result<()> {
    let (screens, primary_top) = displays()?;
    let bounds = [anchor.left, anchor.top, anchor.right, anchor.bottom];
    let mut matches = screens
        .iter()
        .filter(|screen| work_area(screen, primary_top) == bounds);
    let screen = matches
        .next()
        .ok_or_else(|| io::Error::other("Pointer display work area changed"))?;
    if matches.next().is_some() {
        return Err(io::Error::other("Pointer display is ambiguous"));
    }
    let (x, y, w, h) = anchor
        .appkit_frame(screen.backingScaleFactor(), primary_top, width, height)
        .ok_or_else(|| io::Error::other("Invalid popup dimensions"))?;
    let handle = window.window_handle().map_err(io::Error::other)?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return Err(io::Error::other("Expected an AppKit window"));
    };
    // The borrowed WindowHandle guarantees that ns_view remains a live NSView. displays() verified the main thread before any AppKit access.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let window = view
        .window()
        .ok_or_else(|| io::Error::other("The popup view is not attached to a window"))?;
    let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    window.setFrame_display(frame, true);
    let actual = window.frame();
    if actual != frame {
        return Err(io::Error::other("AppKit constrained the popup frame"));
    }
    Ok(())
}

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
        .exclude_from_history()
        .text(text)
        .map_err(io::Error::other)
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventKeyboardSetUnicodeString(event: *mut c_void, length: usize, units: *const u16);
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

pub(super) fn paste_clipboard() -> Insertion {
    const COMMAND: u64 = 1 << 20;
    if unsafe { CGPreflightPostEventAccess() }
        && let Some(key_v) = hotkeys::paste_key()
        && post_key_pair(key_v, COMMAND, None)
    {
        Insertion::Submitted
    } else {
        Insertion::Fallback(Fallback::InputBlocked)
    }
}

pub(super) fn type_text(text: &str) -> Insertion {
    // Quartz's permission check does not prompt, and posting to the HID tap leaves focus routing to the OS. CGEventPost does not return a delivery receipt.
    unicode::post_utf16_chunks(text, |units| {
        (unsafe { CGPreflightPostEventAccess() }) && post_key_pair(0, 0, Some(units))
    })
}

fn post_key_pair(key: u16, flags: u64, unicode: Option<&[u16]>) -> bool {
    const HID_TAP: u32 = 0;
    unsafe {
        let down = CGEventCreateKeyboardEvent(std::ptr::null(), key, true);
        if down.is_null() {
            return false;
        }
        let up = CGEventCreateKeyboardEvent(std::ptr::null(), key, false);
        if up.is_null() {
            CFRelease(down);
            return false;
        }
        for event in [down, up] {
            CGEventSetFlags(event, flags);
            if let Some(units) = unicode {
                CGEventKeyboardSetUnicodeString(event, units.len(), units.as_ptr());
            }
            CGEventPost(HID_TAP, event);
            CFRelease(event);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_bar_rows_follow_the_shared_tray_table() {
        let rows: Vec<_> = menu_entries().collect();
        assert_eq!(
            rows,
            vec![
                (1, "Utterlane Dashboard"),
                (2, "Settings"),
                (3, "Show HUD"),
                (4, "Quit Utterlane"),
            ]
        );
        // A tag that no longer exists must not dispatch an unrelated command.
        assert_eq!(TrayEntry::from_id(9), None);
        assert_eq!(TrayEntry::from_id(1).map(TrayEntry::intent), Some(Intent::Restore));
        assert_eq!(TrayEntry::from_id(2).map(TrayEntry::intent), Some(Intent::Settings));
    }
}
