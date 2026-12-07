//! Shared speaker inference boundary. Backends normalize their observations here;
//! the recording, word ownership, and presentation code do not know the model.
use crate::transcription::PinnedSpeaker;
use local_asr::{
    Cancellation, speaker_pin_for,
    speaker_stream::{SPEAKER_CHANNELS, SpeakerStream, bundled_speaker_stream},
    verify_file_bytes,
};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    Streaming,
    Batch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities {
    pub delivery: Delivery,
    /// Maximum unreported 16 kHz frames during the stream and after the final flush.
    pub live_lag_frames: u64,
    pub final_lag_frames: u64,
}

/// One 10 ms row starting at the next unreported frame of the input clock.
/// Columns are take-local speaker identities, stable for the backend session.
/// Values are finite activity probabilities; several voices may be active at once.
pub type Observation = [f32; SPEAKER_CHANNELS];

/// Inference takes ordered, fresh 16 kHz PCM. Attaching observations to words
/// requires accepted ASR word timing; no backend owns or revises the transcript.
/// All methods run off the ASR and capture paths. The shared cancellation token
/// must be observed during startup and inference. `poll` drains ready rows only.
pub trait Backend {
    fn push(&mut self, pcm: &[i16]) -> io::Result<()>;
    fn poll(&mut self) -> Vec<Observation>;
    fn finish(&mut self) -> io::Result<()>;
    fn cancel(&mut self);
}

pub trait Factory: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn start(&self, model: &Path, cancel: Cancellation) -> io::Result<Box<dyn Backend + Send>>;
}

pub fn selected() -> Option<impl Factory> {
    bundled_speaker_stream().map(|worker| SortformerFactory { worker })
}

struct SortformerFactory {
    worker: PathBuf,
}

impl Factory for SortformerFactory {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            delivery: Delivery::Streaming,
            live_lag_frames: (9 + 4) * 80 * 16 + 256,
            final_lag_frames: 256,
        }
    }

    fn start(&self, model: &Path, cancel: Cancellation) -> io::Result<Box<dyn Backend + Send>> {
        // Resolve by size and then SHA-256 across every native quant and every
        // persisted user-added catalog. This remains the capability gate for
        // every optional speaker model; similarly sized quants cannot shadow
        // one another.
        let pin = speaker_pin_for(model).map_err(io::Error::other)?;
        let pinned = PinnedSpeaker::open(model, pin.bytes)?;
        verify_file_bytes(&pinned.file, pin.bytes, &pin.sha256).map_err(io::Error::other)?;
        pinned.check_unchanged()?;
        let pin = pinned;
        cancel.check()?;
        let stream = SpeakerStream::open(&self.worker, &pin.path, cancel.clone())?;
        Ok(Box::new(Sortformer {
            stream,
            pin,
            cancel,
            pending: Vec::new(),
        }))
    }
}

struct Sortformer {
    stream: SpeakerStream,
    pin: PinnedSpeaker,
    cancel: Cancellation,
    pending: Vec<Observation>,
}

impl Backend for Sortformer {
    fn push(&mut self, pcm: &[i16]) -> io::Result<()> {
        self.pending = self.stream.push(pcm)?;
        Ok(())
    }

    fn poll(&mut self) -> Vec<Observation> {
        std::mem::take(&mut self.pending)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.pending = self.stream.push(&[])?;
        self.pin.check_unchanged()
    }

    fn cancel(&mut self) {
        self.cancel.cancel();
    }
}
