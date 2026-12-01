//! Bounded stereo PCM output to the system's default device.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

struct Queue {
    frames: Box<[AtomicU64]>,
    read: AtomicU64,
    written: AtomicU64,
}

impl Queue {
    fn new(capacity: usize) -> Self {
        assert!(capacity.is_power_of_two());
        Self {
            frames: (0..capacity).map(|_| AtomicU64::new(0)).collect(),
            read: AtomicU64::new(0),
            written: AtomicU64::new(0),
        }
    }

    fn available(&self) -> usize {
        let written = self.written.load(Ordering::Relaxed);
        let read = self.read.load(Ordering::Acquire);
        self.frames.len() - written.wrapping_sub(read) as usize
    }

    fn write(&self, frames: &[[f32; 2]]) -> usize {
        let count = frames.len().min(self.available());
        let position = self.written.load(Ordering::Relaxed);
        let mask = self.frames.len() - 1;
        // The producer publishes the write cursor after the batch. The consumer publishes its read cursor before any of these slots can be reused.
        for (index, &[left, right]) in frames[..count].iter().enumerate() {
            let packed = u64::from(left.to_bits()) | (u64::from(right.to_bits()) << 32);
            self.frames[(position.wrapping_add(index as u64) as usize) & mask]
                .store(packed, Ordering::Relaxed);
        }
        self.written
            .store(position.wrapping_add(count as u64), Ordering::Release);
        count
    }

    fn fill<T: SizedSample + FromSample<f32>>(
        &self,
        output: &mut [T],
        channels: usize,
        generation: &AtomicU64,
        active: u64,
    ) -> usize {
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        let count = if generation.load(Ordering::Acquire) == active {
            (written.wrapping_sub(read) as usize).min(output.len() / channels)
        } else {
            0
        };
        let (audio, silence) = output.split_at_mut(count * channels);
        silence.fill(T::EQUILIBRIUM);
        let mask = self.frames.len() - 1;
        for (index, frame) in audio.chunks_exact_mut(channels).enumerate() {
            let packed = self.frames[(read.wrapping_add(index as u64) as usize) & mask]
                .load(Ordering::Relaxed);
            let left = f32::from_bits(packed as u32);
            let right = f32::from_bits((packed >> 32) as u32);
            if channels == 1 {
                frame[0] = output_sample((left + right) * 0.5);
            } else {
                frame[0] = output_sample(left);
                frame[1] = output_sample(right);
                frame[2..].fill(T::EQUILIBRIUM);
            }
        }
        if count != 0 && generation.load(Ordering::Acquire) != active {
            audio.fill(T::EQUILIBRIUM);
            return 0;
        }
        self.read
            .store(read.wrapping_add(count as u64), Ordering::Release);
        count
    }

    fn read_frames(&self) -> u64 {
        self.read.load(Ordering::Acquire)
    }
}

fn output_sample<T: FromSample<f32>>(value: f32) -> T {
    // +1.0 is outside the range of CPAL's signed integer conversion.
    T::from_sample_(value.clamp(-1.0, 1.0_f32.next_down()))
}

struct OutputState {
    queue: Queue,
    anchor: Instant,
    last_callback_ns: AtomicU64,
    tail_deadline_ns: AtomicU64,
    eof: AtomicBool,
    tail_confirmed: AtomicBool,
    error: OnceLock<String>,
}

fn nanos(duration: Duration) -> u64 {
    duration.as_nanos().min(u128::from(u64::MAX)) as u64
}

/// Read-only clock handle. Counts submitted PCM frames, excluding underflow silence; the device may still buffer preceding frames.
#[derive(Clone)]
pub struct PlaybackPosition(Arc<OutputState>);

impl PlaybackPosition {
    pub fn frames(&self) -> u64 {
        self.0.queue.read_frames()
    }
}

/// A producer-owned CPAL stream. Open, feed, start and drop on the playback worker. Cancellation changes `generation` so stale callbacks only emit silence.
pub struct PlaybackOutput {
    stream: cpal::Stream,
    state: Arc<OutputState>,
    start_ns: Option<u64>,
    rate: u32,
}

