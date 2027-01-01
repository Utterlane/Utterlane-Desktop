//! HUD geometry uses desktop logical units. Iced widget units are additionally divided by the user's HUD zoom; monitor DPI is handled by the window backend.
use super::{App, Message};
use iced::{Element, Point, Rectangle, Size, Task, Vector, keyboard, mouse, window};
use std::time::{Duration, Instant};

mod finishing;
mod keyboard_control;
pub(crate) use keyboard_control::KeyboardVisit;
mod motion;
use motion::{DOT_SIDE, Morph, Pointer, Press};
pub(super) use finishing::Finishing;
pub(crate) use finishing::{FinishingDisplay, Take, percentage};
mod view;
mod waveform;
pub(crate) use view::view;

pub(crate) fn format_recording_time(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}min {}s", seconds / 60, seconds % 60),
        3600..86_400 => format!("{}h {}min", seconds / 3600, seconds / 60 % 60),
        _ => format!("{}d {}h", seconds / 86_400, seconds / 3600 % 24),
    }
}

#[cfg(test)]
#[test]
fn recording_clock_uses_two_units_and_supports_days() {
    for (seconds, expected) in [
        (0, "0s"), (30, "30s"), (59, "59s"), (60, "1min 0s"), (90, "1min 30s"),
        (3599, "59min 59s"), (3600, "1h 0min"), (5407, "1h 30min"),
        (86_399, "23h 59min"), (86_400, "1d 0h"), (93_600, "1d 2h"),
        (8_640_000, "100d 0h"),
    ] {
        assert_eq!(format_recording_time(seconds), expected);
    }
}
#[cfg(test)]
mod tests;

const GRIP: &str = "floating-controls-grip";
pub(super) const MODE_ID: &str = "floating-controls-mode";
/// The icon-only keyboard control keeps an explicit named tab stop between the grip and Record.
const KEYBOARD: &str = "floating-controls-keyboard";
const SCALE_UP: &str = "floating-controls-scale-up";
const SCALE_DOWN: &str = "floating-controls-scale-down";
pub(super) const MESSAGE_ID: &str = "floating-controls-message";
pub(super) const SCALE_MENU_HEIGHT: f32 = 68.;
/// Seed heights for the inline message menu; its measured output refines them.
pub(super) const MESSAGE_MENU_HEIGHT: f32 = 56.;
pub(super) const MESSAGE_MENU_ERROR_HEIGHT: f32 = 96.;
pub(super) const MESSAGE_MENU_COPIED_HEIGHT: f32 = 40.;
pub(super) const FOCUS_SCOPE: &str = "floating-controls-scope";
pub(super) const SETTINGS_ID: &str = "floating-controls-settings";
pub(super) const RECORD_ID: &str = "floating-controls-record";
pub(super) const CANCEL_ID: &str = "floating-controls-cancel";
const GRACE: Duration = Duration::from_millis(350);
// A resting dot waits briefly so pointer travel across it does not flash the HUD.
const HOVER_DELAY: Duration = Duration::from_millis(115);

