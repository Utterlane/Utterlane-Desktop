//! Main-thread AppKit HUD. AppKit owns pointer delivery and borrowed keyboard focus; the controller owns the recording and publishes snapshots.
use super::{
    HudAction, HudCaptureState,
    hud_controls::{
        DOT, DotGesture, DotRelease, Edge, FrameClock, GAP, GRACE, HudGeometry, HudMeter, INSET,
        LINGER, MIN_BAR, UTILITY_HEIGHT, UTILITY_WIDTHS, contains_pointer, primary_row,
    },
    main_thread,
};
use crate::{HudEnsure, ProgressBarStyle};
use hud_core::Reveal;
use objc2::{DefinedClass, MainThreadMarker, msg_send, rc::Retained, sel};
use objc2_app_kit::{
    NSApplication, NSBezierPath, NSButton, NSColor, NSEvent, NSEventModifierFlags,
    NSFloatingWindowLevel, NSMenu, NSMenuItem, NSPanel, NSScreen, NSTextField, NSView,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, ns_string};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    io,
    ptr::NonNull,
    rc::{Rc, Weak},
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

mod native;
mod progress;
mod waveform;
use native::*;
use waveform::MeterView;

pub struct MacHudPresentation<'a> {
    pub capture: HudCaptureState,
    pub mode: &'a str,
    pub capture_generation: Option<u32>,
    pub meter: (u64, &'a [u8]),
    pub busy: bool,
    pub status: &'a str,
    pub caption: Option<&'a str>,
    pub speaker_caption: Option<&'a str>,
    pub warning: Option<&'a str>,
    pub elapsed: Option<&'a str>,
    pub progress: Option<MacHudProgress<'a>>,
    pub cancel_armed: bool,
    pub dark: bool,
    pub collapse_idle: bool,
    pub scale: f64,
    pub bar_size: [f64; 2],
}

pub struct MacHudProgress<'a> {
    pub fraction: Option<f64>,
    pub title: &'a str,
    pub normal_eta: &'a str,
    pub compact_eta: &'a str,
    pub reason: Option<&'static str>,
    pub replay: bool,
    pub progress_style: ProgressBarStyle,
    pub announcement: &'static str,
    pub stale: bool,
}

const BUTTONS: [(HudAction, &str, &str, &str); 8] = [
    (HudAction::Record, "Record", "Record", "record"),
    (HudAction::Stop, "Stop", "Stop recording", "stop"),
    // Icon-only in the top row: `utterlane_hud_keyboard_icon` supplies the drawn glyph, while the
    // label below stays the accessible name and tooltip for the same button.
    (
        HudAction::KeyboardControl,
        "",
        "Keyboard control",
        "keyboard",
    ),
    (
        HudAction::CancelRecording,
        "",
        "Cancel recording",
        "cancel",
    ),
    (
        HudAction::Recents,
        "Recents",
        "Recent transcripts",
        "recents",
    ),
    (HudAction::Settings, "Settings", "Settings", "settings"),
    (HudAction::Restore, "▣", "Show main window", "restore"),
    (
        HudAction::Hide,
        "×",
        "Hide controls — recording continues",
        "hide",
    ),
];
const MODE_TAG: isize = 20;
const DOT_TAG: isize = 21;
const STATUS: usize = 0;
const WARNING: usize = 1;
const SPEAKER: usize = 2;
const CAPTION: usize = 3;
const ELAPSED: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Keyboard {
    Off,
    Pending,
    Key,
}

#[derive(Clone, Copy)]
enum Gesture {
    Dot {
        frame: [f64; 4],
        last: [f64; 2],
        timestamp: f64,
    },
    Move {
        last: [f64; 2],
    },
    Resize(Resize),
}

#[derive(Clone, Copy)]
struct Resize {
    edge: Edge,
    frame: [f64; 4],
    pointer: [f64; 2],
    geometry: HudGeometry,
    mode: usize,
    preferred: [f64; 2],
    rows: [bool; 5],
    display: u32,
}

struct Motion {
    reveal: Reveal,
    dot: DotGesture,
    clock: FrameClock,
    linger: Option<Instant>,
    hovering: bool,
    hover_open: bool,
    menu_open: bool,
    gesture: Option<Gesture>,
    deadline: Option<Instant>,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            reveal: Reveal::default(),
            dot: DotGesture::default(),
            clock: FrameClock::default(),
            linger: None,
            hovering: false,
            hover_open: false,
            menu_open: false,
            gesture: None,
            deadline: None,
        }
    }
}

struct Driver {
    handle: NonNull<c_void>,
    _context: Box<Weak<Panel>>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        unsafe { utterlane_hud_driver_drop(self.handle.as_ptr()) };
    }
}

struct Panel {
    mtm: MainThreadMarker,
    window: Retained<HudWindow>,
    surface: Retained<Surface>,
    body: Retained<NSView>,
    grip: Retained<HudGrip>,
    buttons: Vec<Retained<HudButton>>,
    mode_button: Retained<HudButton>,
    dot_button: Retained<HudButton>,
    modes: &'static [&'static str],
    mode_menu: Retained<NSMenu>,
    mode_items: Vec<Retained<NSMenuItem>>,
    mode_reason: Retained<NSMenuItem>,
    scale_menu: Retained<NSMenu>,
    scale_items: [Retained<NSMenuItem>; 2],
    _target: Retained<ButtonTarget>, // NSControl and menu items do not retain their action target.
    labels: [Retained<NSTextField>; 5],
    text: RefCell<[String; 5]>,
    meter_view: Retained<MeterView>,
    meter: Rc<RefCell<HudMeter>>,
    progress: progress::Progress,
    actions: Sender<HudAction>,
    driver: RefCell<Option<Driver>>,
    visible: Cell<bool>,
    dark: Cell<bool>,
    keyboard: Cell<Keyboard>,
    keyboard_deadline: Cell<Option<Instant>>,
    ending_keyboard: Cell<bool>,
    capture: Cell<HudCaptureState>,
    capture_tint: Cell<Option<(bool, bool)>>,
    cancel_tint: Cell<Option<(bool, bool)>>,
    cancel_armed: Cell<bool>,
    busy: Cell<bool>,
    collapse: Cell<bool>,
    mode: Cell<usize>,
    size: Cell<[f64; 2]>,
    scale: Cell<f64>,
    geometry: Cell<Option<HudGeometry>>,
    laid_out: Cell<Option<HudGeometry>>,
    layout_dirty: Cell<bool>,
    updating_frame: Cell<bool>,
    center: Cell<Option<[f64; 2]>>,
    display: Cell<u32>,
    painted: Cell<Option<f64>>,
    motion: RefCell<Motion>,
    stage: RefCell<Option<String>>,
    top_most_check: Cell<Option<Instant>>,
}

/// One retained nonactivating panel. No window is ordered or made key during construction or snapshot delivery.
pub struct MacHudPanel(Rc<Panel>);

