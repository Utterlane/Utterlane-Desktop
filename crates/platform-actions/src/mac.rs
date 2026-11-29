use super::*;
use arboard::SetExtApple;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, sel,
};
use objc2_app_kit::{
    NSApplication, NSEvent, NSMenu, NSMenuItem, NSScreen, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSObject, NSString, ns_string};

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
            let intent = match sender.tag() {
                1 => Intent::Restore,
                2 => Intent::ShowHud,
                3 => Intent::Quit,
                _ => return,
            };
            self.ivars().send(PlatformEvent::Action(intent));
        }
    }
);

struct Tray {
    item: Retained<NSStatusItem>,
    // The action target on NSMenuItem is weak. Retain it until the item has been removed from the system status bar.
    _target: Retained<MenuTarget>,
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
        for (tag, title) in [(1, "Restore Utterlane"), (2, "Show HUD"), (3, "Quit")] {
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

pub struct PlatformActions {
    pub availability: Availability,
    _tray: Option<Tray>,
}

impl PlatformActions {
    pub fn start(options: Options, sender: Sender<Intent>) -> io::Result<Self> {
        Self::launch(options, EventSink::Legacy(sender))
    }
    pub fn start_with_bindings(
        options: Options,
        _: Bindings,
        sender: Sender<PlatformEvent>,
    ) -> io::Result<Self> {
        Self::launch(options, EventSink::Contextual(sender))
    }
    fn launch(options: Options, sender: EventSink) -> io::Result<Self> {
        let tray = if options.tray {
            Some(Tray::install(sender)?)
        } else {
            None
        };
        let shortcut_failures = if options.shortcuts {
            Shortcut::ALL
                .map(|s| {
                    (
                        s,
                        "Global shortcut registration unavailable on macOS".to_owned(),
                    )
                })
                .to_vec()
        } else {
            Vec::new()
        };
        Ok(Self {
            availability: Availability {
                shortcut_failures,
                tray_available: tray.is_some(),
            },
            _tray: tray,
        })
    }
    pub fn stop(self) -> io::Result<()> {
        Ok(())
    }
    pub fn rebind(&mut self, _: Shortcut, _: Chord) -> io::Result<()> {
        Err(unsupported())
    }
}

/// Uses AppKit on the main thread. Match Winit's desktop pixel representation: flip the vertical axis around the primary display, then scale by the pointer display's backing factor.
pub fn pointer_anchor() -> io::Result<PointerAnchor> {
    let screens = NSScreen::screens(main_thread()?);
    let primary = screens
        .firstObject()
        .ok_or_else(|| io::Error::other("No displays available"))?;
    let primary_top = primary.frame().origin.y + primary.frame().size.height;
    let p = NSEvent::mouseLocation();
    for screen in screens.iter() {
        let frame = screen.frame();
        if p.x < frame.origin.x
            || p.x >= frame.origin.x + frame.size.width
            || p.y < frame.origin.y
            || p.y >= frame.origin.y + frame.size.height
        {
            continue;
        }
        let area = screen.visibleFrame();
        let scale = screen.backingScaleFactor();
        return Ok(PointerAnchor {
            x: (p.x * scale).floor() as i32,
            y: ((primary_top - p.y) * scale).floor() as i32,
            left: (area.origin.x * scale).ceil() as i32,
            top: ((primary_top - area.origin.y - area.size.height) * scale).ceil() as i32,
            right: ((area.origin.x + area.size.width) * scale).floor() as i32,
            bottom: ((primary_top - area.origin.y) * scale).floor() as i32,
        });
    }
    Err(io::Error::other("Pointer monitor unavailable"))
}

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
        .exclude_from_history()
        .text(text)
        .map_err(io::Error::other)
}