#[derive(Clone, Copy, Debug)]
pub(crate) enum Event {
    Hover(bool),
    Pulse,
    Keyboard(bool),
    Reveal,
    Show,
    CaptureReveal,
    Ready,
    Moved(Point),
    Rescaled,
    Release,
    StartMove,
    StartResize(window::Direction),
    DotPress(Pointer, Point),
    DotMotion(Pointer, Point),
    DotUp(Pointer, Option<Point>),
    #[cfg(windows)]
    DotCapture(Instant, bool),
    Nudge(Vector, bool),
    Output(f32),
    ToggleModes,
    Mode(&'static str),
    CancelRecording,
    CancelHover(bool),
    ToggleScaleMenu(bool),
    DismissScaleMenu,
    /// Close both HUD menus without disturbing capture or placement.
    DismissMenus,
    StepScale(bool),
    Area(Option<Rectangle>, bool),
}

#[derive(Clone, Copy, Debug)]
enum Gesture {
    Move,
    Resize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    rect: Rectangle,
    scale: f32,
    bar: f32,
    collapsed: bool,
    reveal: f32,
}

pub(super) struct State {
    bars: [Size; 2],
    area: Option<Rectangle>,
    anchor: Option<Point>,
    current: Option<Frame>,
    actual_origin: Option<Point>,
    pub(super) ready: bool,
    hover_since: Option<Instant>,
    force_expand: bool,
    keyboard: bool,
    keyboard_visit: Option<KeyboardVisit>,
    focus_grip_when_open: bool,
    gesture: Option<Gesture>,
    gesture_last: Instant,
    dot_press: Option<Press>,
    #[cfg(windows)]
    capture_probe: Option<Instant>,
    morph: Morph,
    pub(super) linger_until: Instant,
    next_area: Instant,
    querying: bool,
    pub(super) output: f32,
    modes: bool,
    pub(super) scale_menu: bool,
    finishing: bool,
    pub(super) cancel_hover: bool,
}

impl Default for State {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            bars: [Size::new(400., 40.), Size::new(540., 40.)],
            area: None,
            anchor: None,
            current: None,
            actual_origin: None,
            ready: false,
            hover_since: None,
            force_expand: false,
            keyboard: false,
            keyboard_visit: None,
            focus_grip_when_open: false,
            gesture: None,
            gesture_last: now,
            dot_press: None,
            #[cfg(windows)]
            capture_probe: None,
            morph: Morph::default(),
            linger_until: now,
            next_area: now,
            querying: false,
            output: 0.,
            modes: false,
            scale_menu: false,
            finishing: false,
            cancel_hover: false,
        }
    }
}

impl State {
    pub(super) fn reopen(&mut self) {
        // Retain the user's placement, mode-specific sizes, expansion intent and
        // in-flight finishing state across a window recreation. The live caption,
        // meter and take are projected by the app onto the new surface.
        let anchor = self.anchor;
        let area = self.area;
        let bars = self.bars;
        let finishing = self.finishing;
        let force_expand = self.force_expand;
        let linger_until = self.linger_until;
        *self = Self {
            anchor,
            area,
            bars,
            finishing,
            force_expand,
            linger_until: linger_until.max(Instant::now() + Duration::from_millis(1800)),
            ..Self::default()
        };
    }
    pub(super) fn keyboard_controlled(&self) -> bool {
        self.keyboard || self.keyboard_visit.is_some()
    }
    pub(super) fn catalog(&mut self, queue: &[super::Row]) {
        self.finishing = queue.iter().any(|(id, _, stage)| {
            id.starts_with("take-") && matches!(stage.as_str(), "Transcribing locally" | "Queued")
        });
    }
    pub(super) fn initial_window(&self, lecture: bool, scale: f32, output: f32) -> (Size, window::Position) {
        let f = self.frame(lecture, scale, output, false);
        // An anchor is already a user-chosen screen point. The work area is only
        // needed for clamping, not for deciding whether a specific position exists.
        let position = if self.anchor.is_some() {
            window::Position::Specific(f.rect.position())
        } else {
            window::Position::Default
        };
        (f.rect.size(), position)
    }
    fn should_collapse(&self, now: Instant, enabled: bool, busy: bool) -> bool {
        if !enabled || busy || self.keyboard || self.gesture.is_some() {
            return false;
        }
        if let Some(press) = self.dot_press {
            return !press.hold_ready(now);
        }
        if let Some(since) = self.hover_since {
            return self.current.is_some_and(|frame| frame.collapsed)
                && now.saturating_duration_since(since) < HOVER_DELAY;
        }
        now >= self.linger_until
    }
    fn frame(&self, lecture: bool, preferred: f32, output: f32, collapsed: bool) -> Frame {
        // The bar carries every top-row control, so only transient output adds height below it.
        let mut scale = preferred;
        let mut size = self.bars[usize::from(lecture)];
        if let Some(work) = self.area {
            scale = scale.min(work.width / 260.).min(work.height / 200.);
            size.width = size.width.min(work.width / scale);
            size.height = size.height.min((work.height / scale - output).max(40.));
        }
        let bar = size.height;
        let line = size.height * scale;
        size.width *= scale;
        size.height = if collapsed {
            DOT_SIDE * scale
        } else {
            (bar + output) * scale
        };
        let mut center = self.anchor.unwrap_or_else(|| {
            self.area.map_or(Point::ORIGIN, |w| {
                Point::new(w.center_x(), w.y + (w.height - 80.).max(w.height * 0.5))
            })
        });
        if let Some(w) = self.area.filter(|_| !self.dot_press.is_some_and(|press| press.crossed_slop() && press.hold_ready(Instant::now()))) {
            size.height = size.height.min(w.height);
            center.x = center.x.clamp(
                w.x + size.width / 2.,
                (w.x + w.width - size.width / 2.).max(w.x + size.width / 2.),
            );
            let half = if collapsed { size.height / 2. } else { line / 2. };
            let min = w.y + half;
            center.y = center
                .y
                .clamp(min, (w.y + w.height - size.height + half).max(min));
        }
        let rect = if collapsed {
            let side = DOT_SIDE * scale;
            Rectangle {
                x: center.x - side / 2.,
                y: center.y - side / 2.,
                width: side,
                height: side,
            }
        } else {
            Rectangle {
                x: center.x - size.width / 2.,
                y: center.y - line / 2.,
                width: size.width,
                height: size.height,
            }
        };
        Frame {
            rect,
            scale,
            bar,
            collapsed,
            reveal: if collapsed { 0. } else { 1. },
        }
    }
    fn scale(&self) -> f32 {
        self.current.map_or(1., |f| f.scale)
    }
    fn center_at(&mut self, pos: Point) {
        if let Some(f) = self.current {
            let half = motion::mix(DOT_SIDE, f.bar, f.reveal) * f.scale / 2.;
            self.anchor = Some(Point::new(pos.x + f.rect.width / 2., pos.y + half));
        }
    }

}

