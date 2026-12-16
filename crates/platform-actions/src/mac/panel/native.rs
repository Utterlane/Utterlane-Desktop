use super::{Edge, Panel, point};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send, rc::Retained};
use objc2_app_kit::{
    NSButton, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSPanel, NSScreen, NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSString};
use std::{cell::RefCell, ffi::c_void, rc::Weak};

pub(super) type Owner = RefCell<Weak<Panel>>;

unsafe extern "C" {
    pub(super) fn utterlane_hud_screen(screen: &NSScreen) -> u32;
    pub(super) fn utterlane_hud_on_screen(panel: &NSPanel) -> bool;
    pub(super) fn utterlane_hud_driver_new(
        panel: &NSPanel,
        callback: extern "C" fn(*mut c_void, u32),
        context: *mut c_void,
    ) -> *mut c_void;
    pub(super) fn utterlane_hud_driver_start_link(handle: *mut c_void, display: u32) -> bool;
    pub(super) fn utterlane_hud_driver_stop_link(handle: *mut c_void);
    pub(super) fn utterlane_hud_driver_deadline(handle: *mut c_void, seconds: f64);
    pub(super) fn utterlane_hud_driver_drop(handle: *mut c_void);
    pub(super) fn utterlane_hud_defer(handle: *mut c_void, event: u32);
    pub(super) fn utterlane_hud_event_point(event: &NSEvent) -> NSPoint;
    pub(super) fn utterlane_hud_remember_focus(handle: *mut c_void);
    pub(super) fn utterlane_hud_same_foreground(handle: *mut c_void) -> bool;
    pub(super) fn utterlane_hud_release_focus(
        handle: *mut c_void,
        restore: bool,
        reshow: bool,
        ordered: bool,
    );
    pub(super) fn utterlane_hud_track(view: &NSView);
    pub(super) fn utterlane_hud_track_control(view: &NSView, owner: &NSObject);
    pub(super) fn utterlane_hud_appearance(view: &NSView, dark: bool);
    pub(super) fn utterlane_hud_capture_tint(button: &NSButton, active: bool, dark: bool);
    pub(super) fn utterlane_hud_cancel_tint(button: &NSButton, armed: bool, dark: bool);
    pub(super) fn utterlane_hud_keyboard_icon(button: &NSButton);
    pub(super) fn utterlane_hud_cancel_icon(button: &NSButton);
    pub(super) fn utterlane_hud_accessibility(
        view: &NSView,
        label: Option<&NSString>,
        id: Option<&NSString>,
        enabled: bool,
    );
    pub(super) fn utterlane_hud_announce(view: &NSView, stage: &NSString);
    pub(super) fn utterlane_hud_progress_ax(view: &NSView, fraction: f64);
    pub(super) fn utterlane_hud_caption(field: &objc2_app_kit::NSTextField, caption: &NSString);
    fn utterlane_hud_cursor(view: &NSView, frame: NSRect, edge: u32);
}

