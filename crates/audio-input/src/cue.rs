//! Short, best-effort cues on the system's default audio output.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const MAX_WAV_BYTES: usize = 1024 * 1024;
const MAX_SAMPLE_RATE: u32 = 384_000;
const MAX_START_DELAY: Duration = Duration::from_millis(300);
const MAX_READY_DELAY: Duration = Duration::from_millis(900);
const MAX_ERROR_SLOT_WAIT: Duration = Duration::from_secs(3);
const DEVICE_OPEN_BUDGET: Duration = Duration::from_millis(900);
const OUTPUT_WAIT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Started,
    Completed,
    CaptureError,
}

/// Check a regular RIFF/WAVE file of at most 1 MiB containing less than 200 ms of mono or stereo integer PCM (8, 16, 24 or 32 bits, up to 384 kHz).
pub fn validate_custom(path: &Path) -> io::Result<()> {
    Wav::parse(&read_custom(path)?).map(|_| ())
}

/// Dispatch a best-effort cue without waiting for the file or audio device. A custom file that cannot be read falls back to the built-in sound.
pub fn play(kind: Kind, custom: Option<PathBuf>) {
    let _ = try_play(kind, custom.as_deref(), Instant::now());
}

/// Dispatch without waiting for the file or audio device. `false` means another cue is using the output and the caller may retry with the same request time. `true` means no retry, not that the cue was audible.
pub fn try_play(kind: Kind, custom: Option<&Path>, requested: Instant) -> bool {
    try_play_cancellable(kind, custom, requested, CueCancellation::default())
}

/// One take can invalidate a pending or opening start sound without affecting a previously completed take.
#[derive(Clone, Default)]
pub struct CueCancellation(Arc<AtomicBool>);

impl CueCancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    fn allows(&self, epoch: u64) -> bool {
        !self.0.load(Ordering::Acquire) && output_allowed(epoch)
    }
}

pub fn try_play_cancellable(
    kind: Kind, custom: Option<&Path>, requested: Instant, cancellation: CueCancellation,
) -> bool {
    let epoch = OUTPUT_EPOCH.load(Ordering::Acquire);
    let slot_wait = match kind {
        Kind::Started => MAX_START_DELAY,
        Kind::Completed => MAX_READY_DELAY,
        Kind::CaptureError => MAX_ERROR_SLOT_WAIT,
    };
    if requested.elapsed() >= slot_wait || !cancellation.allows(epoch) {
        return true;
    }
    let Some(slot) = PlaybackSlot::claim() else {
        return false;
    };
    // Error playback gets its own deadline after a cancelled ready cue releases the slot.
    let (requested, max_delay) = if kind == Kind::CaptureError {
        (Instant::now(), MAX_READY_DELAY)
    } else {
        (requested, slot_wait)
    };
    let custom = custom.filter(|_| kind != Kind::CaptureError).map(Path::to_owned);
    let _ = thread::Builder::new()
        .name("audio-cue".into())
        .spawn(move || {
            let _slot = slot;
            let clip = custom
                .as_deref()
                .and_then(|path| read_custom(path).ok())
                .and_then(|bytes| Wav::parse(&bytes).ok().map(Wav::decode))
                .unwrap_or_else(|| Clip::builtin(kind));
            play_clip(clip, requested, max_delay, epoch, cancellation);
        });
    true
}

// No backlog or overlapping streams: even a blocked file or sound backend can occupy only one cue worker.
static PLAYING: AtomicBool = AtomicBool::new(false);
static OUTPUT_EPOCH: AtomicU64 = AtomicU64::new(0);
static PLAYBACK_INPUTS: AtomicUsize = AtomicUsize::new(0);

fn output_allowed(epoch: u64) -> bool {
    PLAYBACK_INPUTS.load(Ordering::Acquire) == 0 && OUTPUT_EPOCH.load(Ordering::Acquire) == epoch
}

/// Invalidate pending cues before opening a playback input. The capture controller owns this guard.
pub struct PlaybackBlock {
    _owned: (),
}