pub(super) fn theme(dark: bool) -> iced::Theme {
    use std::sync::LazyLock;
    fn make(dark: bool) -> iced::Theme {
        let base = crate::workspace::theme(dark);
        iced::Theme::custom_with_fn(
            if dark { "HUD dark" } else { "HUD light" },
            base.palette(),
            |_| {
                let mut palette = *base.extended_palette();
                palette.background.base.color = iced::Color::TRANSPARENT;
                palette
            },
        )
    }
    static LIGHT: LazyLock<iced::Theme> = LazyLock::new(|| make(false));
    static DARK: LazyLock<iced::Theme> = LazyLock::new(|| make(true));
    if dark { DARK.clone() } else { LIGHT.clone() }
}

impl App {
    pub(super) fn recording_elapsed(&self) -> Option<String> {
        self.recording_started.map(|start| format_recording_time(start.elapsed().as_secs()))
    }

    pub(super) fn recording_clock_visible(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.mac_hud_visible();
        #[cfg(target_os = "linux")]
        if self.gnome_hud.visible() {
            return true;
        }
        #[cfg(not(target_os = "macos"))]
        self.hud.is_some()
    }

    pub(super) fn hud_poll_period(&self) -> Option<Duration> {
        #[cfg(target_os = "macos")]
        if self
            .mac_hud
            .as_ref()
            .is_some_and(super::mac_hud::FloatingPanel::intended_visible)
        {
            // The AppKit panel has no Iced window id and its snapshot is event
            // driven. Keep one bounded tick so the panel's own level audit runs
            // while an idle HUD is intended to be visible.
            return Some(Duration::from_secs(3));
        }
        if self.hud.is_none() || !self.hud_state.ready {
            return None;
        }
        let state = &self.hud_state;
        let now = Instant::now();
        if state.gesture.is_some()
            || state.linger_until > now
        {
            Some(Duration::from_millis(60))
        } else {
            // Even on an otherwise idle HUD, recheck the monitor occasionally for changes without a move or DPI event.
            Some(Duration::from_secs(3))
        }
    }

    pub(super) fn hud_motion_period(&self) -> Option<Duration> {
        let state = &self.hud_state;
        if self.hud.is_none() || !state.ready {
            return None;
        }
        if state.morph.moving() {
            return Some(Duration::from_millis(16));
        }
        #[cfg(windows)]
        if state.dot_press.is_some_and(|press| press.pointer == Pointer::Mouse && press.hold_ready(Instant::now())) {
            return Some(Duration::from_millis(100));
        }
        let waiting = state.current.is_some_and(|frame| frame.collapsed)
            && (state.dot_press.is_some() || state.hover_since.is_some());
        waiting.then_some(Duration::from_millis(25))
    }

    pub(super) fn hud_scale(&self) -> f32 {
        self.hud_state
            .current
            .map_or_else(|| self.prefs.hud_scale(), |f| f.scale)
    }

