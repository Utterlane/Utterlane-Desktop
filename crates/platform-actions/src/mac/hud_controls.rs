use hud_core::{Frame, VISIBLE, Waveform};
use std::time::{Duration, Instant};

/// A HUD press has a fixed meaning. In particular, dispatch Stop as Stop even if the take ends before the workspace receives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HudAction {
    Record,
    Stop,
    CancelRecording,
    CancelRecordingDisarm,
    Recents,
    Settings,
    Restore,
    Hide,
    StepScale(bool),
    KeyboardControl,
    KeyboardUnavailable,
    Mode(usize),
    Resize { mode: usize, size: [f64; 2] },
}

/// Set from the controller's current snapshot; the panel never infers a recording state from a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudCaptureState {
    Unavailable,
    Idle,
    Opening,
    Recording,
}

impl HudCaptureState {
    /// Map the controller snapshot without treating an opening capture as an
    /// active recording. Opening still owns Stop and Cancel until the first PCM.
    pub const fn from_workspace(active: bool, can_stop: bool, can_start: bool) -> Self {
        if active {
            Self::Recording
        } else if can_stop {
            Self::Opening
        } else if can_start {
            Self::Idle
        } else {
            Self::Unavailable
        }
    }

    pub(super) const fn has_take(self) -> bool {
        matches!(self, Self::Opening | Self::Recording)
    }

    pub(super) const fn is_recording(self) -> bool {
        matches!(self, Self::Recording)
    }

    pub(super) fn allows(self, action: HudAction) -> bool {
        match action {
            HudAction::Record => self == Self::Idle,
            HudAction::Stop | HudAction::CancelRecording => self.has_take(),
            _ => true,
        }
    }
}

pub(super) fn announcement<'a>(
    capture: HudCaptureState,
    finishing: bool,
    status: &'a str,
    warning: Option<&'a str>,
) -> &'a str {
    if capture != HudCaptureState::Recording {
        return if finishing {
            "Transcribing"
        } else if capture == HudCaptureState::Idle {
            "Floating controls ready"
        } else if capture == HudCaptureState::Opening {
            if status.trim().is_empty() {
                "Opening audio input"
            } else {
                status
            }
        } else {
            "Recording unavailable"
        };
    }
    if let Some(warning) = warning
        && warning.starts_with("Click again to cancel recording")
    {
        return warning;
    }
    let status = status.strip_prefix("Draft caption · ").unwrap_or(status);
    if status.starts_with("Preparing live") {
        "Preparing live recognition"
    } else if status.starts_with("Live recognition failed")
        || status.starts_with("Live captions unavailable")
        || status.starts_with("Captions unavailable")
    {
        "Live recognition unavailable"
    } else if status.starts_with("Listening for a caption")
        || status.starts_with("Recognizing a local segment")
        || status.starts_with("Live captions ·")
    {
        // Segment starts and quiet gaps alternate throughout a take, so share one speech announcement.
        "Recording · Live recognition"
    } else {
        "Recording controls active"
    }
}

/// AppKit points, positive y upwards. Assign a shared edge to the display whose top or left edge it is, including the very top row of the desktop.
pub(super) fn contains_pointer([left, bottom, width, height]: [f64; 4], x: f64, y: f64) -> bool {
    left <= x && x < left + width && bottom < y && y <= bottom + height
}

pub(super) const GAP: f64 = 6.0;

pub(super) const DOT: f64 = 44.;
pub(super) const HOVER: Duration = Duration::from_millis(115);
const HOLD: Duration = Duration::from_secs(1);
pub(super) const GRACE: Duration = Duration::from_millis(350);
pub(super) const LINGER: Duration = Duration::from_millis(1800);
pub(super) const FRAME: Duration = Duration::from_micros(16_667);

