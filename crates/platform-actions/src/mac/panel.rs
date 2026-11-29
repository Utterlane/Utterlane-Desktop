//! A main-thread-owned AppKit surface. Its controls belong to this panel from creation; Winit's content view, delegate, window ID and keyboard handling stay with Winit.

use super::{
    HudAction, HudCaptureState,
    hud_controls::{GAP, PanelLayout},
    main_thread,
};
use objc2::{
    ClassType, DefinedClass, MainThreadOnly, define_class, extern_class, msg_send, rc::Retained,
    sel,
};
use objc2_app_kit::{
    NSApplication, NSButton, NSControl, NSEvent, NSFloatingWindowLevel, NSResponder, NSScreen,
    NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString, ns_string};
use std::{io, sync::mpsc::Sender};

// The pinned objc2-app-kit binding declares this superclass chain in generated/NSPanel.rs, but the independent platform crate does not enable its NSPanel feature.
extern_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    struct NSPanel;
);

// Same declaration as generated/NSTextField.rs. labelWithString: creates a non-editable, non-selectable text label in the system font.
extern_class!(
    #[unsafe(super(NSControl, NSView, NSResponder, NSObject))]
    struct NSTextField;
);

define_class!(
    #[unsafe(super(NSPanel))]
    #[name = "UtterlaneNonactivatingHudPanel"]
    struct HudWindow;

    impl HudWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { false }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool { false }
    }
);

const BUTTONS: [(HudAction, &str); 6] = [
    (HudAction::Record, "Record"),
    (HudAction::Stop, "Stop"),
    (HudAction::Recents, "Recents"),
    (HudAction::Settings, "Settings"),
    (HudAction::Restore, "Show workspace"),
    (HudAction::Hide, "Hide"),
];

define_class!(
    #[unsafe(super(NSButton))]
    #[name = "UtterlaneNonactivatingHudButton"]
    struct HudButton;

    impl HudButton {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(needsPanelToBecomeKey))]
        fn needs_panel_to_become_key(&self) -> bool { false }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool { false }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "UtterlaneHudButtonTarget"]
    #[thread_kind = MainThreadOnly]
    #[ivars = Sender<HudAction>]
    struct ButtonTarget;

    impl ButtonTarget {
        #[unsafe(method(utterlaneHudPress:))]
        fn press(&self, sender: &NSButton) {
            let Ok(index) = usize::try_from(sender.tag()) else { return };
            let Some(&(action, _)) = BUTTONS.get(index) else { return };
            if !sender.isEnabled() {
                return;
            }
            if action == HudAction::Hide {
                if let Some(panel) = sender.window() {
                    panel.orderOut(None);
                }
            }
            let _ = self.ivars().send(action);
        }
    }
);

/// The workspace owns one panel, drains its actions, and supplies authoritative capture state. An explicit Restore action can focus the workspace; the panel itself never requests keyboard focus.
pub struct MacHudPanel {
    window: Retained<HudWindow>,
    buttons: Vec<Retained<HudButton>>,
    status: Retained<NSTextField>,
    // AppKit controls do not retain their action target.
    _target: Retained<ButtonTarget>,
    positioned: bool,
}