impl MacHudPanel {
    pub fn picker_anchor(&self, height: u32) -> io::Result<crate::PointerAnchor> {
        let (_, primary_top) = super::displays()?;
        let screen = self.0.window.screen().ok_or_else(|| io::Error::other("HUD monitor unavailable"))?;
        let frame = self.0.window.frame();
        let scale = screen.backingScaleFactor();
        let pixels = |points: f64| (points * scale).ceil() as i32;
        Ok(super::anchor_for(&screen, primary_top, frame.origin).adjacent_to(
            pixels(frame.origin.x),
            pixels(primary_top - frame.origin.y - frame.size.height),
            pixels(primary_top - frame.origin.y),
            pixels(8.),
            pixels(f64::from(height)),
        ))
    }

    pub fn new(actions: Sender<HudAction>, modes: &'static [&'static str]) -> io::Result<Self> {
        let mtm = main_thread()?;
        if !NSApplication::sharedApplication(mtm).isRunning() {
            return Err(io::Error::other(
                "Create the HUD after the AppKit event loop starts",
            ));
        }
        let window: Retained<HudWindow> = unsafe {
            msg_send![super(mtm.alloc::<HudWindow>().set_ivars(Owner::default())),
                initWithContentRect: rect([0., 0., 1., 1.]),
                styleMask: NSWindowStyleMask::NonactivatingPanel, backing: 2usize, defer: false]
        };
        // The Rust owner closes the panel. Keep its nonactivating style for the entire lifetime.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setLevel(NSFloatingWindowLevel);
        // A floating utility belongs above normal windows while the user works in
        // any space, including another application's full-screen space.
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        window.setHidesOnDeactivate(false);
        window.setMovableByWindowBackground(false);
        window.setIgnoresMouseEvents(false);
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setTitle(ns_string!("Utterlane floating controls"));
        let surface: Retained<Surface> = unsafe {
            msg_send![super(mtm.alloc::<Surface>().set_ivars(Owner::default())), initWithFrame: NSRect::ZERO]
        };
        // Before setClipsToBounds: was introduced, NSView clipped its descendants by default.
        if unsafe { msg_send![&*surface, respondsToSelector: sel!(setClipsToBounds:)] } {
            surface.setClipsToBounds(true);
        }
        window.setContentView(Some(&surface));
        let body = NSView::initWithFrame(mtm.alloc(), NSRect::ZERO);
        surface.addSubview(&body);
        let target: Retained<ButtonTarget> = unsafe {
            msg_send![
                super(mtm.alloc::<ButtonTarget>().set_ivars(Owner::default())),
                init
            ]
        };
        let grip: Retained<HudGrip> = unsafe {
            msg_send![super(mtm.alloc::<HudGrip>().set_ivars(Owner::default())), initWithFrame: NSRect::ZERO]
        };
        grip.setTitle(ns_string!("⠿"));
        grip.setToolTip(Some(ns_string!(
            "Drag or use arrows to move; Shift + arrows to resize; Shift + F10 for scale"
        )));
        grip.setRefusesFirstResponder(true);
        name(&grip, "Move floating controls", "grip");
        body.addSubview(&grip);
        let scale_menu = NSMenu::new(mtm);
        scale_menu.setAutoenablesItems(false);
        let scale_items = [
            add_menu_item(mtm, &scale_menu, &target, "+ font size", -1),
            add_menu_item(mtm, &scale_menu, &target, "- font size", -2),
        ];
        let mode_menu = NSMenu::new(mtm);
        mode_menu.setAutoenablesItems(false);
        let mode_items: Vec<_> = modes
            .iter()
            .enumerate()
            .map(|(index, mode)| {
                add_menu_item(mtm, &mode_menu, &target, mode, index as isize)
            })
            .collect();
        let mode_reason = add_menu_item(mtm, &mode_menu, &target, "", -98);
        mode_reason.setEnabled(false);
        mode_reason.setHidden(true);

        let buttons: Vec<_> = BUTTONS
            .iter()
            .enumerate()
            .map(|(index, (action, text, label, id))| {
                let button = button(mtm, &body, &target, index as isize, text, label, id);
                button.setEnabled(HudCaptureState::Unavailable.allows(*action));
                button
            })
            .collect();
        // Icon-only top-row control: draw the approved keyboard glyph at the shared 16-point
        // optical size. The accessible name and tooltip remain "Keyboard control".
        unsafe { utterlane_hud_keyboard_icon(&buttons[2]) };
        unsafe { utterlane_hud_cancel_icon(&buttons[3]) };
        buttons[3].setHidden(true);
        let track_owner: &objc2_foundation::NSObject = &target;
        unsafe { utterlane_hud_track_control(&buttons[3], track_owner) };
        let mode_button = button(mtm, &body, &target, MODE_TAG, "", "Recording mode", "mode");
        let dot_button = button(
            mtm,
            &surface,
            &target,
            DOT_TAG,
            "",
            "Expand floating controls",
            "dot",
        );
        dot_button.setBordered(false);
        unsafe { utterlane_hud_track(&surface) };
        let labels = std::array::from_fn(|index| {
            let label = if index == CAPTION || index == STATUS {
                NSTextField::wrappingLabelWithString(ns_string!(""), mtm)
            } else {
                NSTextField::labelWithString(ns_string!(""), mtm)
            };
            label.setFont(Some(&objc2_app_kit::NSFont::systemFontOfSize(11.)));
            label.setHidden(true);
            body.addSubview(&label);
            label
        });
        let meter = Rc::new(RefCell::new(HudMeter::default()));
        let meter_view = MeterView::new(mtm, meter.clone());
        meter_view.setHidden(true);
        buttons[1].setHidden(true);
        body.addSubview(&meter_view);
        unsafe {
            utterlane_hud_accessibility(&meter_view, None, None, false);
        }
        let progress = progress::Progress::new(mtm, &body);
        let panel = Rc::new(Panel {
            mtm,
            window,
            surface,
            body,
            grip,
            buttons,
            mode_button,
            dot_button,
            modes,
            mode_menu,
            mode_items,
            mode_reason,
            scale_menu,
            scale_items,
            _target: target,
            labels,
            text: RefCell::default(),
            meter_view,
            meter,
            progress,
            actions,
            driver: RefCell::new(None),
            visible: Cell::new(false),
            dark: Cell::new(false),
            keyboard: Cell::new(Keyboard::Off),
            keyboard_deadline: Cell::new(None),
            ending_keyboard: Cell::new(false),
            capture: Cell::new(HudCaptureState::Unavailable),
            capture_tint: Cell::new(None),
            cancel_tint: Cell::new(None),
            cancel_armed: Cell::new(false),
            busy: Cell::new(false),
            collapse: Cell::new(true),
            mode: Cell::new(0),
            size: Cell::new([400., 40.]),
            scale: Cell::new(1.),
            geometry: Cell::new(None),
            laid_out: Cell::new(None),
            layout_dirty: Cell::new(true),
            updating_frame: Cell::new(false),
            center: Cell::new(None),
            display: Cell::new(0),
            painted: Cell::new(None),
            motion: RefCell::default(),
            stage: RefCell::new(None),
            top_most_check: Cell::new(None),
        });
        for owner in [
            panel.window.ivars(),
            panel.surface.ivars(),
            panel.grip.ivars(),
            panel._target.ivars(),
        ] {
            *owner.borrow_mut() = Rc::downgrade(&panel);
        }
        let context = Box::new(Rc::downgrade(&panel));
        let handle = NonNull::new(unsafe {
            utterlane_hud_driver_new(
                &panel.window,
                native_event,
                (&*context as *const Weak<Panel>).cast_mut().cast(),
            )
        })
        .ok_or_else(|| io::Error::other("Could not start the AppKit HUD driver"))?;
        *panel.driver.borrow_mut() = Some(Driver {
            handle,
            _context: context,
        });
        Ok(Self(panel))
    }

    pub fn visible(&self) -> bool {
        self.0.visible.get() && self.0.window.isVisible()
    }

    /// The app intends the panel to be on screen, even if AppKit or a space
    /// transition has temporarily ordered it out. The idle audit uses this so a
    /// system hide can still be repaired.
    pub fn intended_visible(&self) -> bool {
        self.0.visible.get()
    }

    pub fn set_scale_actions(&self, up: bool, down: bool) {
        self.0.scale_items[0].setEnabled(up);
        self.0.scale_items[1].setEnabled(down);
    }

    pub fn present(&mut self, snapshot: MacHudPresentation<'_>, now: Instant) -> io::Result<()> {
        self.0.present(snapshot, now)
    }

    /// `Missing` cannot occur for this owned panel; a created panel always has a
    /// window. Report `Hidden` until the explicit show has ordered it front.
    pub fn presence(&self) -> crate::HudPresence {
        if !self.0.visible.get() || !self.0.window.isVisible() {
            return crate::HudPresence::Hidden;
        }
        if self.0.window.level() >= NSFloatingWindowLevel {
            crate::HudPresence::Visible(crate::HudTopMost::Asserted)
        } else {
            crate::HudPresence::Visible(crate::HudTopMost::NotAsserted)
        }
    }

    /// Re-state the floating level, restore full-space participation, and order the
    /// panel front without making it key or main. This is the macOS implementation
    /// of the shared ensure operation.
    pub fn ensure_visible_top_most(&mut self) -> io::Result<HudEnsure> {
        if let crate::HudPresence::Hidden = self.presence() {
            self.show(false)?;
            return Ok(HudEnsure::Shown);
        }
        let panel = &self.0;
        panel.window.setLevel(NSFloatingWindowLevel);
        panel.window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        panel.window.orderFrontRegardless();
        if !panel.window.isVisible() {
            return Err(io::Error::other(
                "AppKit did not keep the floating controls visible",
            ));
        }
        Ok(HudEnsure::Reasserted)
    }

    pub fn show(&self, reveal: bool) -> io::Result<()> {
        let panel = &self.0;
        if reveal {
            panel.motion.borrow_mut().linger = Some(Instant::now() + LINGER);
        }
        if self.visible() {
            // An explicit Show is evidence that the caller could not see the HUD.
            // Re-state the level and order it front; never take keyboard focus.
            panel.window.setLevel(NSFloatingWindowLevel);
            panel.window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary,
            );
            panel.window.orderFrontRegardless();
            return panel.refresh(Instant::now(), false);
        }
        panel.visible.set(true);
        panel.painted.set(None);
        if let Err(error) = panel.refresh(Instant::now(), false) {
            self.hide();
            return Err(error);
        }
        panel.window.orderFrontRegardless();
        if !panel.window.isVisible() || panel.window.isKeyWindow() || panel.window.isMainWindow() {
            self.hide();
            return Err(io::Error::other(
                "AppKit did not show the HUD without keyboard focus",
            ));
        }
        let frame = dimensions(panel.window.frame());
        panel.hover(contains_pointer(
            frame,
            NSEvent::mouseLocation().x,
            NSEvent::mouseLocation().y,
        ));
        panel.refresh(Instant::now(), false)
    }

    pub fn hide(&self) {
        self.0.dismiss(true, true);
    }

    pub fn keyboard_control(&self) {
        let panel = &self.0;
        if !self.visible() || panel.keyboard.get() != Keyboard::Off {
            return;
        }
        if let Some(handle) = panel.handle() {
            unsafe { utterlane_hud_remember_focus(handle) };
            panel.keyboard.set(Keyboard::Pending);
            let now = Instant::now();
            panel
                .keyboard_deadline
                .set(Some(now + Duration::from_millis(600)));
            if panel.refresh(now, false).is_err() {
                panel.keyboard_failed();
            } else {
                panel.try_keyboard();
            }
        }
    }

    /// Settings, Recents and Restore have their own focus destinations.
    pub fn handoff(&self) {
        self.0.leave_keyboard(false, true);
    }
}

