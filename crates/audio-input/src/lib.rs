//! Local microphone capture. Opening a stream, accepting its first PCM block, and draining its last block are distinct events.

pub mod cue;
pub mod output;
mod meter;
mod native;
pub use native::{
    list_input_devices, list_playback_devices, start_input, start_source, start_source_timed,
};

use cpal::{FromSample, Sample};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

// 512 KiB of reusable PCM space independent of session duration. Reserve it before opening the microphone.
const BLOCK_COUNT: usize = 64;
const BLOCK_SAMPLES: usize = 4096;

/// Format of the delivered, interleaved signed PCM16 samples. No resampling or channel mixing is performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Exactly one source, snapshotted at Start. Playback never falls back to a default microphone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureSource {
    Input(Option<String>),
    Playback(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    /// Discovery, device configuration, native stream, or thread startup failed.
    Input(String),
    /// The storage/consumer callback rejected a block; its message is preserved.
    Consumer(String),
    /// The consumer could not keep up. Capture stopped at the first missing block.
    Overrun,
    /// Stop completed without a single nonempty accepted block.
    NoFrames,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(message) => write!(f, "Audio input: {message}"),
            Self::Consumer(message) => write!(f, "Audio consumer: {message}"),
            Self::Overrun => f.write_str(
                "Capture stopped: the audio consumer fell behind and the input buffer filled",
            ),
            Self::NoFrames => f.write_str("Capture stopped before any frames were accepted"),
        }
    }
}

impl std::error::Error for InputError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputStatus {
    Starting,
    Ready,
    Failed(InputError),
}

struct State {
    accepted: AtomicU64,
    endpoint_name: OnceLock<String>,
    levels: Mutex<meter::History>,
    source_error: OnceLock<InputError>,
    consumer_error: OnceLock<InputError>,
    shutdown: SyncSender<Shutdown>,
}

enum Shutdown {
    Requested,
    CallbackEnded,
}

impl State {
    fn error(&self) -> Option<&InputError> {
        // A storage failure while draining an interrupted stream must still reach the caller.
        self.consumer_error
            .get()
            .or_else(|| self.source_error.get())
    }

    fn fail(&self, error: InputError) {
        let slot = match &error {
            InputError::Consumer(_) => &self.consumer_error,
            _ => &self.source_error,
        };
        let _ = slot.set(error);
        let _ = self.shutdown.try_send(Shutdown::Requested);
    }

    fn result(&self) -> Result<u64, InputError> {
        if let Some(error) = self.error() {
            return Err(error.clone());
        }
        match self.accepted.load(Ordering::Acquire) {
            0 => Err(InputError::NoFrames),
            frames => Ok(frames),
        }
    }
}

/// Sendable controller. Its owner thread releases the native microphone on stop or terminal failure. Dropping the handle also stops and drains; use `stop` to observe the result.
#[must_use = "dropping the session stops capture"]
pub struct InputSession {
    state: Arc<State>,
    owner: Option<JoinHandle<Result<u64, InputError>>>,
    released: Receiver<()>,
}

impl InputSession {
    /// Nonblocking snapshot. `Ready` requires at least one successful nonempty consumer call; terminal errors take precedence.
    pub fn status(&self) -> InputStatus {
        if let Some(error) = self.state.error() {
            InputStatus::Failed(error.clone())
        } else if self.accepted_frames() > 0 {
            InputStatus::Ready
        } else {
            InputStatus::Starting
        }
    }

    /// Frames acknowledged by the consumer, including an accepted prefix of a failed capture. Queued frames are excluded.
    pub fn accepted_frames(&self) -> u64 {
        self.state.accepted.load(Ordering::Acquire)
    }

    /// Up to 64 measured 25 ms RMS levels, oldest first. 0..100 maps -60..0 dBFS; no fresh accepted PCM returns an empty vector, measured silence returns zeroes.
    pub fn levels(&self) -> Vec<u8> {
        self.meter_snapshot().1
    }

    /// The observation number of the newest level and its chronological history. An empty snapshot has no current observation.
    pub fn meter_snapshot(&self) -> (u64, Vec<u8>) {
        if self.state.error().is_some() {
            return (0, Vec::new());
        }
        self.state
            .levels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot(Instant::now())
    }

