//! A main-thread-owned AppKit surface. Its controls belong to this panel from creation; Winit's content view, delegate, window ID and keyboard handling stay with Winit.

use super::{
    HudAction, HudCaptureState,
    hud_controls::{GAP, PanelLayout},
    main_thread,
};
use objc2::{
    DefinedClass, MainThreadOnly, define_class, extern_class, msg_send, rc::Retained,
    sel,
};
use objc2_app_kit::{
    NSApplication, NSButton, NSColor, NSEvent, NSFloatingWindowLevel, NSFont, NSMenu, NSMenuItem,
    NSResponder, NSScreen, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSString, ns_string};
use std::{cell::Cell, io, sync::mpsc::Sender};

mod progress;

// The pinned objc2-app-kit binding declares this superclass chain in generated/NSPanel.rs, but the independent platform crate does not enable its NSPanel feature.
extern_class!(
    #[unsafe(super(NSWindow, NSResponder, NSObject))]
    struct NSPanel;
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
    #[unsafe(super(HudButton))]
    #[name = "UtterlaneHudMoveGrip"]
    struct HudGrip;

    impl HudGrip {
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if let Some(window) = self.window() {
                window.performWindowDragWithEvent(event);
            }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            if let Some(menu) = self.menu() {
                NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self);
            }
        }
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

        #[unsafe(method(utterlaneHudStepScale:))]
        fn step_scale(&self, sender: &NSMenuItem) {
            if sender.isEnabled() {
                let _ = self.ivars().send(HudAction::StepScale(sender.tag() > 0));
            }
        }
    }
);