impl Drop for MacHudPanel {
    fn drop(&mut self) {
        self.0.dismiss(false, true);
        self.0.driver.borrow_mut().take();
        self.0.window.close();
    }
}

extern "C" fn native_event(context: *mut c_void, event: u32) {
    // The bridge invalidates all native sources before releasing the boxed weak context.
    if let Some(panel) = unsafe { &*context.cast::<Weak<Panel>>() }.upgrade() {
        panel.native_event(event);
    }
}

impl Panel {
    fn handle(&self) -> Option<*mut c_void> {
        self.driver
            .borrow()
            .as_ref()
            .map(|driver| driver.handle.as_ptr())
    }

    fn dismiss(&self, restore: bool, order_out: bool) {
        self.visible.set(false);
        self.stop_frames();
        self.arm(None, Instant::now());
        self.leave_keyboard(restore, false);
        *self.motion.borrow_mut() = Motion::default();
        self.meter.borrow_mut().wave = hud_core::Waveform::new();
        self.painted.set(None);
        if order_out {
            self.window.orderOut(None);
        }
    }

    fn present(&self, snapshot: MacHudPresentation<'_>, now: Instant) -> io::Result<()> {
        let MacHudPresentation {
            capture,
            mode,
            capture_generation,
            meter,
            busy,
            status,
            caption,
            speaker_caption,
            warning,
            elapsed,
            progress,
            cancel_armed,
            dark,
            collapse_idle,
            scale,
            bar_size,
        } = snapshot;
        let mode = self
            .modes
            .iter()
            .position(|candidate| *candidate == mode)
            .unwrap_or(0);
        let changed_mode = self.mode.replace(mode) != mode;
        let changed_size = self.size.replace(bar_size) != bar_size;
        let changed_scale = self.scale.replace(scale) != scale;
        if changed_size || changed_scale || changed_mode {
            self.layout_dirty.set(true);
            self.cancel_gesture();
        }
        if changed_mode || self.mode_button.title().length() == 0 {
            self.mode_button.setTitle(&NSString::from_str(
                self.modes.get(mode).copied().unwrap_or("Mode"),
            ));
        }
        if self.capture.replace(capture) != capture {
            for (button, (action, ..)) in self.buttons.iter().zip(BUTTONS) {
                button.setEnabled(capture.allows(action));
            }
            self.buttons[0].setHidden(capture == HudCaptureState::Recording);
            self.buttons[1].setHidden(capture != HudCaptureState::Recording);
            self.buttons[3].setHidden(capture != HudCaptureState::Recording);
            self.mode_button
                .setEnabled(capture != HudCaptureState::Unavailable);
            self.meter_view
                .setHidden(capture != HudCaptureState::Recording);
        }
        let mode_name = self.modes.get(mode).copied().unwrap_or("Dictation");
        let capturing = capture == HudCaptureState::Recording;
        for (index, item) in self.mode_items.iter().enumerate() {
            if let Some(target) = self.modes.get(index) {
                let blocked =
                    hud_core::live_modes::switch_block_reason(mode_name, target, capturing);
                let title = if *target == "Lecture" && capturing {
                    "Lecture — stop recording first".to_owned()
                } else {
                    (*target).to_owned()
                };
                item.setTitle(&NSString::from_str(&title));
                item.setEnabled(blocked.is_none());
            }
        }
        let reason = hud_core::live_modes::switch_block_reason(mode_name, "Lecture", capturing)
            .or_else(|| hud_core::live_modes::switch_block_reason(mode_name, mode_name, capturing));
        if let Some(reason) = reason {
            self.mode_reason.setTitle(&NSString::from_str(reason));
            self.mode_reason.setHidden(false);
        } else {
            self.mode_reason.setHidden(true);
        }
        self.busy.set(busy);
        self.collapse.set(collapse_idle);
        if self.dark.replace(dark) != dark || self.stage.borrow().is_none() {
            unsafe { utterlane_hud_appearance(&self.surface, dark) };
            self.meter_view.theme(dark);
            self.surface.setNeedsDisplay(true);
        }
        let tint = Some((capture == HudCaptureState::Recording, dark));
        if self.capture_tint.replace(tint) != tint {
            unsafe {
                utterlane_hud_capture_tint(&self.buttons[0], false, dark);
                utterlane_hud_capture_tint(&self.buttons[1], capture == HudCaptureState::Recording, dark);
            }
        }
        self.cancel_armed.set(cancel_armed);
        let cancel_tint = Some((cancel_armed, dark));
        if self.cancel_tint.replace(cancel_tint) != cancel_tint {
            unsafe { utterlane_hud_cancel_tint(&self.buttons[3], cancel_armed, dark) };
        }
        let progress_visible = self.progress.visible();
        let progress_separate = self.progress.separate();
        let fraction = progress
            .as_ref()
            .and_then(|progress| progress.fraction)
            .filter(|f| f.is_finite())
            .map(|f| f.clamp(0., 1.));
        self.progress.set(
            fraction,
            progress.as_ref(),
            dark,
        );
        if progress_visible != self.progress.visible() || progress_separate != self.progress.separate() {
            self.layout_dirty.set(true);
        }
        let reason = progress.as_ref().and_then(|progress| progress.reason);
        let announcement: String = if let Some(warning) = warning
            && warning.starts_with("Click again to cancel recording")
        {
            warning.to_owned()
        } else if let Some(progress) = progress.as_ref() {
            progress.announcement.to_owned()
        } else {
            super::hud_controls::announcement(capture, false, status, warning).to_owned()
        };
        let previous = self.stage.replace(Some(announcement.clone()));
        if previous.as_deref() != Some(announcement.as_str()) && self.visible.get() {
            unsafe { utterlane_hud_announce(&self.surface, &NSString::from_str(&announcement)) };
        }
        let mut texts = self.text.borrow_mut();
        for (index, (label, text)) in self
            .labels
            .iter()
            .zip([Some(reason.unwrap_or(status)), warning, speaker_caption, caption, elapsed])
            .enumerate()
        {
            let text = text.unwrap_or("");
            if texts[index] != text {
                let presence = text.is_empty() != texts[index].is_empty();
                if index == CAPTION {
                    if !label.isHidden() {
                        unsafe { utterlane_hud_caption(label, &NSString::from_str(text)) };
                    }
                } else {
                    label.setStringValue(&NSString::from_str(text));
                }
                if index == ELAPSED || text.is_empty() {
                    label.setHidden(text.is_empty());
                }
                if presence && index != ELAPSED {
                    self.layout_dirty.set(true);
                }
                text.clone_into(&mut texts[index]);
            }
        }
        drop(texts);
        if self.meter.borrow_mut().observe(
            capture_generation,
            capture == HudCaptureState::Recording,
            meter,
            now,
        ) {
            self.meter_view.setNeedsDisplay(true);
        }
        // This path changes pixels and timers only. Key entry is handled by explicit intent
        // or a native deadline; snapshot delivery never orders the panel or dispatches work.
        self.refresh(now, false)
    }