impl PlaybackBlock {
    pub fn begin() -> Self {
        PLAYBACK_INPUTS.fetch_add(1, Ordering::AcqRel);
        OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel);
        Self { _owned: () }
    }
}

impl Drop for PlaybackBlock {
    fn drop(&mut self) {
        PLAYBACK_INPUTS.fetch_sub(1, Ordering::Release);
    }
}

struct PlaybackSlot;

impl PlaybackSlot {
    fn claim() -> Option<Self> {
        PLAYING
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .ok()?;
        Some(Self)
    }
}

impl Drop for PlaybackSlot {
    fn drop(&mut self) {
        PLAYING.store(false, Ordering::Relaxed);
    }
}

fn play_clip(
    clip: Clip, requested: Instant, max_delay: Duration, epoch: u64, cancellation: CueCancellation,
) -> Option<()> {
    if requested.elapsed() >= max_delay || !cancellation.allows(epoch) {
        return None;
    }
    // A cold endpoint can spend longer opening than the cue may wait behind another cue. Give device setup its own budget.
    let opening = Instant::now();
    let device = cpal::default_host().default_output_device()?;
    let supported = device.default_output_config().ok()?;
    let config = supported.config();
    let rate = config.sample_rate.0;
    if config.channels == 0 || rate <= 5 || rate > MAX_SAMPLE_RATE {
        return None;
    }

    let frames = clip.at_rate(rate);
    let (signal, finished) = mpsc::sync_channel(1);
    let permit = (epoch, cancellation.clone());
    let stream = match supported.sample_format() {
        SampleFormat::I8 => output::<i8>(&device, &config, frames, signal, permit),
        SampleFormat::I16 => output::<i16>(&device, &config, frames, signal, permit),
        SampleFormat::I24 => output::<cpal::I24>(&device, &config, frames, signal, permit),
        SampleFormat::I32 => output::<i32>(&device, &config, frames, signal, permit),
        SampleFormat::I64 => output::<i64>(&device, &config, frames, signal, permit),
        SampleFormat::U8 => output::<u8>(&device, &config, frames, signal, permit),
        SampleFormat::U16 => output::<u16>(&device, &config, frames, signal, permit),
        SampleFormat::U32 => output::<u32>(&device, &config, frames, signal, permit),
        SampleFormat::U64 => output::<u64>(&device, &config, frames, signal, permit),
        SampleFormat::F32 => output::<f32>(&device, &config, frames, signal, permit),
        SampleFormat::F64 => output::<f64>(&device, &config, frames, signal, permit),
        _ => return None,
    }
    .ok()?;
    if opening.elapsed() >= DEVICE_OPEN_BUDGET || !cancellation.allows(epoch) {
        return None;
    }
    stream.play().ok()?;

    // The callback fills device buffers ahead of playback. Keep the stream alive for the queued tail, within a fixed budget even if a driver stalls.
    let mut remaining = OUTPUT_WAIT;
    while !remaining.is_zero() && cancellation.allows(epoch) {
        let step = remaining.min(Duration::from_millis(10));
        remaining -= step;
        match finished.recv_timeout(step) {
            Ok(Some(tail)) => remaining = tail.min(OUTPUT_WAIT),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            _ => break,
        }
    }
    Some(())
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    frames: Vec<[f32; 2]>,
    signal: mpsc::SyncSender<Option<Duration>>,
    (epoch, cancellation): (u64, CueCancellation),
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    let mut frames = frames.into_iter();
    let error_signal = signal.clone();
    let channels = usize::from(config.channels);
    let rate = f64::from(config.sample_rate.0);
    device.build_output_stream(
        config,
        move |samples: &mut [T], info| {
            if !cancellation.allows(epoch) {
                samples.fill(T::EQUILIBRIUM);
                let _ = signal.try_send(None);
                return;
            }
            let written = frames.len().min(samples.len() / channels);
            let (audio, silence) = samples.split_at_mut(written * channels);
            silence.fill(T::EQUILIBRIUM);
            for (frame, [left, right]) in audio.chunks_exact_mut(channels).zip(frames.by_ref()) {
                if channels == 1 {
                    frame[0] = output_sample(0.5 * (left + right));
                } else {
                    frame[0] = output_sample(left);
                    frame[1] = output_sample(right);
                    frame[2..].fill(T::EQUILIBRIUM);
                }
            }
            if written != 0 && frames.len() == 0 {
                let timestamp = info.timestamp();
                let lead = timestamp
                    .playback
                    .duration_since(&timestamp.callback)
                    .unwrap_or_default();
                let sound = Duration::from_secs_f64(written as f64 / rate);
                let tail = lead
                    .saturating_add(sound)
                    .saturating_add(Duration::from_millis(10));
                let _ = signal.try_send(Some(tail));
            }
        },
        move |_| {
            let _ = error_signal.try_send(None);
        },
        None,
    )
}