define_class!(
    #[unsafe(super(NSPanel))]
    #[name = "UtterlaneNonactivatingHudPanel"]
    #[ivars = Owner]
    pub(super) struct HudWindow;

    impl HudWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            self.ivars().borrow().upgrade().is_some_and(|panel| panel.can_key())
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool { false }

        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if event.r#type() == NSEventType::KeyDown
                && owner.is_some_and(|panel| panel.key(event))
            {
                return;
            }
            unsafe { msg_send![super(self), sendEvent: event] }
        }

        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _: Option<&NSObject>) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.cancel_keyboard(); }
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[name = "UtterlaneHudSurface"]
    #[ivars = Owner]
    pub(super) struct Surface;

    impl Surface {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool { true }

        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, p: NSPoint) -> Option<Retained<NSView>> {
            let owner = self.ivars().borrow().upgrade();
            // Root coordinates are expressed in the superview's points. Convert after scaling
            // so hit testing and the cursor rects agree at every HUD scale.
            // The upgraded panel owns the window and its installed content view for this call.
            let Some(panel) = owner else { return unsafe { msg_send![super(self), hitTest: p] } };
            let local = self.convertPoint_fromView(p, unsafe { self.superview() }.as_deref());
            if panel.pointer_target(point(local)) {
                Some(self.retain().into_super())
            } else {
                unsafe { msg_send![super(self), hitTest: p] }
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn entered(&self, _: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.hover(true); }
        }

        #[unsafe(method(mouseExited:))]
        fn exited(&self, _: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.hover(false); }
        }

        #[unsafe(method(mouseDown:))]
        fn down(&self, event: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner {
                panel.pointer_down(event, point(self.convertPoint_fromView(event.locationInWindow(), None)));
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn dragged(&self, event: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.pointer_drag(event); }
        }

        #[unsafe(method(mouseUp:))]
        fn up(&self, event: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.pointer_up(event); }
        }

        #[unsafe(method(drawRect:))]
        fn paint(&self, _: NSRect) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.draw_surface(self.bounds()); }
        }

        #[unsafe(method(resetCursorRects))]
        fn cursors(&self) {
            let owner = self.ivars().borrow().upgrade();
            if owner.is_none_or(|panel| !panel.is_expanded()) { return; }
            let size = self.bounds().size;
            let w = size.width;
            let h = size.height;
            for (edge, frame) in [
                (Edge::NW, [0., h - 10., 10., 10.]), (Edge::N, [10., h - 6., w - 20., 6.]),
                (Edge::NE, [w - 10., h - 10., 10., 10.]), (Edge::E, [w - 6., 10., 6., h - 20.]),
                (Edge::SE, [w - 10., 0., 10., 10.]), (Edge::S, [10., 0., w - 20., 6.]),
                (Edge::SW, [0., 0., 10., 10.]), (Edge::W, [0., 10., 6., h - 20.]),
            ] {
                unsafe { utterlane_hud_cursor(self, super::rect(frame), edge as u32) };
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSButton))]
    #[name = "UtterlaneNonactivatingHudButton"]
    pub(super) struct HudButton;

    impl HudButton {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(needsPanelToBecomeKey))]
        fn needs_panel_to_become_key(&self) -> bool { false }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            !self.refusesFirstResponder() && self.isEnabled() && !self.isHidden()
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool { false }
    }
);

define_class!(
    #[unsafe(super(HudButton))]
    #[name = "UtterlaneHudMoveGrip"]
    #[ivars = Owner]
    pub(super) struct HudGrip;

    impl HudGrip {
        #[unsafe(method(mouseDown:))]
        fn down(&self, event: &NSEvent) {
            if event.modifierFlags().contains(NSEventModifierFlags::Control) {
                self.show_scale_menu(event);
            } else {
                let owner = self.ivars().borrow().upgrade();
                if let Some(panel) = owner { panel.start_move(event); }
            }
        }

        #[unsafe(method(mouseDragged:))]
        fn dragged(&self, event: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.pointer_drag(event); }
        }

        #[unsafe(method(mouseUp:))]
        fn up(&self, event: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.pointer_up(event); }
        }

        #[unsafe(method(rightMouseDown:))]
        fn right(&self, event: &NSEvent) {
            self.show_scale_menu(event);
        }
    }
);

impl HudGrip {
    fn show_scale_menu(&self, event: &NSEvent) {
        let owner = self.ivars().borrow().upgrade();
        if let Some(panel) = owner {
            panel.with_menu(|| {
                NSMenu::popUpContextMenu_withEvent_forView(&panel.scale_menu, event, self)
            });
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "UtterlaneHudButtonTarget"]
    #[thread_kind = MainThreadOnly]
    #[ivars = Owner]
    pub(super) struct ButtonTarget;

    impl ButtonTarget {
        #[unsafe(method(utterlaneHudPress:))]
        fn press(&self, sender: &NSButton) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner.filter(|_| sender.isEnabled()) { panel.press(sender.tag()); }
        }

        #[unsafe(method(mouseExited:))]
        fn control_exited(&self, _: &NSEvent) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner { panel.cancel_control_left(); }
        }

        #[unsafe(method(utterlaneHudMenu:))]
        fn menu(&self, sender: &objc2_app_kit::NSMenuItem) {
            let owner = self.ivars().borrow().upgrade();
            if let Some(panel) = owner.filter(|_| sender.isEnabled()) { panel.menu_action(sender.tag()); }
        }
    }
);
