use std::time::{Duration, Instant};

/// The meter publishes one RMS level per 25 ms of audio.
const SAMPLE: Duration = Duration::from_millis(25);
/// Keep this many measured samples ahead of the painted scroll. The service delivers a batch
/// about every 100 ms, and heavier live transcription can delay it further; the reserve lets the
/// waveform keep moving through that gap instead of catching the newest sample and stopping.
const LAG: usize = 6;
/// Visible measured samples. The oldest one still fits in the 64-level ring at the largest lag.
pub(super) const VISIBLE: usize = 64 - LAG;
/// Re-anchor after a stall only when the measured backlog exceeds the planned lead by this much,
/// so normal batch jitter never causes a visible jump.
const LEAD_SLACK: f64 = 2.0;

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
    lag: usize,
    previous: Snapshot,
    current: Snapshot,
    /// Sample position at `anchor`; it advances with the audio clock, not with batch arrivals.
    /// The position is therefore continuous even while no new measurements are published.
    clock: Option<(Instant, f64)>,
    /// Fixed 60 Hz grid for the HUD's self-paced redraws, so an extra data draw cannot re-phase it.
    next_frame: Option<Instant>,
}

impl Waveform {
    pub(super) fn new(animate: bool) -> Self {
        Self::with_lag(animate, if animate { LAG } else { 0 })
    }

    #[cfg(test)]
    pub(super) fn without_lag(animate: bool) -> Self {
        Self::with_lag(animate, 0)
    }

    fn with_lag(animate: bool, lag: usize) -> Self {
        Self {
            animate,
            lag,
            previous: Snapshot::default(),
            current: Snapshot::default(),
            clock: None,
            next_frame: None,
        }
    }

    fn target(&self, now: Instant, newest: f64) -> f64 {
        self.clock.map_or(0.0, |(anchor, position)| {
            position + now.saturating_duration_since(anchor).as_secs_f64() / SAMPLE.as_secs_f64()
        }).min(newest)
    }

    pub(super) fn observe(&mut self, newest: u64, levels: &[u8], now: Instant) {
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
        if !self.animate {
            self.clock = Some((now, newest as f64));
        } else if !contiguous || flat {
            // A fresh start shows the newest sample that still has a full reserve ahead of it.
            self.clock = (newest as f64 >= lag).then(|| (now, newest as f64 - lag));
        } else if let Some((anchor, position)) = self.clock {
            let target = position + now.saturating_duration_since(anchor).as_secs_f64() / SAMPLE.as_secs_f64();
            if newest as f64 - target > lag + LEAD_SLACK {
                // A long stall left more backlog than the reserve can absorb; re-anchor to it.
                self.clock = Some((now, newest as f64 - lag));
            }
        } else if newest as f64 >= lag {
            // The first samples are held at the left edge until a full reserve exists.
            self.clock = Some((now, 0.0));
        }
    }

    pub(super) fn frame(&self, now: Instant) -> Frame<'_> {
        let newest = self.current.newest as f64;
        let point = self.target(now, newest);
        let moving = self.clock.is_some() && point < newest;
        Frame { point, moving, waveform: self }
    }

    /// The next fixed 60 Hz HUD frame while the scroll is moving. Extra draws from meter or caption
    /// batches keep the same grid instead of restarting the interval.
    pub(super) fn request_frame(&mut self, now: Instant) -> Option<Instant> {
        if !self.frame(now).moving {
            self.next_frame = None;
            return None;
        }
        let step = Duration::from_micros(16_667);
        let mut next = self.next_frame.unwrap_or(now + step);
        if now > next + step * 2 {
            next = now + step;
        }
        while next <= now {
            next += step;
        }
        self.next_frame = Some(next);
        Some(next)
    }
}

pub(super) struct Frame<'a> {
    point: f64,
    pub(super) moving: bool,
    waveform: &'a Waveform,
}

impl Frame<'_> {
    #[cfg(test)]
    /// A fixed measurement travels left as the audio clock advances. The newest column can start just beyond the right edge and enter through the clip.
    pub(super) fn column(&self, age: usize) -> Option<(f32, f32)> {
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

    /// Level at a display column `from_right` pixels from the waveform's right edge, where `step`
    /// is the pixel pitch of one measured sample. Interpolating between adjacent samples gives the
    /// envelope several display columns per sample, so its shape changes continuously as it moves.
    pub(super) fn level_at_x(&self, from_right: f32, step: f32) -> Option<f32> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_slide_between_snapshots_and_stop_at_the_latest_measurement() {
        let start = Instant::now();
        let mut waveform = Waveform::without_lag(true);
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
        let mut waveform = Waveform::without_lag(true);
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
            (0..64).map(|index| ((newest as usize + index) % 100) as u8).collect()
        };
        let mut waveform = Waveform::new(true);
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
            assert!((delta - expected).abs() < 0.01, "step {delta} vs {expected}");
        }
    }

    #[test]
    fn the_lead_keeps_moving_when_the_next_batch_is_late() {
        let start = Instant::now();
        let mut waveform = Waveform::new(true);
        waveform.observe(10, &[50; 10], start);
        // The visible position starts six samples behind the newest measurement.
        assert_eq!(waveform.frame(start).column(0), Some((0.0, 50.0)));
        let later = waveform.frame(start + Duration::from_millis(100));
        assert!(later.moving, "the reserved samples must keep the scroll alive");
        assert!((later.point - 8.0).abs() < 0.001, "point {}", later.point);
    }

    #[test]
    fn resuming_after_a_gap_does_not_interpolate_through_stale_audio() {
        let start = Instant::now();
        let mut waveform = Waveform::without_lag(true);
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
        let mut waveform = Waveform::without_lag(true);
        waveform.observe(64, &[20; 64], start);
        waveform.observe(68, &[20; 64], start);
        assert_eq!(waveform.frame(start).column(63), Some((63.0, 20.0)));
        assert!(!waveform.frame(start).moving);
    }

    #[test]
    fn reduced_motion_shows_latest_measurement_immediately() {
        let start = Instant::now();
        let mut waveform = Waveform::new(false);
        waveform.observe(2, &[10, 20], start);
        waveform.observe(3, &[10, 20, 50], start);
        assert_eq!(waveform.frame(start).column(0), Some((0.0, 50.0)));
        assert!(!waveform.frame(start).moving);
    }
}
