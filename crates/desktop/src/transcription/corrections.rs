//! Faithful port of Mobile `StreamingCorrections` (`TranscriptionSession.kt`):
//! bounded trailing words are retained at every rule stage, so ordered
//! corrections can span audio windows without holding the whole transcript.

use regex::{NoExpand, Regex, RegexBuilder};

struct CorrectionStage {
    pattern: Regex,
    from_chars: usize,
    replacement: String,
    pending: String,
}

impl CorrectionStage {
    fn new(from: &str, to: &str) -> Result<Self, regex::Error> {
        let pattern = RegexBuilder::new(&format!(r"\b{}\b", regex::escape(from)))
            .case_insensitive(true)
            .build()?;
        Ok(Self {
            pattern,
            from_chars: from.chars().count(),
            replacement: to.to_owned(),
            pending: String::new(),
        })
    }

    fn accept(&mut self, incoming: &str) -> String {
        self.pending.push_str(incoming);
        // Keep a bounded suffix long enough for a match that may straddle the
        // next window. Rule order is preserved because each stage buffers its
        // own input, not only the raw ASR stream.
        let pending_chars = self.pending.chars().count();
        let limit = pending_chars.saturating_sub(self.from_chars + 1);
        let mut cut = self
            .pending
            .char_indices()
            .take(limit + 1)
            .filter(|(_, character)| *character == ' ')
            .map(|(offset, _)| self.pending[..offset].chars().count())
            .last()
            .unwrap_or(0);
        for matched in self.pattern.find_iter(&self.pending) {
            let start = self.pending[..matched.start()].chars().count();
            let end = self.pending[..matched.end()].chars().count();
            if start < cut && end >= cut {
                cut = start;
            }
        }
        let split = char_to_byte(&self.pending, cut);
        let prefix = self.pending[..split].to_owned();
        self.pending = self.pending[split..].to_owned();
        self.pattern
            .replace_all(&prefix, NoExpand(&self.replacement))
            .into_owned()
    }

    fn finish(&mut self) -> String {
        let pending = std::mem::take(&mut self.pending);
        self.pattern
            .replace_all(&pending, NoExpand(&self.replacement))
            .into_owned()
    }
}

fn char_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(offset, _)| offset)
}

pub struct StreamingCorrections {
    stages: Vec<CorrectionStage>,
    has_input: bool,
    last_was_whitespace: bool,
}

impl StreamingCorrections {
    pub fn new(rules: &[(String, String)]) -> Result<Self, regex::Error> {
        let stages = rules
            .iter()
            .filter(|(from, _)| !from.is_empty())
            .map(|(from, to)| CorrectionStage::new(from, to))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            stages,
            has_input: false,
            last_was_whitespace: false,
        })
    }

    pub fn empty() -> Self {
        Self {
            stages: Vec::new(),
            has_input: false,
            last_was_whitespace: false,
        }
    }

    /// Feed one decoded window (already trimmed) and return the corrected
    /// prefix that is safe to commit now. A suffix may be held until finish.
    pub fn accept(&mut self, text: &str) -> String {
        let mut incoming = text.trim().to_owned();
        if incoming.is_empty() {
            return String::new();
        }
        if self.has_input
            && !self.last_was_whitespace
            && !incoming.starts_with(char::is_whitespace)
        {
            incoming.insert(0, ' ');
        }
        self.has_input = true;
        self.last_was_whitespace = incoming.ends_with(char::is_whitespace);
        for stage in &mut self.stages {
            incoming = stage.accept(&incoming);
        }
        incoming.trim().to_owned()
    }

    /// Flush the bounded suffix retained by every stage at EOF/Stop.
    pub fn finish(&mut self) -> String {
        let mut tail = String::new();
        for stage in &mut self.stages {
            let accepted = stage.accept(&tail);
            tail = accepted;
            tail.push_str(&stage.finish());
        }
        self.has_input = false;
        self.last_was_whitespace = false;
        tail.trim().to_owned()
    }
}