    /// Stop native delivery, drain the queued prefix in order and join the consumer. Run off the UI thread: this waits for in-flight writes and cannot interrupt a stalled consumer.
    pub fn stop(mut self) -> Result<u64, InputError> {
        self.finish()
    }

    /// Signal release without waiting for disk or another source. A group can signal all streams first, then call `stop` on each to join and inspect its drain.
    pub fn request_stop(&self) {
        let _ = self.state.shutdown.try_send(Shutdown::Requested);
    }

    /// Once per handoff, after `request_stop`. A panic during native teardown is not proof the endpoint was released.
    pub fn wait_for_device_release(&self) -> Result<(), InputError> {
        self.released
            .recv()
            .map_err(|_| InputError::Input("Native stream release was not confirmed.".into()))
    }

    fn finish(&mut self) -> Result<u64, InputError> {
        if let Some(owner) = self.owner.take() {
            self.request_stop();
            owner
                .join()
                .map_err(|_| InputError::Input("capture thread panicked".into()))?
        } else {
            self.state.result()
        }
    }
}

impl Drop for InputSession {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

struct Block {
    format: InputFormat,
    samples: Vec<i16>,
    captured: Instant,
}

struct Producer {
    state: Arc<State>,
    free: Receiver<Vec<i16>>,
    filled: SyncSender<Block>,
}

impl Drop for Producer {
    fn drop(&mut self) {
        // Some drivers tear down delivery without reporting an error. Only the owner knows whether shutdown was requested first.
        let _ = self.state.shutdown.try_send(Shutdown::CallbackEnded);
    }
}

impl Producer {
    fn push<T: Sample>(&mut self, format: InputFormat, samples: &[T])
    where
        i16: FromSample<T>,
    {
        if samples.is_empty() || self.state.error().is_some() {
            return;
        }
        let channels = usize::from(format.channels);
        if channels == 0 || channels > BLOCK_SAMPLES || format.sample_rate == 0 {
            self.state
                .fail(InputError::Input("invalid input format".into()));
            return;
        }
        let complete = samples.len() - samples.len() % channels;
        // A callback may exceed one block. Never split a frame or wait on the storage worker from the device callback.
        let limit = BLOCK_SAMPLES - BLOCK_SAMPLES % channels;
        let captured = Instant::now();
        for part in samples[..complete].chunks(limit) {
            let mut pcm = match self.free.try_recv() {
                Ok(buffer) => buffer,
                Err(TryRecvError::Empty) => {
                    self.state.fail(InputError::Overrun);
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.state
                        .fail(InputError::Consumer("consumer disconnected".into()));
                    return;
                }
            };
            pcm.clear();
            pcm.extend(part.iter().copied().map(i16::from_sample));
            // There are only BLOCK_COUNT buffers in existence, including this one, so the filled queue has a free slot.
            if self
                .filled
                .try_send(Block {
                    format,
                    samples: pcm,
                    captured,
                })
                .is_err()
            {
                self.state
                    .fail(InputError::Consumer("consumer disconnected".into()));
                return;
            }
        }
        if complete != samples.len() {
            self.state
                .fail(InputError::Input("incomplete interleaved frame".into()));
        }
    }
}

fn consume_blocks(
    queue: Receiver<Block>,
    recycle: SyncSender<Vec<i16>>,
    state: Arc<State>,
    mut consumer: impl FnMut(InputFormat, &[i16], Instant, Option<&str>) -> Result<(), String>,
) {
    let mut meter = meter::Meter::default();
    for block in queue {
        let frames = block.samples.len() / usize::from(block.format.channels);
        let write = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            consumer(
                block.format,
                &block.samples,
                block.captured,
                state.endpoint_name.get().map(String::as_str),
            )
        }))
        .unwrap_or_else(|_| Err("consumer panicked".into()));
        if let Err(message) = write {
            state.fail(InputError::Consumer(message));
            break;
        }
        // The device callback does no metering. A slow HUD reader can at most miss a snapshot; it cannot stall storage or native capture.
        if meter.observe(block.format, &block.samples, block.captured)
            && let Ok(mut levels) = state.levels.try_lock()
        {
            *levels = meter.history.clone();
        }
        state.accepted.fetch_add(frames as u64, Ordering::Release);
        // After stop the free-list receiver is gone. The filled queue must still be drained.
        let _ = recycle.try_send(block.samples);
    }
}

