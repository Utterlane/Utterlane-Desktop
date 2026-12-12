use std::fmt;
use std::sync::OnceLock;
use std::time::Instant;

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
    first: OnceLock<(InputError, Instant)>,
    consumer: OnceLock<InputError>,
}

impl CaptureErrors {
    pub(super) fn record(&self, error: InputError) {
        let at = Instant::now();
        if matches!(&error, InputError::Consumer(_)) {
            let _ = self.first.set((error.clone(), at));
            let _ = self.consumer.set(error);
        } else {
            let _ = self.first.set((error, at));
        }
    }

    pub(super) fn first(&self) -> Option<&InputError> {
        self.failure().map(|(error, _)| error)
    }

    pub(super) fn failure(&self) -> Option<(&InputError, Instant)> {
        self.first.get().map(|(error, at)| (error, *at))
    }

    pub(super) fn drain_error(&self) -> Option<&InputError> {
        // A later consumer failure changes what survived attempted drain, not what first stopped delivery.
        self.consumer.get().or_else(|| self.first())
    }
}

/// Keep recording while any selected route can deliver. If every route fails, use the triggering error of the last route to fail. Opening errors have no live timestamp.
pub fn group_status(statuses: impl IntoIterator<Item = (InputStatus, Option<Instant>)>) -> InputStatus {
    let mut starting = false;
    let mut failure: Option<(InputError, Option<Instant>)> = None;
    for (status, failed_at) in statuses {
        match status {
            InputStatus::Ready => return InputStatus::Ready,
            InputStatus::Starting => starting = true,
            InputStatus::Failed(error) => {
                if failure.as_ref().is_none_or(|(_, previous)| failed_at > *previous) {
                    failure = Some((error, failed_at));
                }
            }
        }
    }
    if starting {
        InputStatus::Starting
    } else {
        InputStatus::Failed(
            failure.map(|(error, _)| error).unwrap_or_else(|| InputError::Input("No selected source is available.".into())),
        )
    }
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;
