//! Shared throughput estimator used by import progress and speaker metrics.
//! This is a measured-rate EMA only; it is not a finishing-time planner.

use std::time::{Duration, Instant};

/// Observation window shared by import progress staleness checks.
pub const ESTIMATE_STALE_AFTER: Duration = Duration::from_secs(5);

/// Single monotone expiry rule shared by progress estimates. The boundary is
/// inclusive; an earlier or equal observation clock is fresh.
pub fn estimate_expired(observed: Instant, now: Instant) -> bool {
    now.saturating_duration_since(observed) >= ESTIMATE_STALE_AFTER
}

/// The one-shot monotone deadline at which an observation becomes stale.
pub fn estimate_expiry(observed: Instant) -> Option<Instant> {
    observed.checked_add(ESTIMATE_STALE_AFTER)
}

/// Conservative speech throughput until a real window is measured (audio seconds per wall second).
pub const ASR_AUDIO_PER_WALL_SEED: f64 = 1.0;
/// Conservative speaker throughput until a real window is measured.
pub const SPEAKER_AUDIO_PER_WALL_SEED: f64 = 0.5;

const EMA_WEIGHT: f64 = 0.35;
const OUTLIER_FACTOR: f64 = 4.0;
const MIN_AUDIO_PER_WALL: f64 = 0.02;
const MAX_AUDIO_PER_WALL: f64 = 100.0;

/// One throughput estimate, in audio seconds processed per wall second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateEstimate {
    audio_per_wall: f64,
}

impl RateEstimate {
    pub fn new(seed: f64) -> Self {
        Self {
            audio_per_wall: if seed.is_finite() && seed > 0.0 {
                seed.clamp(MIN_AUDIO_PER_WALL, MAX_AUDIO_PER_WALL)
            } else {
                ASR_AUDIO_PER_WALL_SEED
            },
        }
    }

    pub fn audio_per_wall(self) -> f64 {
        self.audio_per_wall
    }

    /// Update from one measured window. `audio` is the duration of input the
    /// stage consumed and `elapsed` is the wall time spent on that window.
    pub fn observe(&mut self, audio: Duration, elapsed: Duration) {
        if audio.is_zero() || elapsed.is_zero() {
            return;
        }
        let sample = audio.as_secs_f64() / elapsed.as_secs_f64();
        self.observe_rate(sample);
    }

    pub fn observe_frames(&mut self, frames: u64, sample_rate: u32, elapsed: Duration) {
        if frames == 0 || sample_rate == 0 {
            return;
        }
        self.observe(
            Duration::from_secs_f64(frames as f64 / f64::from(sample_rate)),
            elapsed,
        );
    }

    fn observe_rate(&mut self, sample: f64) {
        if !sample.is_finite() || sample <= 0.0 {
            return;
        }
        let lower = (self.audio_per_wall / OUTLIER_FACTOR).max(MIN_AUDIO_PER_WALL);
        let upper = (self.audio_per_wall * OUTLIER_FACTOR).min(MAX_AUDIO_PER_WALL);
        let bounded = sample.clamp(lower, upper);
        self.audio_per_wall =
            self.audio_per_wall * (1.0 - EMA_WEIGHT) + bounded * EMA_WEIGHT;
    }
}
