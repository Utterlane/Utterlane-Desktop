use std::io;
use utterlane_desktop::retention::{RetentionPolicy, RetentionWindow};

#[derive(Clone, Debug)]
pub enum RetentionMessage {
    Text(bool),
    Audio(bool),
    Compress(bool),
    TextWindow(RetentionWindow),
    AudioWindow(RetentionWindow),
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
    pub compress: bool,
    pub can_compress: bool,
    pub text_window: RetentionWindow,
    pub audio_window: RetentionWindow,
}

impl RetentionEditor {
    pub fn observe(&mut self, policy: RetentionPolicy) {
        self.confirmed = Some(policy);
        // An acknowledgment can arrive after further typing. Advance the baseline without resetting those newer edits.
        if self.submitted == Some(policy) {
            self.baseline = Some(policy);
            self.submitted = None;
        }
        if !self.dirty || self.policy(policy) == policy {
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
        self.compress = policy.audio_format == utterlane_desktop::retention::AudioFormat::M4aAacLc;
        // Off has no duration in the controller contract. Remember the last displayed duration when toggling back on in this editor.
        if let Some(window) = policy.text {
            self.text_window = window;
        }
        if let Some(window) = policy.audio {
            self.audio_window = window;
        }
    }

    /// Effective appearance for a display that only has a WAV writer right now.
    pub fn effective_compress(&self) -> bool {
        self.compress && self.can_compress
    }

    pub fn compression_editable(&self, writable: bool) -> bool {
        writable && self.audio && self.can_compress
    }

    pub fn edit(&mut self, message: RetentionMessage) {
        match message {
            RetentionMessage::Text(on) => self.text = on,
            RetentionMessage::Audio(on) => self.audio = on,
            RetentionMessage::Compress(on) => self.compress = on,
            RetentionMessage::TextWindow(window) => self.text_window = window,
            RetentionMessage::AudioWindow(window) => self.audio_window = window,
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
        let policy = self.policy(confirmed);
        self.submitted = Some(policy);
        Ok(policy)
    }

    fn policy(&self, confirmed: RetentionPolicy) -> RetentionPolicy {
        RetentionPolicy {
            text: self.text.then_some(self.text_window),
            audio: self.audio.then_some(self.audio_window),
            audio_format: if self.compress { utterlane_desktop::retention::AudioFormat::M4aAacLc } else { utterlane_desktop::retention::AudioFormat::Wav },
            ..confirmed
        }
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
