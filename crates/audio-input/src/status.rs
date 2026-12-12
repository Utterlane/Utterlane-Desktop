use std::fmt;
use std::sync::OnceLock;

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

#[derive(Default)]
pub(super) struct CaptureErrors {
    first: OnceLock<InputError>,
    consumer: OnceLock<InputError>,
}

impl CaptureErrors {
    pub(super) fn record(&self, error: InputError) {
        if matches!(&error, InputError::Consumer(_)) {
            let _ = self.first.set(error.clone());
            let _ = self.consumer.set(error);
        } else {
            let _ = self.first.set(error);
        }
    }

    pub(super) fn first(&self) -> Option<&InputError> {
        self.first.get()
    }

    pub(super) fn drain_error(&self) -> Option<&InputError> {
        // A later consumer failure changes what survived attempted drain, not what first stopped delivery.
        self.consumer.get().or_else(|| self.first())
    }
}

/// Keep recording while any selected route can deliver. When none can, keep a concrete cause in caller-supplied route priority order.
pub fn group_status(statuses: impl IntoIterator<Item = InputStatus>) -> InputStatus {
    let mut starting = false;
    let mut failure = None;
    for status in statuses {
        match status {
            InputStatus::Ready => return InputStatus::Ready,
            InputStatus::Starting => starting = true,
            InputStatus::Failed(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    if starting {
        InputStatus::Starting
    } else {
        InputStatus::Failed(
            failure.unwrap_or_else(|| InputError::Input("No selected source is available.".into())),
        )
    }
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;
