//! GUI-independent motion and presence for the Utterlane Desktop HUD.

mod presence;
pub use presence::{
    Ensure, EnsureError, HudSurface, Presence, TopMost, ensure_visible_on_top,
};
use std::time::{Duration, Instant};

/// Shared HUD color tokens. `record_button_color` is the expanded HUD's
/// pre-recording circle and live recording square; each platform renderer maps
/// these RGB bytes onto its own drawing API.
pub mod tokens {
    pub const RECORD_IDLE_LIGHT: [u8; 3] = [0xA9, 0x75, 0x0B];
    pub const RECORD_IDLE_DARK: [u8; 3] = [0xF4, 0xCC, 0x75];
    pub const RECORDING_LIGHT: [u8; 3] = [0xB3, 0x26, 0x1E];
    pub const RECORDING_DARK: [u8; 3] = [0xF2, 0xB8, 0xB5];
    pub const IDLE_DOT: [u8; 3] = [0x23, 0x87, 0x63];

    pub fn record_button_color(dark: bool, recording: bool) -> [u8; 3] {
        match (dark, recording) {
            (false, false) => RECORD_IDLE_LIGHT,
            (true, false) => RECORD_IDLE_DARK,
            (false, true) => RECORDING_LIGHT,
            (true, true) => RECORDING_DARK,
        }
    }
}
pub use tokens::record_button_color;

/// Progress-bar appearance shared by the Iced workspace and every native HUD renderer.
/// Persisted UI preferences and native HUD protocols map the same two wire values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProgressBarStyle {
    #[default]
    BarberPole,
    Simplified,
}

impl ProgressBarStyle {
    pub const ALL: [Self; 2] = [Self::BarberPole, Self::Simplified];

    pub fn wire_name(self) -> &'static str {
        match self {
            Self::BarberPole => "barber_pole",
            Self::Simplified => "simplified",
        }
    }

    pub fn from_wire_name(value: &str) -> Option<Self> {
        match value {
            "barber_pole" => Some(Self::BarberPole),
            "simplified" => Some(Self::Simplified),
            _ => None,
        }
    }
}

impl std::fmt::Display for ProgressBarStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BarberPole => "Barber pole",
            Self::Simplified => "Simplified",
        })
    }
}

/// Shared live mode-switch policy for the workspace and every HUD surface.
pub mod live_modes {
    pub const MODES: [&str; 5] = ["Dictation", "Notes", "Meeting", "Lecture", "Agentic"];
    pub const LECTURE_SWITCH_REASON: &str =
        "Stop recording first to switch to Lecture. Lecture uses computer playback audio and cannot switch live without cutting capture.";
    pub const LECTURE_CAPTURE_SWITCH_REASON: &str =
        "Stop this Lecture recording before changing capture mode.";

    pub fn switch_block_reason(
        current: &str,
        target: &str,
        capturing: bool,
    ) -> Option<&'static str> {
        if !capturing {
            None
        } else if current == "Lecture" {
            Some(LECTURE_CAPTURE_SWITCH_REASON)
        } else if target == "Lecture" {
            Some(LECTURE_SWITCH_REASON)
        } else {
            None
        }
    }
}

/// The meter publishes one RMS level per 25 ms of audio.
const SAMPLE: Duration = Duration::from_millis(25);
/// Keep this many measured samples ahead of the painted scroll so it can keep moving through the service's roughly 100 ms meter batches and delays from live transcription.
const LAG: usize = 6;
/// Visible measured samples. The oldest one still fits in the 64-level ring at the largest lag.
pub const VISIBLE: usize = 64 - LAG;
/// Re-anchor after a stall only when the measured backlog exceeds the planned lead by this much, so normal batch jitter never causes a visible jump.
const LEAD_SLACK: f64 = 2.0;
const FRAME: Duration = Duration::from_micros(16_667);
const REVEAL_DURATION: Duration = Duration::from_millis(180);

#[derive(Default)]
struct Snapshot {
    newest: u64,
    levels: Vec<u8>,
}

impl Snapshot {
    fn level(&self, sequence: u64) -> Option<f32> {
        let age = usize::try_from(self.newest.checked_sub(sequence)?).ok()?;
        let index = self.levels.len().checked_sub(age.checked_add(1)?)?;
        Some(f32::from(self.levels[index].min(100)))
    }
}