fn output_sample<T: FromSample<f32>>(value: f32) -> T {
    // PCM32 and interpolation can round up to +1.0; CPAL's integer conversion requires an exclusive upper bound.
    T::from_sample_(value.clamp(-1.0, 1.0_f32.next_down()))
}

struct Clip {
    sample_rate: u32,
    frames: Vec<[f32; 2]>,
}

impl Clip {
    fn at_rate(self, rate: u32) -> Vec<[f32; 2]> {
        if rate == self.sample_rate {
            return self.frames;
        }
        let clock = u64::from(rate);
        let source = u64::from(self.sample_rate);
        // Round up to a device frame, except when rounding would reach the exclusive 200 ms limit.
        let count = (self.frames.len() as u64 * clock)
            .div_ceil(source)
            .min((clock - 1) / 5);
        (0..count)
            .map(|frame| {
                let position = frame * source;
                let index = (position / clock) as usize;
                let fraction = (position % clock) as f32 / rate as f32;
                let first = self.frames[index];
                let next = self.frames[(index + 1).min(self.frames.len() - 1)];
                [0, 1].map(|ch| first[ch] + fraction * (next[ch] - first[ch]))
            })
            .collect()
    }

    fn builtin(kind: Kind) -> Self {
        const RATE: u32 = 48_000;
        let duration_ms = match kind {
            Kind::Started => 90,
            Kind::Completed => 135,
            Kind::CaptureError => 185,
        };
        let frames = (0..RATE * duration_ms / 1000)
            .map(|frame| {
                let time = frame as f32 / RATE as f32;
                let sample = match kind {
                    Kind::Started => tone(time, 660.0, 0.090),
                    Kind::Completed => tone(time, 784.0, 0.064) + tone(time - 0.055, 1047.0, 0.080),
                    Kind::CaptureError => tone(time, 520.0, 0.073)
                        + tone(time - 0.086, 286.0, 0.099)
                        + 0.35 * tone(time - 0.086, 572.0, 0.099),
                };
                [sample; 2]
            })
            .collect();
        Self {
            sample_rate: RATE,
            frames,
        }
    }
}

fn tone(time: f32, hz: f32, duration: f32) -> f32 {
    const ATTACK: f32 = 0.008;
    if !(0.0..duration).contains(&time) {
        return 0.0;
    }
    let envelope = if time < ATTACK {
        time / ATTACK
    } else {
        (duration - time) / (duration - ATTACK)
    };
    0.125 * envelope * envelope * (std::f32::consts::TAU * hz * time).sin()
}

fn read_custom(path: &Path) -> io::Result<Vec<u8>> {
    // Check before opening so ordinary special files (e.g. Unix named pipes) are rejected without opening them.
    check_metadata(&fs::metadata(path)?)?;
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    check_metadata(&metadata)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_WAV_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn check_metadata(metadata: &Metadata) -> io::Result<()> {
    if !metadata.is_file() || metadata.len() > MAX_WAV_BYTES as u64 {
        return Err(invalid("Cue must be a regular WAV file of at most 1 MiB"));
    }
    Ok(())
}

struct Wav<'a> {
    sample_rate: u32,
    sample_bytes: usize,
    frame_bytes: usize,
    pcm: &'a [u8],
}