    pub(super) fn hud_opening_status(&self) -> Option<&str> {
        (self.workspace.can_stop && !self.workspace.active)
            .then_some(self.workspace.capture_status.as_str())
            .filter(|status| !status.is_empty())
    }

    pub(super) fn hud_has_output(&self) -> bool {
        self.workspace.discard_warning.is_some()
            || self.hud_finishing.visible(self.workspace.can_stop).and_then(|take| take.reason()).is_some()
            || self.hud_caption().is_some()
            || self.hud_opening_status().is_some()
            || (self.workspace.active && !self.caption_status.is_empty())
            || (self.workspace.active && self.speaker_caption.is_some())
            || self.warning.is_some()
            || self.reminder.is_some()
            || !self.overlaps.is_empty()
            || self.hud_state.modes
            || self.hud_message_menu().is_some()
            || self.capture_interruption().is_some()
            || self.capture_route_warning().is_some()
    }

    pub(super) fn hud_message_menu(&self) -> Option<&super::MessageMenu> {
        self.message_menu
            .as_ref()
            .filter(|menu| menu.surface == super::MenuSurface::Hud)
    }

    pub(super) fn hud_message_menu_height(&self) -> f32 {
        self.hud_message_menu().map_or(0., |menu| {
            if menu.copied {
                MESSAGE_MENU_COPIED_HEIGHT
            } else if menu.error.is_some() {
                MESSAGE_MENU_ERROR_HEIGHT
            } else {
                MESSAGE_MENU_HEIGHT
            }
        })
    }

    pub(super) fn hud_caption(&self) -> Option<&str> {
        let caption = match self.hud_finishing.visible(self.workspace.can_stop) {
            Some(take) => take.caption.as_str(),
            None if self.workspace.active => self.caption.as_str(),
            None => return None,
        };
        (!caption.trim().is_empty()).then_some(caption)
    }

    pub(super) fn sync_hud(&mut self) -> Task<Message> {
        self.sync_hud_at(Instant::now())
    }