/// Tracks waveform snapshots and advances the displayed position on the audio clock.
pub struct Waveform {
    lag: usize,
    previous: Snapshot,
    current: Snapshot,
    /// Sample position at `anchor`; it advances with the audio clock, so the position remains continuous between batches.
    clock: Option<(Instant, f64)>,
    /// Fixed 60 Hz grid for the HUD's self-paced redraws, so an extra data draw cannot re-phase it.
    next_frame: Option<Instant>,
}

impl Waveform {
    pub fn new() -> Self {
        Self::with_lag(LAG)
    }

    fn with_lag(lag: usize) -> Self {
        Self {
            lag,
            previous: Snapshot::default(),
            current: Snapshot::default(),
            clock: None,
            next_frame: None,
        }
    }

    fn target(&self, now: Instant, newest: f64) -> f64 {
        // No clock means either a settled flat history or the initial wait for enough samples.
        let still = if newest >= self.lag as f64 {
            newest
        } else {
            0.0
        };
        self.clock
            .map_or(still, |(anchor, position)| {
                position
                    + now.saturating_duration_since(anchor).as_secs_f64() / SAMPLE.as_secs_f64()
            })
            .min(newest)
    }

    /// Observe the latest meter sequence and its level history, ordered oldest to newest.
    pub fn observe(&mut self, newest: u64, levels: &[u8], now: Instant) {
        if newest == self.current.newest && levels == self.current.levels {
            return;
        }
        let contiguous = !self.current.levels.is_empty()
            && newest > self.current.newest
            && newest - self.current.newest <= levels.len() as u64;
        // A full flat history can scroll without altering a pixel; it does not need animation frames.
        let flat = levels.len() == 64
            && levels == self.current.levels
            && levels.windows(2).all(|pair| pair[0] == pair[1]);
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.newest = newest;
        self.current.levels.clear();
        self.current.levels.extend_from_slice(levels);
        if !contiguous {
            self.previous.levels.clear();
        }
        let lag = self.lag as f64;
        if flat {
            self.clock = None;
        } else if let Some((anchor, position)) = self.clock.filter(|_| contiguous) {
            let target = position
                + now.saturating_duration_since(anchor).as_secs_f64() / SAMPLE.as_secs_f64();
            if newest as f64 - target > lag + LEAD_SLACK {
                // A long stall left more backlog than the reserve can absorb; re-anchor to it.
                self.clock = Some((now, newest as f64 - lag));
            }
        } else {
            // Start or resume once there is a full reserve ahead of the visible position.
            self.clock = (newest as f64 >= lag).then(|| (now, newest as f64 - lag));
        }
    }

    pub fn frame(&self, now: Instant) -> Frame<'_> {
        let newest = self.current.newest as f64;
        let point = self.target(now, newest);
        let moving = self.clock.is_some() && point < newest;
        Frame {
            point,
            moving,
            waveform: self,
        }
    }

    /// The next fixed 60 Hz HUD frame while the scroll is moving. Extra draws from meter or caption batches keep the same grid instead of restarting the interval.
    pub fn request_frame(&mut self, now: Instant) -> Option<Instant> {
        if !self.frame(now).moving {
            self.next_frame = None;
            return None;
        }
        let mut next = self.next_frame.unwrap_or(now + FRAME);
        if now > next + FRAME * 2 {
            next = now + FRAME;
        }
        while next <= now {
            next += FRAME;
        }
        self.next_frame = Some(next);
        Some(next)
    }
}

impl Default for Waveform {
    fn default() -> Self {
        Self::new()
    }
}

/// The waveform envelope at one animation instant.
pub struct Frame<'a> {
    point: f64,
    moving: bool,
    waveform: &'a Waveform,
}

impl Frame<'_> {
    #[cfg(test)]
    /// A fixed measurement travels left as the audio clock advances. The newest column can start just beyond the right edge and enter through the clip.
    fn column(&self, age: usize) -> Option<(f32, f32)> {
        let sequence = (self.point.ceil() as u64).checked_sub(age as u64)?;
        let level = self.waveform.current.level(sequence).or_else(|| {
            if self.moving {
                self.waveform.previous.level(sequence)
            } else {
                None
            }
        })?;
        Some(((self.point - sequence as f64) as f32, level))
    }

    /// Level at a display column `from_right` pixels from the waveform's right edge, where `step` is the pixel pitch of one measured sample. Interpolation lets the shape change continuously between measurements.
    pub fn level_at_x(&self, from_right: f32, step: f32) -> Option<f32> {
        if step <= 0.0 || !from_right.is_finite() {
            return None;
        }
        let position = self.point - f64::from(from_right / step) + 0.5;
        let lower = position.floor();
        let progress = (position - lower) as f32;
        let level = |sequence: f64| {
            let sequence = u64::try_from(sequence as i64).ok()?;
            self.waveform.current.level(sequence).or_else(|| {
                if self.moving {
                    self.waveform.previous.level(sequence)
                } else {
                    None
                }
            })
        };
        match (level(lower), level(lower + 1.0)) {
            (Some(a), Some(b)) => Some(a + (b - a) * progress),
            (Some(level), None) | (None, Some(level)) => Some(level),
            (None, None) => None,
        }
    }
}