/// Sample the shared envelope at the same three-point column pitch as the Iced HUD.
pub(super) fn waveform_columns(
    frame: Frame<'_>,
    width: f32,
) -> impl Iterator<Item = (f32, f32)> + '_ {
    let columns = (width / 3.) as usize;
    let step = width / VISIBLE.min(columns).max(1) as f32;
    (0..columns).filter_map(move |index| {
        let from_right = index as f32 * 3.;
        frame
            .level_at_x(from_right, step)
            .map(|level| (width - 1. - from_right, level))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edge {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

impl Edge {
    pub(super) fn at([w, h]: [f64; 2], [x, y]: [f64; 2]) -> Option<Self> {
        if x < 0. || y < 0. || x >= w || y >= h {
            return None;
        }
        let west = x < 10.;
        let east = x >= w - 10.;
        let south = y < 10.;
        let north = y >= h - 10.;
        match (west, east, south, north) {
            (true, _, _, true) => Some(Self::NW),
            (_, true, _, true) => Some(Self::NE),
            (true, _, true, _) => Some(Self::SW),
            (_, true, true, _) => Some(Self::SE),
            _ if x < 6. => Some(Self::W),
            _ if x >= w - 6. => Some(Self::E),
            _ if y < 6. => Some(Self::S),
            _ if y >= h - 6. => Some(Self::N),
            _ => None,
        }
    }

    pub(super) fn west(self) -> bool {
        matches!(self, Self::W | Self::NW | Self::SW)
    }
    pub(super) fn north(self) -> bool {
        matches!(self, Self::N | Self::NW | Self::NE)
    }

    pub(super) fn resize(
        self,
        [x, y, w, h]: [f64; 4],
        [dx, dy]: [f64; 2],
        [min_w, min_h]: [f64; 2],
        [left, bottom, aw, ah]: [f64; 4],
    ) -> [f64; 4] {
        let (mut l, mut b, mut r, mut t) = (x, y, x + w, y + h);
        if self.west() {
            l = (l + dx).clamp(left, (r - min_w).max(left));
        } else if matches!(self, Self::E | Self::NE | Self::SE) {
            r = (r + dx).clamp((l + min_w).min(left + aw), left + aw);
        }
        if self.north() {
            t = (t + dy).clamp((b + min_h).min(bottom + ah), bottom + ah);
        } else if matches!(self, Self::S | Self::SW | Self::SE) {
            b = (b + dy).clamp(bottom, (t - min_h).max(bottom));
        }
        [l, b, r - l, t - b]
    }
}

pub(super) const INSET: f64 = 10.;
pub(super) const UTILITY_HEIGHT: f64 = 26.;
/// Cancel recording (visible during capture), Recents, Settings, Show main window and Hide, in
/// display order. The keyboard control moved into the primary row; these five fit on one band
/// even at the 260-point minimum width.
pub(super) const UTILITY_WIDTHS: [f64; 5] = [34., 56., 62., 34., 38.];
pub(super) const MIN_BAR: [f64; 2] = [260., 40.];

/// Top-row columns in HUD points, left to right: move grip and its scale menu, the icon-only
/// keyboard control, Record/Stop, the mode menu, then the waveform up to the elapsed label.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PrimaryRow {
    pub grip: [f64; 2],
    pub keyboard: [f64; 2],
    pub record: [f64; 2],
    pub mode: [f64; 2],
    pub meter: f64,
}

/// The narrow bar trims pointer padding and the Record and mode widths, so the waveform keeps a
/// usable width at the documented 260-point minimum instead of collapsing next to the icons.
pub(super) fn primary_row(width: f64) -> PrimaryRow {
    if width < 336. {
        PrimaryRow {
            grip: [INSET, 20.],
            keyboard: [32., 20.],
            record: [56., 48.],
            mode: [108., 64.],
            meter: 176.,
        }
    } else {
        PrimaryRow {
            grip: [INSET, 24.],
            keyboard: [36., 24.],
            record: [64., 55.],
            mode: [122., 70.],
            meter: 196.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HudGeometry {
    pub scale: f64,
    pub width: f64,
    pub bar: f64,
    pub height: f64,
    pub utilities: [[f64; 2]; 5],
    pub output_top: f64,
    area: [f64; 4],
    pub center: [f64; 2],
}

impl HudGeometry {
    pub(super) fn fit(
        area: [f64; 4],
        center: [f64; 2],
        size: [f64; 2],
        preferred: f64,
        output: f64,
    ) -> Option<Self> {
        let [_, _, aw, ah] = area;
        if !area
            .into_iter()
            .chain(center)
            .chain(size)
            .chain([preferred, output])
            .all(f64::is_finite)
            || aw <= 0.
            || ah <= 0.
            || preferred <= 0.
        {
            return None;
        }
        let mut scale = preferred.min(aw / size[0].max(MIN_BAR[0]));
        loop {
            let width = size[0].max(MIN_BAR[0]).min(aw / scale);
            let mut utilities = [[0.; 2]; 5];
            let mut x = INSET;
            let mut depth = 0.;
            for (position, button) in utilities.iter_mut().zip(UTILITY_WIDTHS) {
                if x + button + INSET > width {
                    x = INSET;
                    depth += UTILITY_HEIGHT;
                }
                *position = [x, depth];
                x += button + 4.;
            }
            let fixed = 2. * INSET + depth + UTILITY_HEIGHT + output;
            if (fixed + MIN_BAR[1]) * scale <= ah + 0.0001 {
                let bar = size[1]
                    .max(MIN_BAR[1])
                    .min((ah / scale - fixed).max(MIN_BAR[1]));
                let height = bar + fixed;
                let output_top = INSET + bar + depth + UTILITY_HEIGHT;
                for position in &mut utilities {
                    position[1] = height - INSET - bar - position[1] - UTILITY_HEIGHT;
                }
                return Some(Self {
                    scale,
                    width,
                    bar,
                    height,
                    utilities,
                    output_top,
                    area,
                    center,
                });
            }
            scale = ah / (fixed + MIN_BAR[1]);
        }
    }

    pub(super) fn frame(self, reveal: f64) -> [f64; 4] {
        let [left, bottom, aw, ah] = self.area;
        let dot = (DOT * self.scale).min(aw.min(ah));
        let w = dot + (self.width * self.scale - dot) * reveal;
        let h = dot + (self.height * self.scale - dot) * reveal;
        let above = dot / 2. + ((INSET + self.bar / 2.) * self.scale - dot / 2.) * reveal;
        let x = (self.center[0] - w / 2.).clamp(left, (left + aw - w).max(left));
        let y = (self.center[1] + above - h).clamp(bottom, (bottom + ah - h).max(bottom));
        [x, y, w, h]
    }

    pub(super) fn anchor(self, frame: [f64; 4]) -> [f64; 2] {
        [
            frame[0] + frame[2] / 2.,
            frame[1] + frame[3] - (INSET + self.bar / 2.) * self.scale,
        ]
    }
}

#[derive(Default)]
pub(super) struct DotGesture {
    hover: Option<Instant>,
    press: Option<(Instant, [f64; 2])>,
    held: bool,
    wandered: bool,
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum DotRelease {
    None,
    Record,
    Held,
}

impl DotGesture {
    pub(super) fn hover(&mut self, entered: bool, now: Instant) {
        self.hover = (entered && self.press.is_none()).then_some(now + HOVER);
    }

    pub(super) fn press(&mut self, origin: [f64; 2], now: Instant) {
        self.hover = None;
        self.press = Some((now + HOLD, origin));
        self.held = false;
        self.wandered = false;
    }

    pub(super) fn held(&self) -> bool {
        self.held
    }

    pub(super) fn moved(&mut self, [x, y]: [f64; 2]) {
        if let Some((_, [ox, oy])) = self.press {
            self.wandered |= (x - ox).hypot(y - oy) > 8.;
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.press
            .filter(|_| !self.held)
            .map(|(at, _)| at)
            .or(self.hover)
    }

    pub(super) fn advance(&mut self, now: Instant) -> bool {
        if !self.deadline().is_some_and(|at| now >= at) {
            return false;
        }
        self.held = self.press.is_some();
        self.hover = None;
        true
    }

    pub(super) fn release(&mut self, point: [f64; 2], inside: bool, now: Instant) -> DotRelease {
        self.moved(point);
        self.advance(now);
        let result = if self.held {
            DotRelease::Held
        } else if self.press.is_some() && inside && !self.wandered {
            DotRelease::Record
        } else {
            DotRelease::None
        };
        self.cancel();
        result
    }

    pub(super) fn cancel(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
pub(super) struct FrameClock {
    next: Option<Instant>,
    watchdog: Option<Instant>,
    link: bool,
}

impl FrameClock {
    pub(super) fn start(&mut self, now: Instant, link: bool) {
        self.next = Some(now + FRAME);
        self.link = link;
        self.watchdog = link.then_some(now + Duration::from_millis(250));
    }

    pub(super) fn active(&self) -> bool {
        self.next.is_some()
    }
    pub(super) fn stop(&mut self) {
        *self = Self::default();
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        if self.link { self.watchdog } else { self.next }
    }
    pub(super) fn stalled(&self, now: Instant) -> bool {
        self.watchdog.is_some_and(|at| now >= at)
    }

    pub(super) fn tick(&mut self, now: Instant, link: bool) -> bool {
        let Some(next) = self.next.filter(|_| link == self.link) else {
            return false;
        };
        if link {
            self.watchdog = Some(now + Duration::from_millis(250));
        }
        let boundary = if link {
            now + Duration::from_micros(2000)
        } else {
            now
        };
        if boundary < next {
            return false;
        }
        // Consume one slot and skip any missed slots. Keep the phase through 59.94/60 Hz and high-refresh input.
        let missed = boundary.duration_since(next).as_micros() / FRAME.as_micros();
        self.next = Some(next + FRAME * (missed.min(u128::from(u32::MAX - 1)) as u32 + 1));
        true
    }
}

#[derive(Default)]
pub(super) struct HudMeter {
    pub wave: Waveform,
    generation: Option<u32>,
    snapshot: (u64, Vec<u8>),
    waiting: bool,
    active: bool,
}

impl HudMeter {
    pub(super) fn observe(
        &mut self,
        generation: Option<u32>,
        active: bool,
        meter: (u64, &[u8]),
        now: Instant,
    ) -> bool {
        let same_meter = meter.0 == self.snapshot.0 && meter.1 == self.snapshot.1;
        let changed_take = generation != self.generation;
        let reset = changed_take || self.active != active || meter.1.is_empty() && !same_meter;
        if reset {
            self.wave = Waveform::new();
        }
        self.generation = generation;
        self.active = active;
        self.waiting =
            active && !meter.1.is_empty() && same_meter && (self.waiting || changed_take);
        if !same_meter {
            self.snapshot.0 = meter.0;
            self.snapshot.1.clear();
            self.snapshot.1.extend_from_slice(meter.1);
        }
        if active && !self.waiting {
            self.wave.observe(meter.0, meter.1, now);
        }
        reset || !same_meter
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_or_disabled_controls_cannot_turn_a_late_stop_into_start() {
        assert!(!HudCaptureState::Idle.allows(HudAction::Stop));
        assert!(HudCaptureState::Recording.allows(HudAction::Stop));
        assert!(!HudCaptureState::Recording.allows(HudAction::Record));
        assert!(!HudCaptureState::Unavailable.allows(HudAction::Record));
        assert!(!HudCaptureState::Unavailable.allows(HudAction::Stop));
        assert!(HudCaptureState::Idle.allows(HudAction::Record));
        assert!(HudCaptureState::Recording.allows(HudAction::CancelRecording));
        assert!(!HudCaptureState::Idle.allows(HudAction::CancelRecording));
        assert!(!HudCaptureState::Unavailable.allows(HudAction::CancelRecording));
        for action in [
            HudAction::Hide,
            HudAction::Restore,
            HudAction::Recents,
            HudAction::Settings,
            HudAction::StepScale(true),
            HudAction::StepScale(false),
            HudAction::CancelRecordingDisarm,
        ] {
            assert!(HudCaptureState::Recording.allows(action));
            assert!(HudCaptureState::Unavailable.allows(action));
        }
    }

    #[test]
    fn cocoa_monitor_hits_include_top_left_and_exclude_bottom_right() {
        let left = [-1440.0, -120.0, 1440.0, 900.0];
        let main = [0.0, 0.0, 1920.0, 1080.0];
        let above = [0.0, 1080.0, 1600.0, 900.0];
        assert!(contains_pointer(main, 0.0, 1080.0));
        assert!(!contains_pointer(above, 0.0, 1080.0));
        assert!(contains_pointer(above, 0.0, 1980.0));
        assert!(contains_pointer(left, -1440.0, 780.0));
        assert!(!contains_pointer(left, 0.0, 300.0));
        assert!(!contains_pointer(left, -100.0, -120.0));
    }

    #[test]
    fn panel_keeps_every_utility_on_one_band_at_the_minimum_width() {
        let panel = HudGeometry::fit(
            [-1200., 150., 320., 950.],
            [-900., 152.],
            [260., 40.],
            1.,
            18.,
        )
        .unwrap();
        assert_eq!(panel.frame(1.), [-1140., 150., 260., 104.]);
        for ([x, y], width) in panel.utilities.into_iter().zip(UTILITY_WIDTHS) {
            assert!(x >= INSET && x + width <= panel.width - INSET);
            assert_eq!(y, panel.utilities[0][1], "one utility band");
            assert!(y > 18.);
        }
        for width in [260., 280., 400.] {
            let panel = HudGeometry::fit(
                [-1600., 150., 1600., 950.],
                [-800., 152.],
                [width, 40.],
                1.,
                18.,
            )
            .unwrap();
            for ([x, y], button) in panel.utilities.into_iter().zip(UTILITY_WIDTHS) {
                assert!(x >= INSET && x + button <= panel.width - INSET);
                assert_eq!(y, panel.utilities[0][1], "one utility band at width {width}");
            }
        }
    }

    #[test]
    fn the_top_row_places_the_keyboard_control_between_the_grip_and_record() {
        for width in [260., 300., 335., 336., 400., 540., 900.] {
            let row = primary_row(width);
            let [grip, grip_width] = row.grip;
            let [keyboard, keyboard_width] = row.keyboard;
            let [record, record_width] = row.record;
            let [mode, mode_width] = row.mode;
            assert_eq!(grip, INSET);
            assert!(grip + grip_width < keyboard, "width {width}");
            assert!(keyboard + keyboard_width < record, "width {width}");
            assert!(record + record_width < mode, "width {width}");
            assert!(mode + mode_width < row.meter, "width {width}");
            assert!(row.meter + 10. + 54. <= width, "width {width} leaves no waveform");
        }
        // The narrow bar keeps a usable waveform at the minimum; the standard bar keeps the
        // approved spacing once there is room for it.
        assert_eq!(primary_row(260.).meter, 176.);
        assert!(260. - primary_row(260.).meter - 10. - 54. >= 20.);
        assert_eq!(primary_row(400.).meter, 196.);
    }
}
#[cfg(test)]
#[path = "hud_controls/tests.rs"]
mod parity_tests;