    fn sync_hud_at(&mut self, now: Instant) -> Task<Message> {
        #[cfg(windows)]
        self.sync_discard_key();
        let Some(id) = self.hud else {
            return Task::none();
        };
        if !self.hud_state.ready {
            return Task::none();
        }
        let force_expand = std::mem::take(&mut self.hud_state.force_expand);
        let mut output = if self.hud_has_output() {
            self.hud_state.output.max(24.)
        } else {
            0.
        };
        if self.hud_state.scale_menu {
            output += SCALE_MENU_HEIGHT;
        }
        output += self.hud_message_menu_height();
        let pref = self.prefs.hud_scale();
        let busy = self.workspace.can_stop
            || self.hud_state.finishing
            || self.hud_finishing.visible(self.workspace.can_stop).is_some()
            || self.reminder.is_some()
            || !self.overlaps.is_empty()
            || self.hud_state.modes
            || self.hud_state.scale_menu
            || self.hud_message_menu().is_some()
            || self.capture_interruption().is_some();
        let s = &mut self.hud_state;
        let mut tasks = Vec::new();
        #[cfg(windows)]
        if let Some(press) = s.dot_press.filter(|press| press.capture_probe(now))
            && s.capture_probe != Some(press.started())
        {
            use iced::window::raw_window_handle::RawWindowHandle;
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture;
            let started = press.started();
            s.capture_probe = Some(started);
            tasks.push(window::run(id, |window| {
                let Ok(handle) = window.window_handle() else { return false; };
                let RawWindowHandle::Win32(native) = handle.as_raw() else { return false; };
                // The window task runs on the same thread that owns Winit's mouse capture.
                unsafe { GetCapture() == native.hwnd.get() as _ }
            }).map(move |captured| Message::HudEvent(id, Event::DotCapture(started, captured))));
        }
        if s.gesture.is_some() {
            if now.duration_since(s.gesture_last) < Duration::from_millis(500) {
                return Task::none();
            }
            s.gesture = None;
            s.dot_press = None;
            s.linger_until = now + GRACE;
            // Re-query before clamping: the drag may have crossed a monitor seam.
            s.next_area = now;
        }
        if !s.querying && now >= s.next_area {
            s.querying = true;
            s.next_area = now + Duration::from_secs(3);
            tasks.push(
                window::run(id, |w| {
                    let area = platform_actions::hud_work_area(w)
                        .ok()
                        .filter(|a| a.iter().all(|n| n.is_finite()) && a[2] > 0. && a[3] > 0.)
                        .map(|[x, y, width, height]| Rectangle {
                            x,
                            y,
                            width,
                            height,
                        });
                    // Audit the top-most band on the existing three-second monitor
                    // poll. A read is cheap and a write happens only after an actual
                    // loss; this catches resume, monitor hotplug and shell restarts
                    // without a separate timer or a tight loop. A refusal is retried
                    // on the next poll; two consecutive losses make the next
                    // explicit Show recreate the surface.
                    let on_top = match platform_actions::hud_presence(w) {
                        Ok(platform_actions::HudPresence::Visible(platform_actions::HudTopMost::Asserted))
                        | Ok(platform_actions::HudPresence::Visible(platform_actions::HudTopMost::Unknown)) => true,
                        Ok(platform_actions::HudPresence::Hidden)
                        | Ok(platform_actions::HudPresence::Visible(_))
                        | Ok(platform_actions::HudPresence::Missing) => {
                            let _ = platform_actions::ensure_hud_visible_on_top(w);
                            false
                        }
                        Err(_) => false,
                    };
                    (area, on_top)
                })
                .map(move |(area, on_top)| Message::HudEvent(id, Event::Area(area, on_top))),
            );
        }
        // A monitor query can finish after the whole reveal. Advance an in-flight transition on the last known geometry and clamp again on reply.
        if s.querying && !force_expand && !s.morph.moving() {
            return Task::batch(tasks);
        }
        let old = s.current;
        let collapsed = !force_expand && s.should_collapse(now, self.prefs.collapse_hud(), busy);
        let reveal = s.morph.at(now, !collapsed, old.is_some());
        let lecture = self.workspace.mode == "Lecture";
        let mut new = s.frame(lecture, pref, output, false);
        if reveal < 1. {
            let dot = s.frame(lecture, pref, 0., true);
            new.rect = motion::between(dot.rect, new.rect, reveal);
        }
        new.reveal = reveal;
        new.collapsed = collapsed;
        if old != Some(new) {
            s.current = Some(new);
            let full = !collapsed && reveal == 1.;
            if old.is_none_or(|f| f.scale != new.scale || (!f.collapsed && f.reveal == 1.) != full) {
                let min = if full { Size::new(260., 40.) } else { Size::new(DOT_SIDE.min(40.), DOT_SIDE.min(40.)) };
                tasks.push(window::set_min_size(id, Some(min)).chain(window::resize(
                    id,
                    Size::new(new.rect.width / new.scale, new.rect.height / new.scale),
                )));
            } else if old.is_none_or(|f| f.rect.size() != new.rect.size()) {
                tasks.push(window::resize(
                    id,
                    Size::new(new.rect.width / new.scale, new.rect.height / new.scale),
                ));
            }
            if s.area.is_some() && old.is_none_or(|f| f.rect.position() != new.rect.position()) {
                tasks.push(window::move_to(id, new.rect.position()));
            }
            if s.area.is_some() && s.anchor.is_none() {
                s.center_at(new.rect.position());
            }
        }
        if reveal == 1. && std::mem::take(&mut s.focus_grip_when_open) {
            tasks.push(iced::widget::operation::focus(GRIP));
        }
        Task::batch(tasks)
    }

    #[cfg(windows)]
    pub(super) fn sync_discard_key(&mut self) {
        let binding = super::discard::virtual_key(self.prefs.discard_key()).zip(self.capture_generation)
            .filter(|_| self.hud.is_some() && self.hud_state.ready && !self.quitting);
        if let Some(platform) = self.runtime.as_mut().and_then(|runtime| runtime.platform.as_mut())
            && platform.watch_recording_discard(binding).is_err()
        {
            self.platform_notice = "Could not update the global recording discard shortcut.".into();
        }
    }

