// This filter mirrors CrispASR's core/audio_resample.cpp at 1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2.
// Upstream license notice: see licenses/CrispASR-MIT.txt.

use std::{collections::VecDeque, f64::consts::PI};
use utterlane_audio_input::InputFormat;

pub(super) const FORMAT: InputFormat = InputFormat {
    sample_rate: 16_000,
    channels: 1,
};
const RATE: u64 = 16_000;
const MAX_TAPS: u64 = 65_537;

/// Keep the filter phase on the original input timeline across every block and overlap.
pub(super) struct Normalization {
    format: InputFormat,
    up: u64,
    down: u64,
    radius: u64,
    taps: Vec<f32>,
    source: VecDeque<f32>,
    frames: u64,
    first: u64,
    pcm: Vec<i16>,
}

pub(super) struct NormalizedWindow<'a> {
    pub(super) pcm: &'a [i16],
    pub(super) first: u64,
}

impl Normalization {
    pub(super) fn new(format: InputFormat) -> Option<Self> {
        let rate = u64::from(format.sample_rate);
        // Keep the resident decoder's supported source rates and bypass any conversion that cannot shrink the PCM payload.
        if !(8_000..=384_000).contains(&rate) || rate * u64::from(format.channels) <= RATE {
            return None;
        }
        let divisor = gcd(rate, RATE);
        let (up, down) = (RATE / divisor, rate / divisor);
        let scale = up.max(down);
        // Same Kaiser-windowed sinc shape as the pinned CrispASR converter used in the trial. Bound uncommon co-prime ratios before allocating the filter.
        let radius = if rate == RATE { 0 } else { 14 * scale };
        if 2 * radius + 1 > MAX_TAPS {
            return None;
        }
        let taps = if radius == 0 {
            vec![1.0]
        } else {
            let beta = f64::from(8.6_f32);
            let gain = bessel_zero(beta);
            (0..=2 * radius)
                .map(|tap| {
                    let offset = tap as f64 - radius as f64;
                    let angle = PI * offset / scale as f64;
                    let sinc = if offset == 0.0 {
                        1.0
                    } else {
                        angle.sin() / angle
                    };
                    let x = offset / radius as f64;
                    let window = bessel_zero(beta * (1.0 - x * x).max(0.0).sqrt()) / gain;
                    (sinc * window / scale as f64) as f32
                })
                .collect()
        };
        Some(Self {
            format,
            up,
            down,
            radius,
            taps,
            source: VecDeque::new(),
            frames: 0,
            first: 0,
            pcm: Vec::new(),
        })
    }

    fn output_at(&self, source_frame: u64) -> u64 {
        (u128::from(source_frame) * u128::from(self.up)).div_ceil(u128::from(self.down)) as u64
    }

    pub(super) fn accept(&mut self, source_frame: &[i16]) {
        let sum: i32 = source_frame.iter().map(|&sample| i32::from(sample)).sum();
        let scale = 1.0 / (32_768.0 * f32::from(self.format.channels));
        self.source.push_back(sum as f32 * scale);
        self.frames += 1;
        self.render(false);
    }

    pub(super) fn finish(&mut self) {
        self.render(true);
    }

    pub(super) fn input_end(&self) -> u64 {
        self.frames
    }

    fn render(&mut self, eof: bool) {
        let output_end = self.output_at(self.frames);
        let from = self.frames - self.source.len() as u64;
        let mut next = self.first + self.pcm.len() as u64;
        while next < output_end {
            let center = next * self.down;
            let high = center + self.radius;
            let last = high / self.up;
            // Future samples influence the filter. Wait for them while streaming and zero-pad only at EOF.
            if last >= self.frames && !eof {
                break;
            }
            let start = center.saturating_sub(self.radius).div_ceil(self.up);
            let mut sum = 0.0;
            for frame in start..=last.min(self.frames - 1) {
                let tap = (high - frame * self.up) as usize;
                sum += f64::from(self.source[(frame - from) as usize]) * f64::from(self.taps[tap]);
            }
            let value = (sum * self.up as f64) as f32 * 32_768.0;
            self.pcm.push(value.round_ties_even() as i16);
            next += 1;
        }
        let keep = (next * self.down)
            .saturating_sub(self.radius)
            .div_ceil(self.up)
            .min(self.frames);
        self.source.drain(..(keep - from) as usize);
    }

    pub(super) fn window(&self) -> NormalizedWindow<'_> {
        NormalizedWindow {
            pcm: &self.pcm,
            first: self.first,
        }
    }

    pub(super) fn retain_from(&mut self, source_first: u64) {
        let keep = self.output_at(source_first);
        let count = ((keep - self.first) as usize).min(self.pcm.len());
        self.pcm.drain(..count);
        self.first += count as u64;
    }
}

fn gcd(mut left: u64, mut right: u64) -> u64 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}

fn bessel_zero(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let quarter_square = x * x / 4.0;
    for k in 1..50 {
        term *= quarter_square / f64::from(k * k);
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsampling_rejects_high_frequencies_and_keeps_the_entire_fractional_tail() {
        let format = InputFormat {
            sample_rate: 44_100,
            channels: 2,
        };
        let mut pass = Normalization::new(format).unwrap();
        let mut reject = Normalization::new(format).unwrap();
        for frame in 0..4411 {
            let signal =
                |hz: f64| (12_000.0 * (2.0 * PI * hz * f64::from(frame) / 44_100.0).sin()) as i16;
            pass.accept(&[signal(1000.0), 0]);
            reject.accept(&[signal(12_000.0), 0]);
        }
        pass.finish();
        reject.finish();
        assert_eq!(pass.window().pcm.len(), 1601);
        assert_eq!(reject.window().pcm.len(), 1601);
        assert!(
            pass.window().pcm[32..1568]
                .iter()
                .any(|&value| value > 5900)
        );
        assert!(
            reject.window().pcm[32..1568]
                .iter()
                .all(|value| value.unsigned_abs() < 30)
        );
    }
}