    fn screen(&self, center: [f64; 2]) -> Option<Retained<NSScreen>> {
        let screens = NSScreen::screens(self.mtm);
        super::screen_at(&screens, NSPoint::new(center[0], center[1]))
            .or_else(|| super::screen_at(&screens, NSEvent::mouseLocation()))
            .or_else(|| screens.iter().next())
    }

    fn output_rows(&self) -> [bool; 5] {
        let text = self.text.borrow();
        std::array::from_fn(|i| {
            if i == ELAPSED {
                self.progress.visible()
            } else {
                !text[i].is_empty()
            }
        })
    }

    fn output_height(&self) -> f64 {
        self.output_rows()
            .into_iter()
            .enumerate()
            .filter(|(_, visible)| *visible)
            .map(|(i, _)| {
                if i == ELAPSED {
                    progress::HEIGHT + GAP
                } else {
                    self.label_height(i) + GAP
                }
            })
            .sum()
    }

    fn label_height(&self, index: usize) -> f64 {
        if index == STATUS && self.progress.separate() {
            32.
        } else if index != CAPTION {
            15.
        } else if self.modes.get(self.mode.get()) == Some(&"Lecture") {
            54.
        } else {
            34.
        }
    }

    fn fit_at(
        &self,
        center: [f64; 2],
        size: [f64; 2],
        scale: f64,
        output: f64,
    ) -> io::Result<HudGeometry> {
        let screen = self
            .screen(center)
            .ok_or_else(|| io::Error::other("No display for floating controls"))?;
        let mut geometry = HudGeometry::fit(
            dimensions(screen.visibleFrame()),
            center,
            size,
            scale,
            output,
        )
        .ok_or_else(|| io::Error::other("Display work area cannot fit the floating controls"))?;
        if !contains_pointer(dimensions(screen.frame()), center[0], center[1]) {
            geometry.center = geometry.anchor(geometry.frame(1.));
        }
        Ok(geometry)
    }

