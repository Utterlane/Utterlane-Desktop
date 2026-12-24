//! Captions-only transient Lecture mode (no durable audio or transcript).
//!
//! The old transient pipeline was removed with the legacy transcription
//! implementation. This surface remains for the controller and fails cleanly
//! with an actionable error instead of silently falling back to a saved take.
//! Transcript-retaining and audio-retaining Lecture recordings use the normal
//! durable streaming pipeline.

use crate::{
    live::{LivePhase, LiveSegment, LiveStatus},
    recording::{CaptureSource, RecordingAwareness},
    transcription::EngineSelection,
};
use std::io;
use utterlane_audio_input::{InputError, InputStatus};

#[derive(Clone, Debug, Default)]
pub struct TransientCaption {
    pub phase: Option<LivePhase>,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct TransientRouteStatus {
    pub index: usize,
    pub status: InputStatus,
    pub accepted_frames: u64,
}

#[derive(Debug)]
pub struct TransientOutcome {
    pub index: usize,
    pub result: Result<u64, InputError>,
}

pub struct TransientLecture {
    statuses: Vec<TransientRouteStatus>,
}

impl TransientLecture {
    pub fn start(
        sources: Vec<CaptureSource>,
        _selection: Option<EngineSelection>,
    ) -> io::Result<Self> {
        let _ = sources;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Captions-only Lecture mode is unavailable in this build after the streaming pipeline port. Enable transcript or audio retention for Lecture, or use Dictation/Meeting.",
        ))
    }

    pub fn status(&self) -> InputStatus {
        InputStatus::Failed(InputError::Input(
            "Captions-only Lecture mode is unavailable in this build.".into(),
        ))
    }

    pub fn has_failed_route(&self) -> bool {
        true
    }

    pub fn has_accepted_audio(&self) -> bool {
        false
    }

    pub fn statuses(&self) -> Vec<TransientRouteStatus> {
        self.statuses.clone()
    }

    pub fn caption(&self) -> TransientCaption {
        TransientCaption::default()
    }

    pub fn awareness(&self) -> RecordingAwareness {
        RecordingAwareness::default()
    }

    pub fn take_hourly_reminder(&mut self, _enabled: bool) -> Option<u64> {
        None
    }

    pub fn release_devices(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn stop(self) -> Vec<TransientOutcome> {
        Vec::new()
    }
}

#[allow(dead_code)]
fn _keep_live_types(_: &LiveStatus, _: &LiveSegment) {}