    pub(super) fn hud_event(&mut self, id: window::Id, event: Event) -> Task<Message> {
        if self.hud != Some(id) {
            return Task::none();
        }
        let now = Instant::now();
        let cancel_armed = self.hud_cancel_armed();
        let s = &mut self.hud_state;
        let mut release_hud_cancel = false;
        match event {
            Event::Pulse => {}
            Event::Ready => {
                s.ready = true;
            }
            Event::Show => {
                s.linger_until = now + Duration::from_millis(1800);
                s.hover_since = None;
            }
            Event::CaptureReveal => {
                s.linger_until = now + Duration::from_millis(1800);
                s.hover_since = None;
                s.force_expand = true;
            }
            Event::Hover(inside) => {
                if inside {
                    s.hover_since.get_or_insert(now);
                } else {
                    s.hover_since = None;
                    s.cancel_hover = false;
                    if cancel_armed {
                        release_hud_cancel = true;
                    }
                    if s.current.is_none_or(|frame| !frame.collapsed) {
                        s.linger_until = s.linger_until.max(now + GRACE);
                    }
                    s.scale_menu = false;
                    if self.message_menu.as_ref().is_some_and(|menu| menu.surface == super::MenuSurface::Hud) {
                        self.message_menu = None;
                    }
                }
            }
            Event::Keyboard(focused) => {
                if !focused && let Some(visit) = s.keyboard_visit.clone() {
                    // X11 also emits FocusOut for a temporary keyboard grab. Only a native change of the focus target ends the visit.
                    return visit.check_on_focus_out(id);
                }
                s.keyboard = focused;
                s.linger_until = now + GRACE;
                if !focused {
                    s.focus_grip_when_open = false;
                    s.scale_menu = false;
                }
            }
            Event::Reveal => {
                s.dot_press = None;
                s.linger_until = now + Duration::from_millis(1800);
                s.hover_since = None;
                if s.current.is_some_and(|f| f.collapsed) {
                    s.keyboard = true;
                }
                s.focus_grip_when_open = true;
            }
            Event::Area(area, on_top) => {
                s.querying = false;
                s.area = area;
                if on_top {
                    self.hud_top_most_failures = 0;
                    self.hud_top_most_lost = false;
                } else {
                    self.hud_top_most_failures =
                        self.hud_top_most_failures.saturating_add(1);
                    if self.hud_top_most_failures >= 2 {
                        // Keep the live surface and take for an explicit Show;
                        // that click is the evidence needed to recreate it once.
                        self.hud_top_most_lost = true;
                    }
                }
            }
            Event::Moved(pos) => {
                let actual = Point::new(pos.x * s.scale(), pos.y * s.scale());
                s.actual_origin = Some(actual);
                if s.gesture.is_some() {
                    s.gesture_last = now;
                    s.center_at(actual);
                    if let Some(f) = &mut s.current {
                        f.rect.x = actual.x;
                        f.rect.y = actual.y;
                    }
                    s.next_area = now;
                }
            }
            Event::Rescaled => {
                s.next_area = now;
            }
            Event::DotPress(pointer, point) => {
                if s.dot_press.is_none() && s.current.is_some_and(|frame| frame.collapsed && frame.reveal == 0.) {
                    s.dot_press = Some(Press::new(pointer, now, point));
                    s.keyboard = false;
                }
            }
            Event::DotMotion(pointer, point) => {
                if let Some(press) = s.dot_press.as_mut().filter(|press| press.pointer == pointer) {
                    let delta = press.moved(point);
                    if press.hold_ready(now) && press.crossed_slop() && let Some(anchor) = &mut s.anchor {
                        *anchor = *anchor + delta;
                    }
                }
            }
            Event::DotUp(pointer, point) => {
                if let Some(mut press) = s.dot_press.filter(|press| press.pointer == pointer) {
                    s.dot_press = None;
                    if let Some(point) = point {
                        press.moved(point);
                    }
                    let tap = press.tap(now, point.is_some());
                    if tap || press.hold_ready(now) || (point.is_some() && press.held(now)) {
                        s.linger_until = now + Duration::from_millis(1800);
                    } else {
                        s.hover_since = None;
                    }
                    if press.crossed_slop() && press.hold_ready(now) {
                        // The drag can cross displays. Resolve the monitor from the moved window before applying its clamp.
                        s.next_area = now;
                    }
                    if tap && self.workspace.can_start {
                        self.send(super::Request::StartFrom(super::CaptureOrigin::Hud));
                    }
                }
            }
            #[cfg(windows)]
            Event::DotCapture(started, captured) => {
                if s.capture_probe == Some(started) {
                    s.capture_probe = None;
                }
                if let Some(press) = s.dot_press.as_mut().filter(|press| press.started() == started) {
                    if captured {
                        press.confirm_capture(now);
                    } else {
                        if press.hold_ready(now) {
                            s.linger_until = now + GRACE;
                            s.next_area = now;
                        }
                        s.dot_press = None;
                        s.hover_since = None;
                    }
                }
            }
            Event::Release => {
                if s.gesture.is_some() {
                    s.linger_until = s.linger_until.max(now + GRACE);
                }
                // Allow terminal native Moved/Resized notifications to arrive after the button release.
            }
            Event::StartMove | Event::StartResize(_) => {
                s.keyboard = false;
                s.scale_menu = false;
                if self.message_menu.as_ref().is_some_and(|menu| menu.surface == super::MenuSurface::Hud) {
                    self.message_menu = None;
                }
                s.gesture_last = now;
                if let Event::StartResize(dir) = event {
                    s.gesture = Some(Gesture::Resize);
                    return window::drag_resize(id, dir);
                }
                s.gesture = Some(Gesture::Move);
                return window::drag(id);
            }
            Event::Nudge(step, resize) => {
                s.keyboard = true;
                if resize {
                    let bar = &mut s.bars[usize::from(self.workspace.mode == "Lecture")];
                    *bar = Size::new(
                        (bar.width + step.x).max(260.),
                        (bar.height + step.y).max(40.),
                    );
                } else if let Some(center) = &mut s.anchor {
                    *center = *center + step;
                }
            }
            Event::Output(h) => {
                if h.is_finite() {
                    s.output = h.ceil();
                }
            }
            Event::ToggleModes => {
                s.scale_menu = false;
                if self.message_menu.as_ref().is_some_and(|menu| menu.surface == super::MenuSurface::Hud) {
                    self.message_menu = None;
                }
                s.modes = !s.modes;
            }
            Event::Mode(mode) => {
                s.modes = false;
                if self.message_menu.as_ref().is_some_and(|menu| menu.surface == super::MenuSurface::Hud) {
                    self.message_menu = None;
                }
                if hud_core::live_modes::switch_block_reason(
                    &self.workspace.mode,
                    mode,
                    self.workspace.can_stop,
                )
                .is_none()
                    && self.workspace.mode != mode
                {
                    return self.workspace_action(super::Action::Mode(mode.into()));
                }
            }
            Event::CancelRecording => {
                s.modes = false;
                if let Some(generation) = self.capture_generation {
                    return self.hud_cancel_pressed(generation, now);
                }
                return self.sync_hud();
            }
            Event::CancelHover(inside) => {
                s.cancel_hover = inside && self.workspace.can_stop;
                if !inside && cancel_armed {
                    release_hud_cancel = true;
                }
            }
            Event::ToggleScaleMenu(keyboard) => {
                s.scale_menu = !s.scale_menu;
                s.modes = false;
                if self.message_menu.as_ref().is_some_and(|menu| menu.surface == super::MenuSurface::Hud) {
                    self.message_menu = None;
                }
                if keyboard {
                    let target = if !s.scale_menu {
                        GRIP
                    } else if self.prefs.next_hud_scale(true).is_some() {
                        SCALE_UP
                    } else {
                        SCALE_DOWN
                    };
                    return self.sync_hud().chain(iced::widget::operation::focus(target));
                }
            }
            Event::DismissScaleMenu => {
                s.scale_menu = false;
            }
            Event::DismissMenus => {
                s.scale_menu = false;
                s.modes = false;
                if self.message_menu.as_ref().is_some_and(|menu| menu.surface == super::MenuSurface::Hud) {
                    self.message_menu = None;
                }
            }
            Event::StepScale(increase) => {
                if !s.scale_menu {
                    return Task::none();
                }
                s.scale_menu = false;
                s.linger_until = now + GRACE;
                let keyboard = s.keyboard;
                let changed = self.step_hud_scale(increase);
                let task = Task::batch([changed, self.sync_hud()]);
                return if keyboard {
                    task.chain(iced::widget::operation::focus(GRIP))
                } else {
                    task
                };
            }
        }
        if release_hud_cancel {
            self.clear_hud_cancel_prompt();
        }
        let ensure = if matches!(
            event,
            Event::Show | Event::CaptureReveal | Event::Reveal
        ) {
            Self::ensure_hud_top_most(id)
        } else {
            Task::none()
        };
        self.sync_hud().chain(ensure)
    }