    fn refresh(&self, now: Instant, frame_tick: bool) -> io::Result<()> {
        if !self.visible.get() || self.updating_frame.get() {
            return Ok(());
        }
        // A bounded safety audit: AppKit keeps the level across ordinary use, but a
        // display sleep, space transition or another utility can order the panel
        // behind. Check the level at most every three seconds and write only when it
        // is actually lost, so an idle HUD does no z-order work.
        if self
            .top_most_check
            .get()
            .is_none_or(|next| now >= next)
        {
            self.top_most_check
                .set(Some(now + Duration::from_secs(3)));
            if self.window.level() < NSFloatingWindowLevel || !self.window.isVisible() {
                self.window.setLevel(NSFloatingWindowLevel);
                self.window.setCollectionBehavior(
                    NSWindowCollectionBehavior::CanJoinAllSpaces
                        | NSWindowCollectionBehavior::FullScreenAuxiliary,
                );
                self.window.orderFrontRegardless();
            }
        }
        let mut relayout = self.layout_dirty.get() && !self.resizing();
        if relayout || self.geometry.get().is_none() {
            let center = self
                .center
                .get()
                .unwrap_or_else(|| point(NSEvent::mouseLocation()));
            let geometry = self.fit_at(
                center,
                self.size.get(),
                self.scale.get(),
                self.output_height(),
            )?;
            self.center.set(Some(geometry.center));
            self.geometry.set(Some(geometry));
            self.layout_dirty.set(false);
            relayout = true;
        }
        let geometry = self.geometry.get().unwrap();
        let old = self.painted.get();
        let (level, moving, gesture_deadline) = {
            let mut motion = self.motion.borrow_mut();
            if motion.dot.advance(now) {
                motion.hover_open = true;
            }
            let linger = motion.linger.filter(|&at| at > now);
            motion.linger = linger;
            let expanded = !self.collapse.get()
                || self.busy.get()
                || self.capture.get() == HudCaptureState::Recording
                || self.keyboard.get() != Keyboard::Off
                || motion.menu_open
                || motion.hover_open
                || linger.is_some()
                || motion.dot.held()
                || matches!(
                    motion.gesture,
                    Some(Gesture::Move { .. } | Gesture::Resize(_))
                );
            let level = f64::from(motion.reveal.at(now, expanded, old.is_some()));
            let moving = motion.reveal.moving() || old != Some(level);
            let deadline = [motion.dot.deadline(), linger, self.keyboard_deadline.get()]
                .into_iter()
                .flatten()
                .min();
            (level, moving, deadline)
        };
        if old.is_none() || relayout || (frame_tick && old != Some(level)) {
            self.place(geometry, level, relayout);
        }
        let onscreen = unsafe { utterlane_hud_on_screen(&self.window) };
        let expanded_enough = self.painted.get().is_some_and(|painted| painted > 0.);
        let wave = expanded_enough && self.capture.get() == HudCaptureState::Recording;
        let stripes = expanded_enough && self.progress.moving();
        if frame_tick {
            // Paint the final settled sample too, when the reserve has just run out.
            if wave {
                self.meter_view.setNeedsDisplay(true);
            }
            if stripes {
                self.progress.frame();
            }
        }
        let wave_request =
            wave && onscreen && self.meter.borrow_mut().wave.request_frame(now).is_some();
        self.sync_frames(onscreen && (moving || wave_request || stripes), now);
        let frame_deadline = self.motion.borrow().clock.deadline();
        self.arm(
            [gesture_deadline, frame_deadline]
                .into_iter()
                .flatten()
                .min(),
            now,
        );
        Ok(())
    }

    fn place(&self, geometry: HudGeometry, reveal: f64, relayout: bool) {
        self.updating_frame.set(true);
        let was_expanded = self.is_expanded();
        self.painted.set(Some(reveal));
        let full = geometry.frame(1.);
        let frame = geometry.frame(reveal);
        if dimensions(self.window.frame()) != frame {
            self.window.setFrame_display(rect(frame), true);
        }
        let scale = geometry.scale;
        self.surface
            .setBoundsSize(NSSize::new(frame[2] / scale, frame[3] / scale));
        self.body.setFrameOrigin(NSPoint::new(
            (full[0] - frame[0]) / scale,
            (full[1] - frame[1]) / scale,
        ));
        self.body.setHidden(reveal == 0.);
        self.body.setAlphaValue(reveal);
        self.dot_button.setHidden(reveal != 0.);
        self.dot_button.setFrame(self.surface.bounds());
        let previous = self.laid_out.replace(Some(geometry));
        let changed_size = previous.is_none_or(|old| {
            old.width != geometry.width
                || old.height != geometry.height
                || old.bar != geometry.bar
                || old.output_top != geometry.output_top
        });
        if changed_size || relayout {
            self.layout_body(geometry);
        }
        if was_expanded != self.is_expanded() || self.is_expanded() && changed_size {
            self.window.invalidateCursorRectsForView(&self.surface);
        }
        self.surface.setNeedsDisplay(true);
        self.updating_frame.set(false);
    }

    fn layout_body(&self, geometry: HudGeometry) {
        let HudGeometry {
            width,
            height,
            bar,
            utilities,
            output_top,
            ..
        } = geometry;
        self.body.setFrameSize(NSSize::new(width, height));
        let primary = height - INSET - bar / 2. - 12.;
        let row = primary_row(width);
        for (view, [x, width]) in [
            (&**self.grip, row.grip),
            // Icon-only keyboard control, immediately left of Record and sharing the bar height.
            (&*self.buttons[2], row.keyboard),
            (&*self.buttons[0], row.record),
            (&*self.buttons[1], row.record),
            (&*self.mode_button, row.mode),
        ] {
            view.setFrame(rect([x, primary, width, 24.]));
        }
        self.labels[ELAPSED].setFrame(rect([width - INSET - 50., primary + 3., 50., 18.]));
        self.meter_view.setFrame(rect([
            row.meter,
            primary + 2.,
            (width - row.meter - INSET - 54.).max(0.),
            20.,
        ]));
        for ((button, [x, y]), width) in self.buttons[3..].iter().zip(utilities).zip(UTILITY_WIDTHS)
        {
            button.setFrame(rect([x, y + 1., width, UTILITY_HEIGHT - 2.]));
        }
        let mut y = height - output_top;
        let current = self.output_rows();
        let rows = match self.motion.borrow().gesture {
            Some(Gesture::Resize(resize)) => resize.rows,
            _ => current,
        };
        // Keep the output budget fixed during a resize. New rows get a frame after
        // release; existing text can update without moving the dragged/opposite edges.
        self.progress.show_track(rows[ELAPSED] && current[ELAPSED]);
        if rows[ELAPSED] {
            y -= progress::HEIGHT + GAP;
            self.progress
                .set_frame(rect([INSET, y, width - 2. * INSET, progress::HEIGHT]));
        }
        for index in 0..ELAPSED {
            let label = &self.labels[index];
            label.setHidden(!rows[index] || !current[index]);
            if rows[index] {
                if index == CAPTION {
                    label.setMaximumNumberOfLines(
                        if self.modes.get(self.mode.get()) == Some(&"Lecture") {
                            3
                        } else {
                            2
                        },
                    );
                } else if index == STATUS {
                    label.setMaximumNumberOfLines(if self.progress.separate() { 2 } else { 1 });
                }
                let height = self.label_height(index);
                y -= height + GAP;
                label.setFrame(rect([INSET, y, width - 2. * INSET, height]));
                if index == CAPTION && current[index] {
                    let texts = self.text.borrow();
                    unsafe { utterlane_hud_caption(label, &NSString::from_str(&texts[index])) };
                }
            }
        }
    }

    fn has_display(&self, id: u32) -> bool {
        NSScreen::screens(self.mtm)
            .iter()
            .any(|screen| unsafe { utterlane_hud_screen(&screen) == id })
    }

    fn sync_frames(&self, needed: bool, now: Instant) {
        let Some(handle) = self.handle() else { return };
        if !needed {
            self.stop_frames();
            return;
        }
        let display = self
            .window
            .screen()
            .as_deref()
            .map_or(0, |screen| unsafe { utterlane_hud_screen(screen) });
        if self.display.replace(display) != display {
            self.stop_frames();
        }
        let mut motion = self.motion.borrow_mut();
        if !motion.clock.active() {
            let started =
                display != 0 && unsafe { utterlane_hud_driver_start_link(handle, display) };
            motion.clock.start(now, started);
        } else if motion.clock.stalled(now) {
            unsafe { utterlane_hud_driver_stop_link(handle) };
            motion.clock.start(now, false);
        }
    }

