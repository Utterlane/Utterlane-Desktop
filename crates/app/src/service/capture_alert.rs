use utterlane_audio_input::InputError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureFailure {
    Input,
    CaptureOverrun,
    AudioConsumer,
    NoFrames,
}

impl From<&InputError> for CaptureFailure {
    fn from(error: &InputError) -> Self {
        match error {
            InputError::Input(_) => Self::Input,
            InputError::Overrun => Self::CaptureOverrun,
            InputError::Consumer(_) => Self::AudioConsumer,
            InputError::NoFrames => Self::NoFrames,
        }
    }
}

impl CaptureFailure {
    pub fn diagnostic(self) -> &'static str {
        match self {
            Self::Input => "Recording stopped unexpectedly: audio input failed",
            Self::CaptureOverrun => "Recording stopped unexpectedly: capture buffer filled",
            Self::AudioConsumer => "Recording stopped unexpectedly: audio consumer failed",
            Self::NoFrames => "Recording stopped unexpectedly: no audio accepted",
        }
    }

    fn advice(self) -> &'static str {
        match self {
            Self::Input => "Audio input failed. Check Audio routes or reconnect the device.",
            Self::CaptureOverrun => "The capture buffer filled. Check disk activity before retrying.",
            Self::AudioConsumer => "Audio could not be written or processed. Check available storage before retrying.",
            Self::NoFrames => "No audio arrived. Check that the selected input is available.",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CapturePreservation {
    Checking,
    Audio { id: String, duration: String },
    Text { id: String },
    Unverified,
    Unavailable,
    NotRetained,
}

impl CapturePreservation {
    pub fn recovery_id(&self) -> Option<&str> {
        match self {
            Self::Audio { id, .. } | Self::Text { id } => Some(id),
            _ => None,
        }
    }
}

/// The live terminal event is separate from Recovery inventories found later.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureInterruption {
    pub generation: u32,
    pub cause: CaptureFailure,
    pub preservation: CapturePreservation,
    pub started: bool,
}

impl CaptureInterruption {
    pub fn native_title(&self) -> &'static str {
        if self.started { "Recording stopped" } else { "Recording could not start" }
    }

    /// Native HUDs also have a short status row. Keep this line readable at minimum width and leave the full explanation in the workspace.
    pub fn native_detail(&self) -> String {
        let cause = match self.cause {
            CaptureFailure::Input => "Input error",
            CaptureFailure::CaptureOverrun => "Buffer full",
            CaptureFailure::AudioConsumer => "Audio write error",
            CaptureFailure::NoFrames => "No input",
        };
        let recovery = match &self.preservation {
            CapturePreservation::Checking => "Checking saved audio".into(),
            CapturePreservation::Audio { duration, .. } => format!("{duration} saved"),
            CapturePreservation::Text { .. } => "Saved text only".into(),
            CapturePreservation::Unavailable => "Recovery unavailable".into(),
            CapturePreservation::Unverified => "No verified audio or text".into(),
            CapturePreservation::NotRetained => "Nothing retained".into(),
        };
        format!("{cause} · {recovery}")
    }

    pub fn message(&self, newer_recording_active: bool) -> String {
        let title = if !self.started {
            "Recording could not start."
        } else if newer_recording_active {
            "The previous recording stopped."
        } else {
            "Recording stopped."
        };
        let preservation = match &self.preservation {
            CapturePreservation::Checking => "Checking what was saved…".into(),
            CapturePreservation::Audio { duration, .. } => format!("{duration} of audio is available in Recovery."),
            CapturePreservation::Text { .. } => "Saved text is available in Recovery. No audio could be verified.".into(),
            CapturePreservation::Unverified => "No saved audio or text could be verified.".into(),
            CapturePreservation::Unavailable => "The saved material is no longer available in Recovery.".into(),
            CapturePreservation::NotRetained => "This take did not retain audio or captions.".into(),
        };
        format!("{title} {} {preservation}", self.cause.advice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_notification_preserves_the_reason_and_verified_audio_without_private_details() {
        let alert = CaptureInterruption {
            generation: 1,
            cause: CaptureFailure::from(&InputError::Input("private endpoint".into())),
            preservation: CapturePreservation::Audio {
                id: "private identifier".into(),
                duration: "0:25.000".into(),
            },
            started: true,
        };
        assert_eq!(alert.native_title(), "Recording stopped");
        assert_eq!(alert.native_detail(), "Input error · 0:25.000 saved");
        assert!(!alert.message(false).contains("private"));
    }
}