    pub(super) fn hud_cancel_armed(&self) -> bool {
        self.capture_generation.is_some()
            && self.workspace.can_stop
            && self.hud_cancel_confirmation.deadline().is_some()
    }

    /// Ask the desktop to put an existing HUD in front. The platform adapter
    /// reports when it cannot re-assert and the app must recreate the window.
    fn ensure_hud_top_most(id: window::Id) -> Task<Message> {
        #[cfg(any(windows, target_os = "linux"))]
        return window::run(id, |w| {
            platform_actions::ensure_hud_visible_on_top(w).map_err(|error| error.to_string())
        })
        .map(move |result| Message::HudEnsure(id, result));
        #[cfg(not(any(windows, target_os = "linux")))]
        return Task::none();
    }

    pub(super) fn hud_resized(&mut self, size: Size) {
        let s = &mut self.hud_state;
        if let Some(f) = &mut s.current
            && matches!(s.gesture, Some(Gesture::Resize))
            && !f.collapsed
        {
            let output = f.rect.height / f.scale - f.bar;
            let bar = Size::new(size.width.max(260.), (size.height - output).max(40.));
            s.bars[usize::from(self.workspace.mode == "Lecture")] = bar;
            f.bar = bar.height;
            f.rect.width = size.width * f.scale;
            f.rect.height = size.height * f.scale;
            let pos = f.rect.position();
            s.center_at(pos);
            s.gesture_last = Instant::now();
        }
    }
    pub(super) fn hud_key(
        &mut self,
        id: window::Id,
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
    ) -> Option<Task<Message>> {
        use keyboard::key::Named;
        if self.hud != Some(id) {
            return None;
        }
        let keyboard::Key::Named(key) = key else {
            return None;
        };
        self.hud_state.keyboard = true;
        if self.hud_state.current.is_some_and(|f| f.collapsed)
            && matches!(key, Named::Tab | Named::Enter | Named::Space)
        {
            return Some(self.hud_event(id, Event::Reveal));
        }
        if mods.control() || mods.alt() || mods.logo() {
            return None;
        }
        if *key == Named::Tab && self.hud_state.keyboard_visit.is_some() {
            use iced::advanced::widget::{Id, operate, operation};
            let scope = Id::from(FOCUS_SCOPE);
            return Some(if mods.shift() {
                operate(operation::scope(scope, operation::focusable::focus_previous()))
            } else {
                operate(operation::scope(scope, operation::focusable::focus_next()))
            });
        }
        if *key == Named::ContextMenu || (*key == Named::F10 && mods.shift()) {
            return Some(iced::widget::operation::is_focused(GRIP).then(move |focused| {
                if focused {
                    Task::done(Message::HudEvent(id, Event::ToggleScaleMenu(true)))
                } else {
                    Task::none()
                }
            }));
        }
        let step = match key {
            Named::ArrowUp => Vector::new(0., -12.),
            Named::ArrowDown => Vector::new(0., 12.),
            Named::ArrowLeft => Vector::new(-12., 0.),
            Named::ArrowRight => Vector::new(12., 0.),
            _ => return None,
        };
        Some(
            iced::widget::operation::is_focused(GRIP).then(move |focused| {
                if focused {
                    Task::done(Message::HudEvent(id, Event::Nudge(step, mods.shift())))
                } else {
                    Task::none()
                }
            }),
        )
    }

    pub(super) fn dismiss_hud_scale_menu(&mut self, id: window::Id) -> Option<Task<Message>> {
        (self.hud == Some(id) && self.hud_state.scale_menu).then(|| {
            self.hud_event(id, Event::DismissScaleMenu)
                .chain(iced::widget::operation::focus(GRIP))
        })
    }

    pub(super) fn dismiss_hud_modes(&mut self, id: window::Id) -> Option<Task<Message>> {
        (self.hud == Some(id) && self.hud_state.modes).then(|| {
            self.hud_event(id, Event::DismissMenus)
                .chain(iced::widget::operation::focus(MODE_ID))
        })
    }
}
