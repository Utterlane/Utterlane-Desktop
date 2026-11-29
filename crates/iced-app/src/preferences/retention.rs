use std::io;
use utterlane_desktop::retention::{RetentionPolicy, RetentionWindow};

#[derive(Clone, Debug)]
pub enum RetentionMessage {
    Text(bool),
    Audio(bool),
    TextWindow(RetentionWindow),
    AudioWindow(RetentionWindow),
    Seconds(String),
    Megabytes(String),
    Save,
    Revert,
}

#[derive(Default)]
pub(super) struct RetentionEditor {
    pub confirmed: Option<RetentionPolicy>,
    baseline: Option<RetentionPolicy>,
    submitted: Option<RetentionPolicy>,
    pub dirty: bool,
    pub text: bool,
    pub audio: bool,
    pub text_window: RetentionWindow,
    pub audio_window: RetentionWindow,
    pub seconds: String,
    pub megabytes: String,
}

impl RetentionEditor {
    pub fn observe(&mut self, policy: RetentionPolicy) {
        self.confirmed = Some(policy);
        // An acknowledgment can arrive after further typing. Advance the baseline without resetting those newer edits.
        if self.submitted == Some(policy) {
            self.baseline = Some(policy);
            self.submitted = None;
        }
        if !self.dirty || self.policy().ok() == Some(policy) {
            self.revert();
        }
    }

    pub fn revert(&mut self) {
        let Some(policy) = self.confirmed else { return };
        self.baseline = Some(policy);
        self.submitted = None;
        self.dirty = false;
        self.text = policy.text.is_some();
        self.audio = policy.audio.is_some();
        // Off has no duration in the controller contract. Remember the last displayed duration when toggling back on in this editor.
        if let Some(window) = policy.text {
            self.text_window = window;
        }
        if let Some(window) = policy.audio {
            self.audio_window = window;
        }
        self.seconds = policy
            .import_max_seconds
            .map(|n| n.to_string())
            .unwrap_or_default();
        self.megabytes = policy
            .import_max_mb
            .map(|n| n.to_string())
            .unwrap_or_default();
    }

    pub fn edit(&mut self, message: RetentionMessage) {
        match message {
            RetentionMessage::Text(on) => self.text = on,
            RetentionMessage::Audio(on) => self.audio = on,
            RetentionMessage::TextWindow(window) => self.text_window = window,
            RetentionMessage::AudioWindow(window) => self.audio_window = window,
            RetentionMessage::Seconds(value) => self.seconds = value,
            RetentionMessage::Megabytes(value) => self.megabytes = value,
            RetentionMessage::Save | RetentionMessage::Revert => return,
        }
        self.dirty = true;
    }

    pub fn submit(&mut self) -> io::Result<RetentionPolicy> {
        let confirmed = self
            .confirmed
            .ok_or_else(|| io::Error::other("Waiting for the current retention policy."))?;
        if self.baseline != Some(confirmed) {
            return Err(io::Error::other(
                "The saved retention policy changed while you were editing. Revert to saved settings before making a new change.",
            ));
        }
        let policy = self.policy()?;
        self.submitted = Some(policy);
        Ok(policy)
    }

    fn policy(&self) -> io::Result<RetentionPolicy> {
        Ok(RetentionPolicy {
            text: self.text.then_some(self.text_window),
            audio: self.audio.then_some(self.audio_window),
            import_max_seconds: limit(&self.seconds, "Maximum duration")?,
            import_max_mb: limit(&self.megabytes, "Maximum size")?,
        })
    }
}

fn limit(value: &str, label: &str) -> io::Result<Option<f64>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let number = value
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{label} must be a finite, nonnegative number. Leave it blank for no limit."
                ),
            )
        })?;
    Ok(Some(number))
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