// CPAL's platform implementations can unwind during discovery or stream teardown. Convert those failures at the native boundary so the writer is still joined.
fn guard_native<T>(operation: impl FnOnce() -> Result<T, InputError>) -> Result<T, InputError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation))
        .unwrap_or_else(|_| Err(InputError::Input("native audio backend panicked".into())))
}

#[cfg(test)]
fn launch<S, Open, Consumer>(open: Open, mut consumer: Consumer) -> Result<InputSession, InputError>
where
    Open: FnOnce(Producer) -> Result<S, InputError> + Send + 'static,
    Consumer: FnMut(InputFormat, &[i16]) -> Result<(), String> + Send + 'static,
{
    launch_timed(
        open,
        move |format, samples, _, _| consumer(format, samples),
        |_, _| {},
    )
}

fn launch_timed<S, Open, Consumer, Ended>(
    open: Open,
    consumer: Consumer,
    ended: Ended,
) -> Result<InputSession, InputError>
where
    Open: FnOnce(Producer) -> Result<S, InputError> + Send + 'static,
    Consumer:
        FnMut(InputFormat, &[i16], Instant, Option<&str>) -> Result<(), String> + Send + 'static,
    Ended: FnOnce(u64, Option<&InputError>) + Send + 'static,
{
    let (shutdown, stop) = mpsc::sync_channel(1);
    let state = Arc::new(State {
        accepted: AtomicU64::new(0),
        endpoint_name: OnceLock::new(),
        levels: Mutex::new(meter::History::default()),
        source_error: OnceLock::new(),
        consumer_error: OnceLock::new(),
        shutdown,
    });
    let (started, startup) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let owner_state = state.clone();
    let owner = thread::Builder::new()
        .name("audio-input".into())
        .spawn(move || {
            let (recycle, free) = mpsc::sync_channel(BLOCK_COUNT);
            let (filled, queue) = mpsc::sync_channel::<Block>(BLOCK_COUNT);
            for _ in 0..BLOCK_COUNT {
                recycle
                    .send(Vec::with_capacity(BLOCK_SAMPLES))
                    .expect("pool receiver is local");
            }
            let writer_state = owner_state.clone();
            let writer = thread::Builder::new()
                .name("pcm-consumer".into())
                .spawn(move || consume_blocks(queue, recycle, writer_state, consumer))
                .map_err(|e| InputError::Input(e.to_string()))?;
            let input = Producer {
                state: owner_state.clone(),
                free,
                filled,
            };
            let result = guard_native(|| {
                let stream = open(input)?;
                let _ = started.send(());
                let reason = stop.recv();
                // The callback alone owns the filled sender. Dropping the stream first lets in-flight callbacks finish, then signals EOF to the writer.
                drop(stream);
                let _ = release.send(());
                if let Ok(Shutdown::CallbackEnded) = reason {
                    return Err(InputError::Input(
                        "audio input delivery ended unexpectedly".into(),
                    ));
                }
                Ok(())
            });
            drop(release);
            if let Err(error) = result {
                owner_state.fail(error);
            }
            writer
                .join()
                .map_err(|_| InputError::Consumer("consumer thread panicked".into()))?;
            let result = owner_state.result();
            ended(
                owner_state.accepted.load(Ordering::Acquire),
                result.as_ref().err(),
            );
            result
        })
        .map_err(|e| InputError::Input(e.to_string()))?;
    let session = InputSession {
        state,
        owner: Some(owner),
        released,
    };
    if startup.recv().is_err() {
        return Err(session
            .stop()
            .err()
            .unwrap_or_else(|| InputError::Input("stream did not start".into())));
    }
    Ok(session)
}

#[cfg(test)]
mod tests;