impl<'a> Wav<'a> {
    fn parse(bytes: &'a [u8]) -> io::Result<Self> {
        if bytes.len() > MAX_WAV_BYTES {
            return Err(invalid("Cue WAV exceeds 1 MiB"));
        }
        if bytes.len() < 12
            || &bytes[..4] != b"RIFF"
            || &bytes[8..12] != b"WAVE"
            || le_u32(&bytes[4..]) as usize != bytes.len() - 8
        {
            return Err(invalid("Cue is not a complete RIFF/WAVE file"));
        }
        let (mut format, mut pcm) = (None, None);
        let mut rest = &bytes[12..];
        while !rest.is_empty() {
            let bad_chunk = || invalid("Cue WAV contains a truncated chunk");
            let (header, body) = rest.split_at_checked(8).ok_or_else(bad_chunk)?;
            let len = le_u32(&header[4..]) as usize;
            let padded = len.checked_add(len % 2).ok_or_else(bad_chunk)?;
            let (chunk, next) = body.split_at_checked(padded).ok_or_else(bad_chunk)?;
            let field = match &header[..4] {
                b"fmt " => Some(&mut format),
                b"data" => Some(&mut pcm),
                _ => None,
            };
            if let Some(field) = field
                && field.replace(&chunk[..len]).is_some()
            {
                return Err(invalid("Cue WAV repeats its format or audio data"));
            }
            rest = next;
        }
        let format = format.ok_or_else(|| invalid("Cue WAV is missing its format"))?;
        let pcm = pcm.ok_or_else(|| invalid("Cue WAV is missing its audio data"))?;
        Self::from_chunks(format, pcm)
    }

    fn from_chunks(fmt: &[u8], pcm: &'a [u8]) -> io::Result<Self> {
        if fmt.len() < 16 {
            return Err(invalid("Cue WAV format is truncated"));
        }
        let channels = usize::from(le_u16(&fmt[2..]));
        let sample_rate = le_u32(&fmt[4..]);
        let bits = le_u16(&fmt[14..]);
        if !integer_pcm(fmt, bits)
            || !(1..=2).contains(&channels)
            || !(1..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || !matches!(bits, 8 | 16 | 24 | 32)
        {
            return Err(invalid("Cue WAV must be mono or stereo integer PCM"));
        }
        let sample_bytes = usize::from(bits / 8);
        let frame_bytes = channels * sample_bytes;
        if usize::from(le_u16(&fmt[12..])) != frame_bytes
            || le_u32(&fmt[8..]) != sample_rate * frame_bytes as u32
            || pcm.len() % frame_bytes != 0
        {
            return Err(invalid("Cue WAV contains invalid or incomplete PCM frames"));
        }
        let frames = pcm.len() / frame_bytes;
        if frames == 0 || frames * 5 >= sample_rate as usize {
            return Err(invalid("Cue WAV must contain audio shorter than 200 ms"));
        }
        Ok(Self {
            sample_rate,
            sample_bytes,
            frame_bytes,
            pcm,
        })
    }

    fn decode(self) -> Clip {
        let frames = self
            .pcm
            .chunks_exact(self.frame_bytes)
            .map(|frame| {
                let left = pcm_sample(&frame[..self.sample_bytes]);
                let right = if self.frame_bytes == self.sample_bytes {
                    left
                } else {
                    pcm_sample(&frame[self.sample_bytes..])
                };
                [left, right]
            })
            .collect();
        Clip {
            sample_rate: self.sample_rate,
            frames,
        }
    }
}

fn integer_pcm(fmt: &[u8], bits: u16) -> bool {
    // WAVE_FORMAT_EXTENSIBLE also carries integer PCM, including common 24-bit encodings. Its valid bits are left-aligned in the container.
    const PCM_SUBTYPE: [u8; 16] = [
        1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
    ];
    match le_u16(fmt) {
        1 => {
            fmt.len() == 16
                || (fmt.len() >= 18 && usize::from(le_u16(&fmt[16..])) <= fmt.len() - 18)
        }
        0xfffe if fmt.len() >= 40 => {
            (22..=fmt.len() - 18).contains(&usize::from(le_u16(&fmt[16..])))
                && (1..=bits).contains(&le_u16(&fmt[18..]))
                && fmt[24..40] == PCM_SUBTYPE
        }
        _ => false,
    }
}

fn pcm_sample(bytes: &[u8]) -> f32 {
    match *bytes {
        [a] => (f32::from(a) - 128.0) / 128.0,
        [a, b] => f32::from(i16::from_le_bytes([a, b])) / 32_768.0,
        // Left-align signed PCM24 so conversion uses the same scale as PCM32.
        [a, b, c] => i32::from_le_bytes([0, a, b, c]) as f32 / 2_147_483_648.0,
        [a, b, c, d] => i32::from_le_bytes([a, b, c, d]) as f32 / 2_147_483_648.0,
        _ => unreachable!("PCM sample width was validated"),
    }
}

fn le_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(tag: &[u8; 4], body: &[u8], out: &mut Vec<u8>) {
        out.extend(tag);
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        if body.len() % 2 != 0 {
            out.push(0);
        }
    }