/// App-defined 180 ms smoothstep reveal from the idle dot (0) to the expanded panel (1).
#[derive(Default)]
pub struct Reveal {
    value: f32,
    target: f32,
    running: Option<(Instant, f32)>,
}

impl Reveal {
    /// Advance the reveal to `now` and update its target. The first presentation snaps to its target because there is no previous frame to animate from.
    pub fn at(&mut self, now: Instant, expanded: bool, has_previous_frame: bool) -> f32 {
        let target = if expanded { 1. } else { 0. };
        if !has_previous_frame {
            self.value = target;
            self.target = target;
            self.running = None;
            return self.value;
        }
        if let Some((started, from)) = self.running {
            let t = (now.saturating_duration_since(started).as_secs_f32()
                / REVEAL_DURATION.as_secs_f32())
            .min(1.);
            let eased = t * t * (3. - 2. * t);
            self.value = from + (self.target - from) * eased;
            if t == 1. {
                self.running = None;
                self.value = self.target;
            }
        }
        if target != self.target {
            self.target = target;
            self.running = (self.value != target).then_some((now, self.value));
        }
        self.value
    }

    pub fn moving(&self) -> bool {
        self.running.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_slide_between_snapshots_and_stop_at_the_latest_measurement() {
        let start = Instant::now();
        let mut waveform = Waveform::with_lag(0);
        waveform.observe(3, &[10, 30, 50], start);
        waveform.observe(5, &[10, 30, 50, 70, 90], start);

        let between = waveform.frame(start + Duration::from_millis(30));
        assert!(between.moving);
        let (offset, level) = between.column(0).unwrap();
        assert!((offset + 0.8).abs() < 0.001, "offset {offset}");
        assert_eq!(level, 90.0);
        let (offset, level) = between.column(1).unwrap();
        assert!((offset - 0.2).abs() < 0.001, "offset {offset}");
        assert_eq!(level, 70.0);

        let done = waveform.frame(start + Duration::from_secs(1));
        assert!(!done.moving);
        assert_eq!(done.column(0), Some((0.0, 90.0)));
        assert_eq!(done.column(5), None);
    }

    #[test]
    fn a_new_snapshot_during_animation_starts_at_the_painted_position() {
        let start = Instant::now();
        let mut waveform = Waveform::with_lag(0);
        waveform.observe(2, &[10, 20], start);
        waveform.observe(4, &[10, 20, 30, 40], start);
        let now = start + Duration::from_millis(30);
        let (offset, level) = waveform.frame(now).column(0).unwrap();
        assert!((offset + 0.8).abs() < 0.001, "offset {offset}");
        assert_eq!(level, 40.0);
        waveform.observe(5, &[10, 20, 30, 40, 50], now);
        let (offset, level) = waveform.frame(now).column(0).unwrap();
        assert!((offset + 0.8).abs() < 0.001, "offset {offset}");
        assert_eq!(level, 40.0);
        waveform.observe(0, &[], now);
        assert_eq!(waveform.frame(now).column(0), None);
        assert!(!waveform.frame(now).moving);

        waveform.observe(1, &[15], now);
        assert_eq!(waveform.frame(now).column(0), Some((0.0, 15.0)));
        assert!(!waveform.frame(now).moving);
    }

    #[test]
    fn batched_snapshots_keep_an_even_scroll() {
        let start = Instant::now();
        let frame = Duration::from_micros(16_667);
        let levels = |newest: u64| -> Vec<u8> {
            (0..64)
                .map(|index| ((newest as usize + index) % 100) as u8)
                .collect()
        };
        let mut waveform = Waveform::new();
        waveform.observe(8, &levels(8), start);
        let mut point = waveform.frame(start).point;
        let mut deltas = Vec::new();
        for index in 1..=60u32 {
            let now = start + frame * index;
            if index % 6 == 0 {
                // The service publishes four new 25 ms measurements every 100 ms.
                let newest = 8 + u64::from(index / 6) * 4;
                waveform.observe(newest, &levels(newest), now);
            }
            let next = waveform.frame(now).point;
            if index > 6 {
                deltas.push(next - point);
            }
            point = next;
        }
        let expected = 40.0 * frame.as_secs_f64();
        for delta in deltas {
            assert!(
                (delta - expected).abs() < 0.01,
                "step {delta} vs {expected}"
            );
        }
    }

    #[test]
    fn the_lead_keeps_moving_when_the_next_batch_is_late() {
        let start = Instant::now();
        let mut waveform = Waveform::new();
        waveform.observe(10, &[50; 10], start);
        // The visible position starts six samples behind the newest measurement.
        assert_eq!(waveform.frame(start).column(0), Some((0.0, 50.0)));
        let later = waveform.frame(start + Duration::from_millis(100));
        assert!(
            later.moving,
            "the reserved samples must keep the scroll alive"
        );
        assert!((later.point - 8.0).abs() < 0.001, "point {}", later.point);
    }

    #[test]
    fn resuming_after_a_gap_does_not_interpolate_through_stale_audio() {
        let start = Instant::now();
        let mut waveform = Waveform::with_lag(0);
        waveform.observe(64, &[80; 64], start);
        waveform.observe(130, &[20, 30], start);
        assert_eq!(waveform.frame(start).column(0), Some((0.0, 30.0)));
        assert_eq!(waveform.frame(start).column(1), Some((1.0, 20.0)));
        assert_eq!(waveform.frame(start).column(2), None);
        assert!(!waveform.frame(start).moving);
    }

    #[test]
    fn flat_full_history_does_not_schedule_animation() {
        let start = Instant::now();
        let mut waveform = Waveform::new();
        waveform.observe(64, &[20; 64], start);
        waveform.observe(68, &[20; 64], start);
        assert_eq!(
            waveform.frame(start).column(VISIBLE - 1),
            Some(((VISIBLE - 1) as f32, 20.0))
        );
        assert_eq!(waveform.request_frame(start), None);

        let mut varied = [20; 64];
        varied[63] = 80;
        let next = start + Duration::from_secs(1);
        waveform.observe(69, &varied, next);
        assert_eq!(waveform.frame(next).point, 63.0);
        assert!(waveform.request_frame(next).is_some());
    }

    #[test]
    fn hud_color_tokens_use_amber_only_before_recording_and_keep_the_idle_dot_green() {
        assert_eq!(tokens::IDLE_DOT, [0x23, 0x87, 0x63]);
        assert_eq!(record_button_color(false, false), [0xA9, 0x75, 0x0B]);
        assert_eq!(record_button_color(true, false), [0xF4, 0xCC, 0x75]);
        assert_eq!(record_button_color(false, true), [0xB3, 0x26, 0x1E]);
        assert_eq!(record_button_color(true, true), [0xF2, 0xB8, 0xB5]);
        assert_ne!(record_button_color(false, false), tokens::IDLE_DOT);
        assert_ne!(record_button_color(true, false), tokens::IDLE_DOT);
    }

    #[test]
    fn live_mode_policy_blocks_lecture_only_while_capturing() {
        for target in ["Dictation", "Notes", "Meeting", "Agentic"] {
            assert!(live_modes::switch_block_reason("Meeting", target, true).is_none());
            assert!(live_modes::switch_block_reason("Meeting", target, false).is_none());
        }
        let reason = live_modes::switch_block_reason("Meeting", "Lecture", true).unwrap();
        assert!(reason.contains("Stop recording first"));
        assert!(reason.contains("computer playback"));
        assert!(live_modes::switch_block_reason("Meeting", "Lecture", false).is_none());
        assert!(
            live_modes::switch_block_reason("Lecture", "Notes", true)
                .unwrap()
                .contains("Stop this Lecture recording")
        );
        assert!(live_modes::switch_block_reason("Lecture", "Lecture", true).is_some());
    }

    #[test]
    fn progress_bar_style_wire_names_round_trip_and_default_to_barber_pole() {
        assert_eq!(ProgressBarStyle::default(), ProgressBarStyle::BarberPole);
        assert_eq!(ProgressBarStyle::BarberPole.wire_name(), "barber_pole");
        assert_eq!(ProgressBarStyle::Simplified.wire_name(), "simplified");
        for style in ProgressBarStyle::ALL {
            assert_eq!(ProgressBarStyle::from_wire_name(style.wire_name()), Some(style));
        }
        assert_eq!(ProgressBarStyle::from_wire_name("striped"), None);
    }
}