    fn stop_frames(&self) {
        let mut motion = self.motion.borrow_mut();
        if motion.clock.active() {
            motion.clock.stop();
            if let Some(handle) = self.handle() {
                unsafe { utterlane_hud_driver_stop_link(handle) };
            }
        }
    }

    fn arm(&self, deadline: Option<Instant>, now: Instant) {
        let Some(handle) = self.handle() else { return };
        let mut motion = self.motion.borrow_mut();
        if motion.deadline != deadline {
            motion.deadline = deadline;
            unsafe {
                utterlane_hud_driver_deadline(
                    handle,
                    deadline.map_or(-1., |at| at.saturating_duration_since(now).as_secs_f64()),
                )
            };
        }
    }

    fn native_event(&self, event: u32) {
        if !self.visible.get() {
            return;
        }
        if self.ending_keyboard.get() || self.updating_frame.get() {
            if event != 0
                && let Some(handle) = self.handle()
            {
                unsafe { utterlane_hud_defer(handle, event) };
            }
            return;
        }
        let now = Instant::now();
        let mut draw = false;
        match event {
            0 => {
                draw = self.motion.borrow_mut().clock.tick(now, true);
                if !draw {
                    return;
                }
            }
            1 => {
                let mut motion = self.motion.borrow_mut();
                motion.deadline = None;
                draw = motion.clock.tick(now, false);
            }
            2 => {
                let lost_resize_display = match self.motion.borrow().gesture {
                    Some(Gesture::Resize(resize)) => !self.has_display(resize.display),
                    _ => false,
                };
                if lost_resize_display
                    || self.display.get() != 0 && !self.has_display(self.display.get())
                {
                    self.cancel_gesture();
                }
                self.stop_frames();
                self.layout_dirty.set(true);
            }
            3 => {}
            4 => {
                if self.keyboard.get() == Keyboard::Key && !self.window.isKeyWindow() {
                    self.leave_keyboard(false, true);
                }
            }
            5 => {
                let gesturing = self.motion.borrow().gesture.is_some();
                if gesturing {
                    self.cancel_gesture();
                    self.layout_dirty.set(true);
                }
                if self.keyboard.get() != Keyboard::Off && !self.same_foreground() {
                    self.leave_keyboard(false, true);
                }
            }
            6 => {
                self.dismiss(false, false);
                return;
            }
            _ => return,
        }
        let _ = self.refresh(now, draw);
        self.try_keyboard();
    }

    fn draw_surface(&self, bounds: NSRect) {
        let reveal = self.painted.get().unwrap_or(0.);
        if reveal > 0. {
            progress::rgb(if self.dark.get() { 0x182438 } else { 0xffffff }, reveal).setFill();
            let radius = (14. + (1. - reveal) * 8.).min(bounds.size.height * 0.5);
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius).fill();
        }
        if reveal < 1. {
            progress::rgb(
                if self.dark.get() { 0x83d8aa } else { 0x21734a },
                1. - reveal,
            )
            .setFill();
            let center = if let Some(geometry) = self.geometry.get() {
                let [x, y, ..] = geometry.frame(reveal);
                let [dx, dy, w, h] = geometry.frame(0.);
                [
                    (dx + w / 2. - x) / geometry.scale,
                    (dy + h / 2. - y) / geometry.scale,
                ]
            } else {
                [bounds.size.width / 2., bounds.size.height / 2.]
            };
            NSBezierPath::bezierPathWithOvalInRect(rect([
                center[0] - 8.,
                center[1] - 8.,
                16.,
                16.,
            ]))
            .fill();
        }
    }
}

impl Panel {
    fn is_expanded(&self) -> bool {
        self.painted.get() == Some(1.)
    }
    fn can_key(&self) -> bool {
        self.keyboard.get() == Keyboard::Key && self.visible.get()
    }

    fn pointer_target(&self, p: [f64; 2]) -> bool {
        let size = self.surface.bounds().size;
        if !contains_pointer([0., 0., size.width, size.height], p[0], p[1]) {
            return false;
        }
        !self.is_expanded() || Edge::at([size.width, size.height], p).is_some()
    }

    fn hover(&self, entered: bool) {
        if !self.visible.get() {
            return;
        }
        let now = Instant::now();
        {
            let mut motion = self.motion.borrow_mut();
            if entered == motion.hovering {
                return;
            }
            motion.hovering = entered;
            if entered {
                if self.painted.get() == Some(0.) {
                    motion.dot.hover(true, now);
                } else {
                    motion.hover_open = true;
                }
            } else {
                motion.dot.hover(false, now);
                if motion.hover_open {
                    motion.linger = Some(now + GRACE);
                }
                motion.hover_open = false;
            }
        }
        if !entered {
            self.cancel_control_left();
        }
        let _ = self.refresh(now, false);
    }

    pub(super) fn cancel_control_left(&self) {
        if self.cancel_armed.replace(false) {
            self.send(HudAction::CancelRecordingDisarm);
        }
    }

    fn pointer_down(&self, event: &NSEvent, local: [f64; 2]) {
        let now = Instant::now();
        let pointer = point(unsafe { utterlane_hud_event_point(event) });
        let mut motion = self.motion.borrow_mut();
        if self.painted.get() == Some(0.) {
            motion.dot.press(pointer, now);
            motion.gesture = Some(Gesture::Dot {
                frame: dimensions(self.window.frame()),
                last: pointer,
                timestamp: event.timestamp(),
            });
        } else if self.is_expanded()
            && let Some(geometry) = self.geometry.get()
            && let Some(edge) = Edge::at([geometry.width, geometry.height], local)
        {
            motion.gesture = Some(Gesture::Resize(Resize {
                edge,
                frame: geometry.frame(1.),
                pointer,
                geometry,
                mode: self.mode.get(),
                preferred: self.size.get(),
                rows: self.output_rows(),
                display: self.screen_id(geometry.center),
            }));
        }
        drop(motion);
        let _ = self.refresh(now, false);
    }

    fn start_move(&self, event: &NSEvent) {
        self.motion.borrow_mut().gesture = Some(Gesture::Move {
            last: point(unsafe { utterlane_hud_event_point(event) }),
        });
    }

    fn pointer_drag(&self, event: &NSEvent) {
        let now = Instant::now();
        let pointer = point(unsafe { utterlane_hud_event_point(event) });
        let gesture = self.motion.borrow().gesture;
        match gesture {
            Some(Gesture::Dot {
                frame,
                last,
                timestamp,
            }) => {
                let mut motion = self.motion.borrow_mut();
                motion.dot.moved(pointer);
                motion.dot.advance(now);
                if motion.dot.held() {
                    motion.gesture = Some(Gesture::Dot {
                        frame,
                        last: pointer,
                        timestamp,
                    });
                    drop(motion);
                    self.move_by(pointer, last);
                } else {
                    motion.gesture = Some(Gesture::Dot {
                        frame,
                        last: pointer,
                        timestamp,
                    });
                }
            }
            Some(Gesture::Move { last }) => {
                self.motion.borrow_mut().gesture = Some(Gesture::Move { last: pointer });
                self.move_by(pointer, last);
            }
            Some(Gesture::Resize(resize)) => {
                self.resize_from(resize, pointer);
            }
            None => return,
        }
        let _ = self.refresh(now, false);
    }

