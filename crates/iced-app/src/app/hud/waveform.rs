use std::time::{Duration, Instant};

// The Iced service drain is capped at 120 ms. Spend that period moving through the newest measured points instead of jumping to them together.
const TRANSITION: Duration = Duration::from_millis(120);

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

pub(super) struct Waveform {
    animate: bool,
    previous: Snapshot,
    current: Snapshot,
    origin: f64,
    started: Option<Instant>,
}

impl Waveform {
    pub(super) fn new(animate: bool) -> Self {
        Self {
            animate,
            previous: Snapshot::default(),
            current: Snapshot::default(),
            origin: 0.0,
            started: None,
        }
    }

    pub(super) fn observe(&mut self, newest: u64, levels: &[u8], now: Instant) {
        if newest == self.current.newest && levels == self.current.levels {
            return;
        }
        let from = self.frame(now).point;
        let contiguous = !self.current.levels.is_empty()
            && newest > self.current.newest
            && newest - self.current.newest <= levels.len() as u64;
        // A full flat history can scroll without altering a pixel; it does not need animation frames.
        let flat = levels.len() == 64
            && levels == self.current.levels
            && levels.windows(2).all(|pair| pair[0] == pair[1]);
        self.started = (self.animate && contiguous && !flat).then_some(now);
        self.origin = from;
        std::mem::swap(&mut self.previous, &mut self.current);
        self.current.newest = newest;
        self.current.levels.clear();
        self.current.levels.extend_from_slice(levels);
        if !contiguous {
            self.previous.levels.clear();
        }
    }

    pub(super) fn frame(&self, now: Instant) -> Frame<'_> {
        let newest = self.current.newest as f64;
        let point = self.started.map_or(newest, |start| {
            let elapsed = now.saturating_duration_since(start);
            if elapsed >= TRANSITION {
                return newest;
            }
            let progress = elapsed.as_secs_f64() / TRANSITION.as_secs_f64();
            self.origin + (newest - self.origin) * progress
        });
        Frame { point, moving: point < newest, waveform: self }
    }
}

pub(super) struct Frame<'a> {
    point: f64,
    pub(super) moving: bool,
    waveform: &'a Waveform,
}

impl Frame<'_> {
    pub(super) fn at_age(&self, age: usize) -> Option<f32> {
        let position = self.point - age as f64;
        if position < 1.0 || self.waveform.current.levels.is_empty() {
            return None;
        }
        let before = position.floor() as u64;
        let fraction = position.fract() as f32;
        let level = |sequence| {
            self.waveform.current.level(sequence).or_else(|| {
                if self.moving {
                    self.waveform.previous.level(sequence)
                } else {
                    None
                }
            })
        };
        let left = level(before)?;
        let right = level(before + 1).unwrap_or(left);
        Some(left + (right - left) * fraction)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_slide_between_snapshots_and_stop_at_the_latest_measurement() {
        let start = Instant::now();
        let mut waveform = Waveform::new(true);
        waveform.observe(3, &[10, 30, 50], start);
        waveform.observe(5, &[10, 30, 50, 70, 90], start);

        let halfway = waveform.frame(start + Duration::from_millis(60));
        assert!(halfway.moving);
        assert_eq!(halfway.at_age(0), Some(70.0));
        let between = waveform.frame(start + Duration::from_millis(30));
        assert_eq!(between.at_age(0), Some(60.0));
        assert_eq!(between.at_age(1), Some(40.0));

        let done = waveform.frame(start + Duration::from_secs(1));
        assert!(!done.moving);
        assert_eq!(done.at_age(0), Some(90.0));
        assert_eq!(done.at_age(5), None);
    }

    #[test]
    fn a_new_snapshot_during_animation_starts_at_the_painted_position() {
        let start = Instant::now();
        let mut waveform = Waveform::new(true);
        waveform.observe(2, &[10, 20], start);
        waveform.observe(4, &[10, 20, 30, 40], start);
        let now = start + Duration::from_millis(30);
        assert_eq!(waveform.frame(now).at_age(0), Some(25.0));
        waveform.observe(5, &[10, 20, 30, 40, 50], now);
        assert_eq!(waveform.frame(now).at_age(0), Some(25.0));
        waveform.observe(0, &[], now);
        assert_eq!(waveform.frame(now).at_age(0), None);
        assert!(!waveform.frame(now).moving);

        waveform.observe(1, &[15], now);
        assert_eq!(waveform.frame(now).at_age(0), Some(15.0));
        assert!(!waveform.frame(now).moving);
    }

    #[test]
    fn resuming_after_a_gap_does_not_interpolate_through_stale_audio() {
        let start = Instant::now();
        let mut waveform = Waveform::new(true);
        waveform.observe(64, &[80; 64], start);
        waveform.observe(130, &[20, 30], start);
        assert_eq!(waveform.frame(start).at_age(0), Some(30.0));
        assert_eq!(waveform.frame(start).at_age(1), Some(20.0));
        assert_eq!(waveform.frame(start).at_age(2), None);
        assert!(!waveform.frame(start).moving);
    }

    #[test]
    fn flat_full_history_does_not_schedule_animation() {
        let start = Instant::now();
        let mut waveform = Waveform::new(true);
        waveform.observe(64, &[20; 64], start);
        waveform.observe(68, &[20; 64], start);
        assert_eq!(waveform.frame(start).at_age(63), Some(20.0));
        assert!(!waveform.frame(start).moving);
    }

    #[test]
    fn reduced_motion_shows_latest_measurement_immediately() {
        let start = Instant::now();
        let mut waveform = Waveform::new(false);
        waveform.observe(2, &[10, 20], start);
        waveform.observe(3, &[10, 20, 50], start);
        assert_eq!(waveform.frame(start).at_age(0), Some(50.0));
        assert!(!waveform.frame(start).moving);
    }
}
