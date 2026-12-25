use std::io;
use utterlane_desktop::retention::{AudioFormat, RetentionPolicy, RetentionWindow};

#[derive(Clone, Debug)]
pub enum RetentionMessage {
    Text(bool),
    Audio(bool),
    Compress(bool),
    TextWindow(RetentionWindow),
    AudioWindow(RetentionWindow),
}

#[derive(Default)]
pub(super) struct RetentionEditor {
    pub confirmed: Option<RetentionPolicy>,
    pending: Option<(u64, RetentionPolicy)>,
    next_revision: u64,
    pub dirty: bool,
    pub text: bool,
    pub audio: bool,
    pub compress: bool,
    pub can_compress: bool,
    pub text_window: RetentionWindow,
    pub audio_window: RetentionWindow,
}

impl RetentionEditor {
    /// Follow a controller policy unless a local autosave is in flight or its draft is still unsaved.
    pub fn observe(&mut self, policy: RetentionPolicy) {
        self.confirmed = Some(policy);
        if self.pending.is_none() && !self.dirty {
            self.adopt(policy);
        }
    }

    /// Settle the latest autosave with its matching response. Older acknowledgments only advance the confirmed policy.
    pub fn saved(&mut self, revision: u64, policy: RetentionPolicy) {
        if self.pending.as_ref().is_some_and(|(pending, _)| *pending == revision) {
            self.pending = None;
            self.adopt(policy);
        } else {
            self.confirmed = Some(policy);
        }
    }

    /// Clear a failure only for the latest request. The draft stays visible so the next edit retries the full policy.
    pub fn failed(&mut self, revision: u64) -> bool {
        if self.pending.as_ref().is_some_and(|(pending, _)| *pending == revision) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    fn adopt(&mut self, policy: RetentionPolicy) {
        self.confirmed = Some(policy);
        self.dirty = false;
        self.text = policy.text.is_some();
        self.audio = policy.audio.is_some();
        self.compress = policy.audio_format == AudioFormat::M4aAacLc;
        // Off has no duration in the controller contract. Remember the last displayed duration when toggling back on in this editor.
        if let Some(window) = policy.text {
            self.text_window = window;
        }
        if let Some(window) = policy.audio {
            self.audio_window = window;
        }
    }

    /// Report whether an autosave is waiting for its matching controller response.
    pub fn saving(&self) -> bool {
        self.pending.is_some()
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
        }
    }

    /// Build the full policy for an autosave request, preserving unexposed legacy fields from the confirmed policy.
    pub fn request(&mut self) -> io::Result<Option<(u64, RetentionPolicy)>> {
        let confirmed = self.confirmed.ok_or_else(|| io::Error::other("Waiting for the current retention policy."))?;
        let policy = self.policy(confirmed);
        if self.pending.as_ref().is_some_and(|(_, pending)| *pending == policy) {
            return Ok(None);
        }
        if self.pending.is_none() && policy == confirmed {
            self.dirty = false;
            return Ok(None);
        }
        self.next_revision = self.next_revision.wrapping_add(1);
        let revision = self.next_revision;
        self.pending = Some((revision, policy));
        self.dirty = true;
        Ok(Some((revision, policy)))
    }

    fn policy(&self, confirmed: RetentionPolicy) -> RetentionPolicy {
        RetentionPolicy {
            text: self.text.then_some(self.text_window),
            audio: self.audio.then_some(self.audio_window),
            audio_format: if self.compress { AudioFormat::M4aAacLc } else { AudioFormat::Wav },
            ..confirmed
        }
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