    fn move_by(&self, pointer: [f64; 2], last: [f64; 2]) {
        if let Some(geometry) = self.geometry.get() {
            let current = geometry.frame(self.painted.get().unwrap_or(1.));
            // Start the drag at what the user sees, even when automatic clamping moved the panel.
            let center = if self.is_expanded() {
                geometry.anchor(current)
            } else {
                geometry.center
            };
            self.center.set(Some([
                center[0] + pointer[0] - last[0],
                center[1] + pointer[1] - last[1],
            ]));
            self.layout_dirty.set(true);
        }
    }

    fn resizing(&self) -> bool {
        matches!(self.motion.borrow().gesture, Some(Gesture::Resize(_)))
    }

    fn screen_id(&self, center: [f64; 2]) -> u32 {
        self.screen(center)
            .as_deref()
            .map_or(0, |screen| unsafe { utterlane_hud_screen(screen) })
    }

    fn resize_from(&self, resize: Resize, pointer: [f64; 2]) -> Option<[f64; 2]> {
        let Resize {
            edge,
            frame,
            geometry,
            preferred,
            ..
        } = resize;
        let screen = self.screen(geometry.center)?;
        if unsafe { utterlane_hud_screen(&screen) } != resize.display {
            return None;
        }
        let area = dimensions(screen.visibleFrame());
        let scale = geometry.scale;
        let extra = (geometry.height - geometry.bar) * scale;
        let delta = [
            pointer[0] - resize.pointer[0],
            pointer[1] - resize.pointer[1],
        ];
        let resized = edge.resize(
            frame,
            delta,
            [MIN_BAR[0] * scale, MIN_BAR[1] * scale + extra],
            area,
        );
        let size = [
            if resized[2] == frame[2] {
                preferred[0]
            } else {
                resized[2] / scale
            },
            if resized[3] == frame[3] {
                preferred[1]
            } else {
                (resized[3] - extra) / scale
            },
        ];
        if size == preferred {
            self.geometry.set(Some(geometry));
            self.center.set(Some(geometry.center));
            self.place(geometry, 1., false);
            return None;
        }
        let output = geometry.height - geometry.output_top - INSET;
        let mut next = HudGeometry::fit(
            area,
            geometry.center,
            [resized[2] / scale, (resized[3] - extra) / scale],
            scale,
            output,
        )?;
        let width = next.width * next.scale;
        let height = next.height * next.scale;
        let x = if edge.west() {
            frame[0] + frame[2] - width
        } else {
            frame[0]
        };
        let y = if edge.north() {
            frame[1]
        } else {
            frame[1] + frame[3] - height
        };
        next.center = next.anchor([x, y, width, height]);
        self.center.set(Some(next.center));
        self.geometry.set(Some(next));
        self.place(next, 1., false);
        Some(size)
    }

    fn pointer_up(&self, event: &NSEvent) {
        let now = Instant::now();
        let p = point(unsafe { utterlane_hud_event_point(event) });
        let gesture = self.motion.borrow().gesture;
        let Some(gesture) = gesture else { return };
        match gesture {
            Gesture::Dot {
                frame, timestamp, ..
            } => {
                let inside = contains_pointer(frame, p[0], p[1]);
                let mut motion = self.motion.borrow_mut();
                // A stalled run loop can deliver down/up together after a real one-second hold.
                // Never reinterpret that queued long press as a request to record.
                let release = if event.timestamp() - timestamp >= 1. {
                    motion.dot.cancel();
                    DotRelease::Held
                } else {
                    motion.dot.release(p, inside, now)
                };
                drop(motion);
                match release {
                    DotRelease::Record if self.capture.get().allows(HudAction::Record) => {
                        self.send(HudAction::Record)
                    }
                    DotRelease::Held => self.motion.borrow_mut().linger = Some(now + LINGER),
                    _ => {}
                }
                if release == DotRelease::Record {
                    self.motion.borrow_mut().linger = Some(now + LINGER);
                } else if release == DotRelease::None && self.painted.get() == Some(0.) {
                    let mut motion = self.motion.borrow_mut();
                    if inside && motion.hovering {
                        motion.dot.hover(true, now);
                    }
                }
            }
            Gesture::Move { .. } => self.motion.borrow_mut().linger = Some(now + LINGER),
            Gesture::Resize(resize) => {
                if let Some(size) = self.resize_from(resize, p) {
                    self.commit_resize(resize.mode, size);
                }
                self.motion.borrow_mut().linger = Some(now + LINGER);
                self.layout_dirty.set(true);
            }
        }
        self.motion.borrow_mut().gesture = None;
        let _ = self.refresh(now, false);
    }

    fn cancel_gesture(&self) {
        let mut motion = self.motion.borrow_mut();
        motion.dot.cancel();
        if let Some(Gesture::Resize(resize)) = motion.gesture.take() {
            self.center.set(Some(resize.geometry.center));
        }
    }

    fn commit_resize(&self, mode: usize, size: [f64; 2]) {
        // This pending size survives the interim native redraw; the application remains the persistence owner.
        self.size.set(size);
        self.send(HudAction::Resize { mode, size });
    }

    fn send(&self, action: HudAction) {
        let _ = self.actions.send(action);
    }

    fn press(&self, tag: isize) {
        if !self.visible.get() {
            return;
        }
        match tag {
            MODE_TAG => {
                self.with_menu(|| unsafe {
                    let _: bool = msg_send![&*self.mode_menu, popUpMenuPositioningItem: Option::<&NSMenuItem>::None,
                        atLocation: NSPoint::ZERO, inView: Some(&*self.mode_button)];
                });
            }
            DOT_TAG => {
                self.motion.borrow_mut().linger = Some(Instant::now() + LINGER);
                let _ = self.refresh(Instant::now(), false);
            }
            _ if tag >= 0 => {
                if let Some((action, ..)) = BUTTONS.get(tag as usize)
                    && self.capture.get().allows(*action)
                {
                    if *action == HudAction::Hide {
                        self.dismiss(true, true);
                    }
                    self.send(*action);
                }
            }
            _ => {}
        }
    }

    fn menu_action(&self, tag: isize) {
        if !self.visible.get() {
            return;
        }
        match tag {
            -1 | -2 => self.send(HudAction::StepScale(tag == -1)),
            _ if tag >= 0 => self.send(HudAction::Mode(tag as usize)),
            _ => {}
        }
    }

    fn with_menu(&self, menu: impl FnOnce()) {
        self.motion.borrow_mut().menu_open = true;
        menu();
        let now = Instant::now();
        {
            let mut motion = self.motion.borrow_mut();
            motion.menu_open = false;
            motion.linger = Some(now + LINGER);
        }
        let _ = self.refresh(now, false);
    }
}

impl Panel {
    fn same_foreground(&self) -> bool {
        self.handle()
            .is_some_and(|handle| unsafe { utterlane_hud_same_foreground(handle) })
    }