/// The workspace owns one panel, drains its actions, and supplies authoritative capture state. An explicit Restore action can focus the workspace; the panel itself never requests keyboard focus.
pub struct MacHudPanel {
    window: Retained<HudWindow>,
    content: Retained<NSView>,
    grip: Retained<HudGrip>,
    buttons: Vec<Retained<HudButton>>,
    scale_items: [Retained<NSMenuItem>; 2],
    status: Retained<NSTextField>,
    speaker: Retained<NSTextField>,
    elapsed: Retained<NSTextField>,
    progress: progress::Progress,
    laid_out_progress: Cell<bool>,
    laid_out_elapsed: Cell<bool>,
    laid_out_speaker: Cell<bool>,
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
        let window_content = window
            .contentView()
            .ok_or_else(|| io::Error::other("HUD content view unavailable"))?;
        let content = NSView::initWithFrame(mtm.alloc(), NSRect::ZERO);
        window_content.addSubview(&content);
        let target: Retained<ButtonTarget> =
            unsafe { msg_send![super(mtm.alloc::<ButtonTarget>().set_ivars(actions)), init] };
        let grip: Retained<HudGrip> = unsafe {
            msg_send![super(mtm.alloc::<HudGrip>().set_ivars(())), initWithFrame: NSRect::ZERO]
        };
        grip.setTitle(ns_string!("⠿"));
        grip.setToolTip(Some(ns_string!("Drag to move; right-click for size")));
        grip.setRefusesFirstResponder(true);
        grip.sizeToFit();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let scale_items = [(true, "+ font size"), (false, "- font size")].map(|(up, label)| {
            // AppKit invokes the retained target above with this menu item as its sole argument.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(), &NSString::from_str(label), Some(sel!(utterlaneHudStepScale:)),
                    ns_string!(""),
                )
            };
            item.setTag(isize::from(up));
            unsafe { item.setTarget(Some(&target)) };
            menu.addItem(&item);
            item
        });
        unsafe { grip.setMenu(Some(&menu)) };
        content.addSubview(&grip);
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
        let status = NSTextField::labelWithString(ns_string!("Utterlane"), mtm);
        status.sizeToFit();
        content.addSubview(&status);
        let speaker = NSTextField::labelWithString(ns_string!("Speaker"), mtm);
        speaker.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        speaker.setTextColor(Some(&NSColor::secondaryLabelColor()));
        speaker.sizeToFit();
        speaker.setHidden(true);
        content.addSubview(&speaker);
        let elapsed = NSTextField::labelWithString(ns_string!("23h 59min"), mtm);
        elapsed.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        elapsed.setTextColor(Some(&NSColor::secondaryLabelColor()));
        elapsed.sizeToFit();
        elapsed.setHidden(true);
        content.addSubview(&elapsed);
        let progress = progress::Progress::new(mtm, &content);
        Ok(Self {
            window,
            content,
            grip,
            buttons,
            scale_items,
            status,
            speaker,
            elapsed,
            progress,
            laid_out_progress: Cell::new(false),
            laid_out_elapsed: Cell::new(false),
            laid_out_speaker: Cell::new(false),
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

    pub fn set_speaker_caption(&self, text: Option<&str>, scale: f64) -> io::Result<()> {
        if let Some(text) = text {
            self.speaker.setStringValue(&NSString::from_str(text));
        }
        self.speaker.setHidden(text.is_none());
        if self.laid_out_speaker.get() != text.is_some() && self.window.isVisible() {
            self.resize(scale)?;
        }
        Ok(())
    }

    pub fn set_recording_elapsed(&self, text: Option<&str>, scale: f64) -> io::Result<()> {
        if let Some(text) = text {
            self.elapsed.setStringValue(&NSString::from_str(text));
        }
        self.elapsed.setHidden(text.is_none());
        if self.laid_out_elapsed.get() != text.is_some() && self.window.isVisible() {
            self.resize(scale)?;
        }
        Ok(())
    }

    pub fn set_transcription(
        &self,
        fraction: Option<f64>,
        labels: Option<(&str, &str)>,
        dark: bool,
        scale: f64,
    ) -> io::Result<()> {
        self.progress.set(fraction, labels, dark);
        if self.laid_out_progress.get() != labels.is_some() && self.window.isVisible() {
            self.resize(scale)?;
        }
        Ok(())
    }

    pub fn set_scale_actions(&self, up: bool, down: bool) {
        self.scale_items[0].setEnabled(up);
        self.scale_items[1].setEnabled(down);
    }

    /// Show on the pointer's display at first use; preserve a user's drag on subsequent shows. Work in AppKit points throughout, including on mixed-scale displays.
    pub fn show(&mut self, state: HudCaptureState, scale: f64) -> io::Result<()> {
        self.resize(scale)?;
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
        self.progress.refresh_animation();
        Ok(())
    }

    pub fn resize(&self, scale: f64) -> io::Result<()> {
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
        let controls = std::iter::once(&**self.grip).chain(self.buttons.iter().map(|button| &**button));
        let mut sizes: Vec<_> = controls.clone().map(|button| {
            let size = button.frame().size;
            [size.width, size.height]
        }).collect();
        // The fixed-width label follows Stop without moving the controls on each tick.
        const AFTER_STOP: usize = 3;
        if !self.elapsed.isHidden() {
            sizes.insert(AFTER_STOP, [74., self.elapsed.frame().size.height]);
        }
        let status_height = self.status.frame().size.height;
        let speaker_height = if self.speaker.isHidden() { 0. } else { self.speaker.frame().size.height + GAP };
        let progress_height = if self.progress.visible() { progress::HEIGHT + GAP } else { 0. };
        let (mut layout, scale) = PanelLayout::scaled(
            [
                area.origin.x,
                area.origin.y,
                area.size.width,
                area.size.height,
            ],
            top_left,
            &sizes,
            status_height + progress_height + speaker_height,
            scale,
        )
        .ok_or_else(|| {
            io::Error::other("The display work area cannot fit the floating controls")
        })?;
        let [x, y, width, height] = layout.frame;
        let size = NSSize::new(width, height);
        self.window.setFrame_display(NSRect::new(NSPoint::new(x, y), size), false);
        self.content.setFrameSize(size);
        self.content.setBoundsSize(NSSize::new(width / scale, height / scale));
        if !self.elapsed.isHidden() {
            let [x, y] = layout.buttons.remove(AFTER_STOP);
            let [width, height] = sizes[AFTER_STOP];
            self.elapsed.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)));
        }
        for (button, [x, y]) in controls.zip(layout.buttons) {
            button.setFrameOrigin(NSPoint::new(x, y));
        }
        self.status.setFrame(NSRect::new(
            NSPoint::new(GAP, GAP + speaker_height),
            NSSize::new(width / scale - 2.0 * GAP, status_height),
        ));
        if speaker_height > 0. {
            self.speaker.setFrame(NSRect::new(
                NSPoint::new(GAP, GAP),
                NSSize::new(width / scale - 2. * GAP, speaker_height - GAP),
            ));
        }
        if progress_height > 0. {
            self.progress.set_frame(NSRect::new(
                NSPoint::new(GAP, 2. * GAP + status_height + speaker_height),
                NSSize::new(width / scale - 2. * GAP, progress::HEIGHT),
            ));
        }
        self.laid_out_progress.set(progress_height > 0.);
        self.laid_out_elapsed.set(!self.elapsed.isHidden());
        self.laid_out_speaker.set(speaker_height > 0.);
        Ok(())
    }

    /// Dismiss presentation only. Never send Stop, Quit, or a workspace activation request on hide or drop.
    pub fn hide(&self) {
        self.window.orderOut(None);
        self.progress.refresh_animation();
    }
}

impl Drop for MacHudPanel {
    fn drop(&mut self) {
        self.window.close();
    }
}