impl PlaybackOutput {
    pub fn open(generation: Arc<AtomicU64>, active: u64) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or("No default audio output device is available.")?;
        let supported = device
            .default_output_config()
            .map_err(|error| error.to_string())?;
        let config = supported.config();
        let rate = config.sample_rate.0;
        if !(1..=768_000).contains(&rate) || config.channels == 0 {
            return Err("The default device has an invalid audio format.".into());
        }
        // At most a quarter-second of stereo PCM, rounded to a power of two for cheap cursor wrap.
        let capacity = ((rate / 8) as usize).max(64).next_power_of_two();
        let state = Arc::new(OutputState {
            queue: Queue::new(capacity),
            anchor: Instant::now(),
            last_callback_ns: AtomicU64::new(0),
            tail_deadline_ns: AtomicU64::new(0),
            eof: AtomicBool::new(false),
            tail_confirmed: AtomicBool::new(false),
            error: OnceLock::new(),
        });
        macro_rules! output {
            ($sample:ty) => {
                build::<$sample>(&device, &config, state.clone(), generation, active)
            };
        }
        let stream = match supported.sample_format() {
            SampleFormat::I8 => output!(i8),
            SampleFormat::I16 => output!(i16),
            SampleFormat::I24 => output!(cpal::I24),
            SampleFormat::I32 => output!(i32),
            SampleFormat::I64 => output!(i64),
            SampleFormat::U8 => output!(u8),
            SampleFormat::U16 => output!(u16),
            SampleFormat::U32 => output!(u32),
            SampleFormat::U64 => output!(u64),
            SampleFormat::F32 => output!(f32),
            SampleFormat::F64 => output!(f64),
            format => return Err(format!("Unsupported audio output format: {format}.")),
        }
        .map_err(|error| error.to_string())?;
        Ok(Self {
            stream,
            state,
            start_ns: None,
            rate,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn position(&self) -> PlaybackPosition {
        PlaybackPosition(self.state.clone())
    }

    pub fn available(&self) -> usize {
        self.state.queue.available()
    }

    pub fn capacity(&self) -> usize {
        self.state.queue.frames.len()
    }

    pub fn push(&mut self, frames: &[[f32; 2]]) -> usize {
        self.state.queue.write(frames)
    }

    pub fn start(&mut self) -> Result<(), String> {
        self.stream.play().map_err(|error| error.to_string())?;
        self.start_ns = Some(nanos(self.state.anchor.elapsed()));
        Ok(())
    }

    pub fn end_input(&mut self) {
        self.state.eof.store(true, Ordering::Release);
    }

    /// True when the output callback has observed the queue ending and the device's estimated presentation time for the tail has elapsed.
    pub fn drained(&self) -> bool {
        self.state.tail_confirmed.load(Ordering::Acquire)
            && nanos(self.state.anchor.elapsed())
                >= self.state.tail_deadline_ns.load(Ordering::Relaxed)
    }

    pub fn error(&self) -> Option<String> {
        if let Some(error) = self.state.error.get() {
            return Some(error.clone());
        }
        let start = self.start_ns?;
        let last = start.max(self.state.last_callback_ns.load(Ordering::Relaxed));
        if nanos(self.state.anchor.elapsed()).saturating_sub(last) > nanos(Duration::from_secs(3)) {
            return Some("The audio output device stopped responding.".into());
        }
        None
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    state: Arc<OutputState>,
    generation: Arc<AtomicU64>,
    active: u64,
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    let channels = usize::from(config.channels);
    let rate = f64::from(config.sample_rate.0);
    let error = state.clone();
    device.build_output_stream(
        config,
        move |output: &mut [T], info| {
            let now = nanos(state.anchor.elapsed());
            state.last_callback_ns.store(now, Ordering::Relaxed);
            let written = state.queue.fill(output, channels, &generation, active);
            if written != 0 {
                let timestamp = info.timestamp();
                let lead = timestamp
                    .playback
                    .duration_since(&timestamp.callback)
                    .unwrap_or_default();
                let duration = Duration::from_secs_f64(written as f64 / rate);
                // Clamp unreliable endpoint timestamps to the same budget as a stalled callback.
                let tail = lead.saturating_add(duration).min(Duration::from_secs(3));
                state
                    .tail_deadline_ns
                    .store(now.saturating_add(nanos(tail)), Ordering::Relaxed);
            }
            if state.eof.load(Ordering::Acquire)
                && state.queue.available() == state.queue.frames.len()
            {
                state.tail_confirmed.store(true, Ordering::Release);
            }
        },
        move |failure| {
            let _ = error.error.set(failure.to_string());
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_never_advances_its_clock_for_underrun_silence_or_cancelled_frames() {
        let generation = AtomicU64::new(1);
        let queue = Queue::new(4);
        let mut first = [99i16; 6];
        assert_eq!(queue.write(&[[0.25, -0.25], [-0.5, 0.5]]), 2);
        assert_eq!(queue.fill(&mut first, 2, &generation, 1), 2);
        assert_eq!(first, [8192, -8192, -16384, 16384, 0, 0]);
        assert_eq!(queue.read_frames(), 2);

        assert_eq!(queue.write(&[[0.5, 0.0]; 8]), 4);
        generation.store(2, Ordering::Release);
        let mut cancelled = [99i16; 4];
        assert_eq!(queue.fill(&mut cancelled, 2, &generation, 1), 0);
        assert_eq!(cancelled, [0; 4]);
        assert_eq!(queue.read_frames(), 2);
    }

    #[test]
    fn reusable_queue_preserves_order_when_the_writer_wraps() {
        let generation = AtomicU64::new(1);
        let queue = Queue::new(4);
        assert_eq!(queue.write(&[[0.125, 0.125]; 3]), 3);
        let mut first = [0f32; 1];
        queue.fill(&mut first, 1, &generation, 1);
        assert_eq!(first, [0.125]);
        assert_eq!(queue.write(&[[0.25, 0.25]; 3]), 2);
        let mut second = [0f32; 5];
        queue.fill(&mut second, 1, &generation, 1);
        assert_eq!(second, [0.125, 0.125, 0.25, 0.25, 0.0]);
    }
}