    fn try_keyboard(&self) {
        if self.keyboard.get() != Keyboard::Pending {
            return;
        }
        if !self.same_foreground() || !self.visible.get() || !self.window.isVisible() {
            self.leave_keyboard(false, true);
            return;
        }
        if self
            .keyboard_deadline
            .get()
            .is_some_and(|at| Instant::now() >= at)
        {
            self.keyboard_failed();
            return;
        }
        if !self.is_expanded() {
            return;
        }
        self.keyboard_deadline.set(None);
        self.keyboard.set(Keyboard::Key);
        self.refuse_responder(false);
        self.window.makeKeyWindow();
        if !self.window.isKeyWindow() || !self.window.makeFirstResponder(Some(&self.grip)) {
            self.keyboard_failed();
        }
    }

    fn keyboard_failed(&self) {
        self.leave_keyboard(true, true);
        self.send(HudAction::KeyboardUnavailable);
    }

    fn refuse_responder(&self, refuse: bool) {
        for button in self.controls() {
            button.setRefusesFirstResponder(refuse);
        }
    }

    /// Tab order follows the bar: grip, the icon-only keyboard control, Record/Stop, the mode menu,
    /// then the utility band. `RefusesFirstResponder` still keeps that order passive until an
    /// explicit Keyboard control visit.
    fn controls(&self) -> impl Iterator<Item = &HudButton> {
        std::iter::once(&**self.grip)
            .chain(std::iter::once(&*self.buttons[2]))
            .chain(self.buttons[..2].iter().map(|button| &**button))
            .chain(std::iter::once(&*self.mode_button))
            .chain(self.buttons[3..].iter().map(|button| &**button))
    }

    fn leave_keyboard(&self, return_focus: bool, reshow: bool) {
        let previous = self.keyboard.replace(Keyboard::Off);
        self.keyboard_deadline.set(None);
        if previous == Keyboard::Off {
            return;
        }
        self.refuse_responder(true);
        self.ending_keyboard.set(true);
        if let Some(handle) = self.handle() {
            unsafe {
                utterlane_hud_release_focus(
                    handle,
                    return_focus,
                    reshow && self.visible.get(),
                    previous == Keyboard::Key,
                )
            };
        }
        self.ending_keyboard.set(false);
        self.motion.borrow_mut().linger = Some(Instant::now() + GRACE);
        let _ = self.refresh(Instant::now(), false);
    }

    fn cancel_keyboard(&self) {
        let menu = self.motion.borrow().menu_open;
        if !menu {
            self.leave_keyboard(true, true);
        }
    }

    fn key(&self, event: &NSEvent) -> bool {
        if !self.can_key() || !self.window.isKeyWindow() || self.motion.borrow().menu_open {
            return false;
        }
        let modifiers = event.modifierFlags();
        let shift = modifiers.contains(NSEventModifierFlags::Shift);
        if modifiers.intersects(
            NSEventModifierFlags::Control
                | NSEventModifierFlags::Option
                | NSEventModifierFlags::Command,
        ) {
            return false;
        }
        let first = self.window.firstResponder();
        let focused = |button: &HudButton| {
            first.as_deref().is_some_and(|responder| {
                let view: &objc2_app_kit::NSResponder = button;
                std::ptr::eq(view, responder)
            })
        };
        match event.keyCode() {
            53 if !shift => self.leave_keyboard(true, true),
            48 => {
                // NSWindow's ordinary key loop can include views outside the HUD or skip buttons depending on system settings.
                let controls: Vec<_> = self
                    .controls()
                    .filter(|button| !button.isHidden() && button.isEnabled())
                    .collect();
                let count = controls.len();
                if count != 0 {
                    let current = controls.iter().position(|button| focused(button));
                    let next = match (current, shift) {
                        (Some(i), true) => (i + count - 1) % count,
                        (Some(i), false) => (i + 1) % count,
                        (None, true) => count - 1,
                        (None, false) => 0,
                    };
                    self.window.makeFirstResponder(Some(controls[next]));
                }
            }
            36 | 49 | 76 if !shift => {
                if let Some(button) = self.controls().find(|button| focused(button)) {
                    if button.isEnabled() && !button.isHidden() && !event.isARepeat() {
                        unsafe {
                            button.performClick(None);
                        }
                    }
                }
            }
            109 if shift && focused(&self.grip) => {
                self.with_menu(|| unsafe {
                    let _: bool = msg_send![&*self.scale_menu, popUpMenuPositioningItem: Option::<&NSMenuItem>::None,
                        atLocation: NSPoint::ZERO, inView: Some(&*self.grip)];
                });
            }
            123..=126 if focused(&self.grip) => self.nudge(event.keyCode(), shift),
            _ => return false,
        }
        true
    }

    fn nudge(&self, key: u16, resize: bool) {
        let Some(geometry) = self.geometry.get() else {
            return;
        };
        let step = 12. * geometry.scale;
        let delta = match key {
            123 => [-step, 0.],
            124 => [step, 0.],
            125 => [0., -step],
            _ => [0., step],
        };
        if resize {
            let mode = self.mode.get();
            let handle = Resize {
                edge: if delta[0] == 0. { Edge::S } else { Edge::E },
                frame: geometry.frame(1.),
                pointer: [0.; 2],
                geometry,
                mode,
                preferred: self.size.get(),
                rows: self.output_rows(),
                display: self.screen_id(geometry.center),
            };
            if let Some(size) = self.resize_from(handle, delta) {
                self.commit_resize(mode, size);
            }
        } else {
            self.move_by(delta, [0.; 2]);
        }
        let _ = self.refresh(Instant::now(), false);
    }
}

fn button(
    mtm: MainThreadMarker,
    parent: &NSView,
    target: &ButtonTarget,
    tag: isize,
    text: &str,
    label: &str,
    id: &str,
) -> Retained<HudButton> {
    let button: Retained<HudButton> = unsafe {
        msg_send![super(mtm.alloc::<HudButton>().set_ivars(())), initWithFrame: NSRect::ZERO]
    };
    button.setTitle(&NSString::from_str(text));
    button.setTag(tag);
    button.setToolTip(Some(&NSString::from_str(label)));
    button.setRefusesFirstResponder(true);
    unsafe {
        button.setTarget(Some(target));
        button.setAction(Some(sel!(utterlaneHudPress:)));
    }
    name(&button, label, id);
    parent.addSubview(&button);
    button
}

fn name(view: &NSView, label: &str, id: &str) {
    unsafe {
        utterlane_hud_accessibility(
            view,
            Some(&NSString::from_str(label)),
            Some(&NSString::from_str(&format!("utterlane.hud.{id}"))),
            true,
        )
    };
}

fn add_menu_item(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    target: &ButtonTarget,
    label: &str,
    tag: isize,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(label),
            Some(sel!(utterlaneHudMenu:)),
            ns_string!(""),
        )
    };
    item.setTag(tag);
    unsafe { item.setTarget(Some(target)) };
    menu.addItem(&item);
    item
}

fn rect([x, y, w, h]: [f64; 4]) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}
fn dimensions(rect: NSRect) -> [f64; 4] {
    [
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    ]
}
fn point(point: NSPoint) -> [f64; 2] {
    [point.x, point.y]
}