impl MacHudPanel {
    /// Allocate hidden. No input hooks, application activation, clipboard or recording operation occurs during construction.
    pub fn new(actions: Sender<HudAction>) -> io::Result<Self> {
        let mtm = main_thread()?;
        if !NSApplication::sharedApplication(mtm).isRunning() {
            return Err(io::Error::other(
                "Create the HUD after the AppKit event loop starts",
            ));
        }

        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(1.0, 1.0));
        // Public NSWindow initializer inherited by NSPanel. NSBackingStoreBuffered is NSUInteger(2) in generated/NSGraphics.rs. Set NonactivatingPanel at creation, never by changing a live window's style or class.
        let window: Retained<HudWindow> = unsafe {
            msg_send![super(mtm.alloc::<HudWindow>().set_ivars(())), initWithContentRect: frame,
                styleMask: NSWindowStyleMask::NonactivatingPanel, backing: 2usize, defer: false]
        };
        // Rust owns the +1 reference; close must not release it independently.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setLevel(NSFloatingWindowLevel);
        window.setHidesOnDeactivate(false);
        window.setMovableByWindowBackground(true);
        window.setIgnoresMouseEvents(false);
        window.setTitle(&NSString::from_str("Utterlane floating controls"));
        let content = window
            .contentView()
            .ok_or_else(|| io::Error::other("HUD content view unavailable"))?;
        let target: Retained<ButtonTarget> =
            unsafe { msg_send![super(mtm.alloc::<ButtonTarget>().set_ivars(actions)), init] };
        let mut buttons = Vec::with_capacity(BUTTONS.len());
        for (index, &(action, title)) in BUTTONS.iter().enumerate() {
            // Only these NSButtons address the selector; ButtonTarget remains alive through window close.
            let button: Retained<HudButton> = unsafe {
                msg_send![super(mtm.alloc::<HudButton>().set_ivars(())), initWithFrame: NSRect::ZERO]
            };
            button.setTitle(&NSString::from_str(title));
            button.setRefusesFirstResponder(true);
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(utterlaneHudPress:)));
            }
            button.setTag(index as isize);
            button.setEnabled(HudCaptureState::Unavailable.allows(action));
            button.sizeToFit();
            content.addSubview(&button);
            buttons.push(button);
        }
        let status: Retained<NSTextField> =
            unsafe { msg_send![NSTextField::class(), labelWithString: ns_string!("Utterlane")] };
        status.sizeToFit();
        content.addSubview(&status);
        Ok(Self {
            window,
            buttons,
            status,
            _target: target,
            positioned: false,
        })
    }

    pub fn set_capture_state(&self, state: HudCaptureState) {
        for (button, &(action, _)) in self.buttons.iter().zip(&BUTTONS) {
            button.setEnabled(state.allows(action));
        }
    }

    /// Present only actual status or a bounded caption supplied by the workspace. Updates neither order nor reposition the panel.
    pub fn set_status(&self, text: &str) {
        self.status.setStringValue(&NSString::from_str(text));
    }

    /// Show on the pointer's display at first use; preserve a user's drag on subsequent shows. Work in AppKit points throughout, including on mixed-scale displays.
    pub fn show(&mut self, state: HudCaptureState) -> io::Result<()> {
        let point = NSEvent::mouseLocation();
        let mtm = main_thread()?;
        let screen = self
            .positioned
            .then(|| self.window.screen())
            .flatten()
            .or_else(|| super::screen_at(&NSScreen::screens(mtm), point))
            .ok_or_else(|| io::Error::other("Cannot locate a display for the floating controls"))?;
        let area = screen.visibleFrame();
        let old = self.window.frame();
        let top_left = if self.positioned {
            [old.origin.x, old.origin.y + old.size.height]
        } else {
            [point.x, point.y]
        };
        let sizes = self.buttons.iter().map(|button| {
            let size = button.frame().size;
            [size.width, size.height]
        });
        let status_height = self.status.frame().size.height;
        let layout = PanelLayout::fit(
            [
                area.origin.x,
                area.origin.y,
                area.size.width,
                area.size.height,
            ],
            top_left,
            sizes,
            status_height,
        )
        .ok_or_else(|| {
            io::Error::other("The display work area cannot fit the floating controls")
        })?;
        let [x, y, width, height] = layout.frame;
        self.window.setFrame_display(
            NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)),
            false,
        );
        for (button, [x, y]) in self.buttons.iter().zip(layout.buttons) {
            button.setFrameOrigin(NSPoint::new(x, y));
        }
        self.status.setFrame(NSRect::new(
            NSPoint::new(GAP, GAP),
            NSSize::new(width - 2.0 * GAP, status_height),
        ));
        self.set_capture_state(state);
        if !self
            .window
            .styleMask()
            .contains(NSWindowStyleMask::NonactivatingPanel)
            || self.window.canBecomeKeyWindow()
            || self.window.canBecomeMainWindow()
            || self.window.ignoresMouseEvents()
        {
            self.hide();
            return Err(io::Error::other(
                "The HUD cannot accept clicks while preserving keyboard focus",
            ));
        }
        self.window.orderFrontRegardless();
        if !self.window.isVisible() || self.window.isKeyWindow() || self.window.isMainWindow() {
            self.hide();
            return Err(io::Error::other(
                "AppKit did not show the HUD without keyboard focus",
            ));
        }
        self.positioned = true;
        Ok(())
    }

    /// Dismiss presentation only. Never send Stop, Quit, or a workspace activation request on hide or drop.
    pub fn hide(&self) {
        self.window.orderOut(None);
    }
}

impl Drop for MacHudPanel {
    fn drop(&mut self) {
        self.window.close();
    }
}
