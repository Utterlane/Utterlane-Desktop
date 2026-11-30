use crate::InputFormat;
use std::time::{Duration, Instant};

const WINDOWS: usize = 64;
const FRESH_FOR: Duration = Duration::from_secs(1);

/// Only the storage consumer accumulates energy, after acknowledging a real block. No PCM is copied or retained by the meter.
#[derive(Default)]
pub(super) struct Meter {
    samples: u64,
    squared_sum: f64,
    last_block: Option<Instant>,
    pub(super) history: History,
}

#[derive(Clone)]
pub(super) struct History {
    // Most recent level is at the end. Shifting 64 bytes 40 times/s keeps snapshots cheap and ordered.
    levels: [u8; WINDOWS],
    valid: usize,
    sequence: u64,
    measured: Option<Instant>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            levels: [0; WINDOWS],
            valid: 0,
            sequence: 0,
            measured: None,
        }
    }
}

impl History {
    pub(super) fn snapshot(&self, now: Instant) -> (u64, Vec<u8>) {
        if self
            .measured
            .is_some_and(|at| now.saturating_duration_since(at) < FRESH_FOR)
        {
            (self.sequence, self.levels[WINDOWS - self.valid..].to_vec())
        } else {
            (0, Vec::new())
        }
    }
}

impl Meter {
    pub(super) fn observe(
        &mut self,
        format: InputFormat,
        mut pcm: &[i16],
        captured: Instant,
    ) -> bool {
        if self
            .last_block
            .is_some_and(|at| captured.saturating_duration_since(at) >= FRESH_FOR)
        {
            // Leave a break in the observation clock even if the reader did not see an empty snapshot during the gap.
            let sequence = self.history.sequence + WINDOWS as u64;
            *self = Self::default();
            self.history.sequence = sequence;
        }
        self.last_block = Some(captured);
        let window = u64::from(format.sample_rate.div_ceil(40)) * u64::from(format.channels);
        let mut completed = false;
        while !pcm.is_empty() {
            let count = (window - self.samples).min(pcm.len() as u64) as usize;
            let (part, rest) = pcm.split_at(count);
            // Each part is bounded by BLOCK_SAMPLES; its integer sum cannot overflow, even for i16::MIN.
            self.squared_sum += part.iter().map(|&s| i64::from(s).pow(2)).sum::<i64>() as f64;
            self.samples += count as u64;
            pcm = rest;
            if self.samples == window {
                let mean_square = self.squared_sum / (window as f64 * 32768.0_f64.powi(2));
                let dbfs = 10.0 * mean_square.log10();
                let level = ((dbfs + 60.0) * (100.0 / 60.0)).clamp(0.0, 100.0).round() as u8;
                self.history.levels.rotate_left(1);
                self.history.levels[WINDOWS - 1] = level;
                self.history.valid = (self.history.valid + 1).min(WINDOWS);
                self.history.sequence += 1;
                self.history.measured = Some(captured);
                self.samples = 0;
                self.squared_sum = 0.0;
                completed = true;
            }
        }
        completed
    }
}