    fn wav(channels: u16, rate: u32, bits: u16, pcm: &[u8]) -> Vec<u8> {
        let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
        let mut fmt = Vec::new();
        let align = channels * (bits / 8);
        fmt.extend(1u16.to_le_bytes());
        fmt.extend(channels.to_le_bytes());
        fmt.extend(rate.to_le_bytes());
        fmt.extend((rate * u32::from(align)).to_le_bytes());
        fmt.extend(align.to_le_bytes());
        fmt.extend(bits.to_le_bytes());
        chunk(b"fmt ", &fmt, &mut bytes);
        chunk(b"JUNK", &[0x42], &mut bytes);
        chunk(b"data", pcm, &mut bytes);
        let len = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&len.to_le_bytes());
        bytes
    }

    #[test]
    fn duration_limit_is_strict_at_input_and_output_rates() {
        let valid = wav(1, 8000, 8, &[128; 1599]);
        let clip = Wav::parse(&valid).unwrap().decode();
        assert_eq!(clip.frames.len(), 1599);
        assert_eq!(clip.at_rate(1000).len(), 199);
        for frame_count in [0, 1600, 1601] {
            assert!(Wav::parse(&wav(1, 8000, 8, &vec![128; frame_count])).is_err());
        }
    }

    #[test]
    fn decodes_standard_pcm_depths_and_preserves_channels() {
        let mono8 = wav(1, 48_000, 8, &[0, 128, 192]);
        assert_eq!(
            Wav::parse(&mono8).unwrap().decode().frames,
            [[-1.0, -1.0], [0.0, 0.0], [0.5, 0.5]]
        );
        let stereo16 = wav(2, 48_000, 16, &[0, 128, 0, 64, 0, 0, 0, 192]);
        assert_eq!(
            Wav::parse(&stereo16).unwrap().decode().frames,
            [[-1.0, 0.5], [0.0, -0.5]]
        );
        let mono24 = wav(1, 48_000, 24, &[0, 0, 128, 0, 0, 64]);
        assert_eq!(
            Wav::parse(&mono24).unwrap().decode().frames,
            [[-1.0, -1.0], [0.5, 0.5]]
        );
        let mono32 = wav(1, 48_000, 32, &[0, 0, 0, 128, 0, 0, 0, 64]);
        assert_eq!(
            Wav::parse(&mono32).unwrap().decode().frames,
            [[-1.0, -1.0], [0.5, 0.5]]
        );
    }

    #[test]
    fn accepts_extensible_integer_pcm_but_rejects_extensible_float() {
        let mut bytes = wav(2, 48_000, 32, &[0, 0, 0, 128, 0, 0, 0, 64]);
        bytes[16..20].copy_from_slice(&40u32.to_le_bytes());
        bytes[20..22].copy_from_slice(&0xfffeu16.to_le_bytes());
        let extension = [
            22, 0, 24, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b,
            0x71,
        ];
        bytes.splice(36..36, extension);
        let len = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&len.to_le_bytes());
        assert_eq!(Wav::parse(&bytes).unwrap().decode().frames, [[-1.0, 0.5]]);
        bytes[44] = 3;
        assert!(Wav::parse(&bytes).is_err());
    }

    #[test]
    fn full_scale_pcm_does_not_overflow_packed_24_bit_output() {
        let wav = wav(1, 48_000, 32, &i32::MAX.to_le_bytes());
        let clip = Wav::parse(&wav).unwrap().decode();
        assert_eq!(
            output_sample::<cpal::I24>(clip.frames[0][0]).inner(),
            8_388_607
        );
    }

    #[test]
    fn rejects_truncated_chunks_bad_alignment_and_non_pcm() {
        let mut truncated = wav(1, 48_000, 16, &[1, 2, 3, 4]);
        truncated.pop();
        assert!(Wav::parse(&truncated).is_err());
        let mut huge_chunk = wav(1, 48_000, 16, &[1, 2, 3, 4]);
        huge_chunk[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Wav::parse(&huge_chunk).is_err());
        let partial_frame = wav(2, 48_000, 16, &[1, 2]);
        assert!(Wav::parse(&partial_frame).is_err());
        let mut float = wav(1, 48_000, 32, &[0; 8]);
        float[20] = 3;
        assert!(Wav::parse(&float).is_err());
    }

    #[test]
    fn rejects_a_file_oversized_by_metadata_alone() {
        let mut oversized = wav(1, 48_000, 16, &[0; 16]);
        chunk(b"JUNK", &vec![0; 1_048_576], &mut oversized);
        let len = oversized.len() as u32 - 8;
        oversized[4..8].copy_from_slice(&len.to_le_bytes());
        assert!(Wav::parse(&oversized).is_err());
    }

    #[test]
    fn resampling_interpolates_and_keeps_stereo() {
        let clip = Clip {
            sample_rate: 8000,
            frames: vec![[0.0, 0.5], [0.5, -0.5]],
        };
        assert_eq!(
            clip.at_rate(16_000),
            [[0.0, 0.5], [0.25, 0.0], [0.5, -0.5], [0.5, -0.5]]
        );
    }

    #[test]
    fn a_recent_cue_can_retry_a_busy_output_but_an_expired_cue_cannot() {
        let _busy = PlaybackSlot::claim().expect("only this test uses the playback slot");
        let now = Instant::now();
        assert!(!try_play(Kind::Started, None, now));
        assert!(try_play(Kind::Started, None, now - MAX_START_DELAY));
        assert!(!try_play(Kind::Completed, None, now - MAX_START_DELAY));
        assert!(try_play(Kind::Completed, None, now - MAX_READY_DELAY));
        assert!(!try_play(Kind::CaptureError, None, now - MAX_READY_DELAY));
        assert!(try_play(Kind::CaptureError, None, now - MAX_ERROR_SLOT_WAIT));
        let cancelled = CueCancellation::default();
        let worker = cancelled.clone();
        cancelled.cancel();
        assert!(try_play_cancellable(Kind::Started, None, now, worker.clone()));
        assert!(!worker.allows(OUTPUT_EPOCH.load(Ordering::Acquire)));
    }

    #[test]
    fn default_cues_are_short_soft_and_distinct() {
        let started = Clip::builtin(Kind::Started);
        let completed = Clip::builtin(Kind::Completed);
        let started = started.at_rate(48_000);
        let completed = completed.at_rate(48_000);
        let failed = Clip::builtin(Kind::CaptureError).at_rate(48_000);
        for frames in [&started, &completed, &failed] {
            assert!(!frames.is_empty() && frames.len() < 9600);
            assert_eq!(frames.first(), Some(&[0.0, 0.0]));
            assert!(frames.last().unwrap()[0].abs() < 0.001);
            let peak = frames
                .iter()
                .map(|frame| frame[0].abs())
                .fold(0.0, f32::max);
            assert!((0.08..0.20).contains(&peak));
        }
        assert_ne!(started, completed);
        assert_ne!(failed, completed);
        assert_ne!(failed, started);
    }
}
