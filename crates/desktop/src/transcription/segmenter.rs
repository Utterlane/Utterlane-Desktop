//! Faithful Rust port of Mobile `AudioSegmenter.kt` (bounded sliding windows,
//! centered adaptive pause cuts) and `WindowText` (token grouping and ownership).
//!
//! The windowing constants and edge-case rules match Mobile's RuntimeOptions
//! defaults: 10 s maximum owned window, 3 s minimum, 1 s context on each side,
//! 600 ms pause at amplitude 200 (with the 20 ms block / rolling 1 s adaptive
//! floor). All sample indices are 64-bit so long takes cannot overflow.

use crate::transcription::backend::WindowResult;
use std::collections::VecDeque;

/// Mobile captures and recognizes on a fixed 16 kHz mono clock.
pub const DEFAULT_SAMPLE_RATE: u32 = 16_000;

/// One bounded contextual decode window. `start_sample` is the first sample in
/// `samples`; `owned_start..owned_end` is the interval whose words this window
/// owns. Context samples may extend before `owned_start` and after `owned_end`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioWindow {
    pub samples: Vec<i16>,
    pub start_sample: i64,
    pub owned_start: i64,
    pub owned_end: i64,
    pub is_final: bool,
}

/// Immutable streaming options snapshot. Mobile freezes these at session start.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamingOptions {
    pub sample_rate: u32,
    pub window_seconds: f64,
    pub min_seconds: f64,
    pub left_context_seconds: f64,
    pub right_context_seconds: f64,
    pub silence_duration_ms: u32,
    pub silence_amplitude: i16,
    /// Bounded inferred word end used only when the backend supplies no native
    /// end. Mobile's default is 400 ms.
    pub word_fallback_ms: u32,
}

impl Default for StreamingOptions {
    fn default() -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            window_seconds: 10.0,
            min_seconds: 3.0,
            left_context_seconds: 1.0,
            right_context_seconds: 1.0,
            silence_duration_ms: 600,
            silence_amplitude: 200,
            word_fallback_ms: 400,
        }
    }
}

impl StreamingOptions {
    /// Validate the option snapshot before any session starts. Matches
    /// Mobile's `RuntimeOptions.requireValid` window/context rules.
    pub fn validate(&self) -> Result<(), String> {
        if self.sample_rate == 0 {
            return Err("sample rate must be positive".into());
        }
        for (name, value) in [
            ("window", self.window_seconds),
            ("minimum window", self.min_seconds),
            ("left context", self.left_context_seconds),
            ("right context", self.right_context_seconds),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("{name} must be a finite non-negative number"));
            }
        }
        if self.window_seconds <= 0.0 {
            return Err("maximum window must be positive".into());
        }
        if self.min_seconds > self.window_seconds {
            return Err("minimum window must not exceed maximum window".into());
        }
        if self.silence_duration_ms == 0 {
            return Err("silence duration must be positive".into());
        }
        let total = self.window_seconds + self.left_context_seconds + self.right_context_seconds;
        if total * f64::from(self.sample_rate) > 192_000.0 {
            return Err("ASR windows must fit the fixed 192000-sample IPC ceiling".into());
        }
        Ok(())
    }

    pub fn word_fallback_ms(&self) -> u32 {
        self.word_fallback_ms
    }
}

/// A constant-sized sliding window. Context is decoded again, but has no text
/// ownership. Emits through a callback so a failed decode never hides the
/// buffered tail from a later finish attempt (Mobile `finish()` contract).
pub struct AudioSegmenter {
    sample_rate: u32,
    maximum: usize,
    minimum: usize,
    left_context: usize,
    right_context: usize,
    silence: usize,
    amplitude: i32,
    buffer: Vec<i16>,
    size: usize,
    start: i64,
    owned_start: i64,
    boundary: Option<i64>,
    quiet_samples: usize,
    finished: bool,
    flush_pending_on_finish: bool,
    // Adaptive pause floor: 20 ms peak blocks in a rolling one-second window.
    // A relative threshold is used only when the window contains both loud
    // speech and a clearly quieter background; constant loud speech must never
    // turn into a pause merely because every recent block is equally loud.
    block_samples: usize,
    recent_blocks: VecDeque<i32>,
    block_peak: i32,
    block_filled: usize,
    quiet_threshold: i32,
}

impl AudioSegmenter {
    pub fn new(options: &StreamingOptions, flush_pending_on_finish: bool) -> Result<Self, String> {
        options.validate()?;
        let sample_rate = options.sample_rate;
        let rate = f64::from(sample_rate);
        let maximum = ((options.window_seconds * rate) as i64).max(1) as usize;
        let minimum = ((options.min_seconds * rate) as i64).max(1) as usize;
        let left_context = (options.left_context_seconds * rate) as i64 as usize;
        let right_context = (options.right_context_seconds * rate) as i64 as usize;
        let silence = ((u64::from(options.silence_duration_ms) * u64::from(sample_rate)) / 1000)
            .clamp(1, i32::MAX as u64) as usize;
        let capacity = maximum
            .saturating_add(left_context)
            .saturating_add(right_context)
            .saturating_add(1);
        Ok(Self {
            sample_rate,
            maximum,
            minimum,
            left_context,
            right_context,
            silence,
            amplitude: i32::from(options.silence_amplitude),
            buffer: Vec::with_capacity(capacity),
            size: 0,
            start: 0,
            owned_start: 0,
            boundary: None,
            quiet_samples: 0,
            finished: false,
            flush_pending_on_finish,
            block_samples: (sample_rate / 50).max(1) as usize,
            recent_blocks: VecDeque::with_capacity(50),
            block_peak: 0,
            block_filled: 0,
            quiet_threshold: i32::from(options.silence_amplitude),
        })
    }

    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Feed arbitrary block sizes. Output is independent of input partitioning,
    /// as required by Mobile's `centeredAdaptiveCutsAreIndependentOfInputPartitioning`.
    pub fn accept<E>(
        &mut self,
        samples: &[i16],
        mut consume: impl FnMut(&AudioWindow) -> Result<(), E>,
    ) -> Result<(), E> {
        assert!(!self.finished, "segmenter already finished");
        for &sample in samples {
            self.buffer.push(sample);
            self.size += 1;
            self.observe_level(sample);
            let end = self.start + self.size as i64;
            self.consider_boundary(sample, end);
            while let Some(boundary) = self.boundary
                && end >= boundary + self.right_context as i64
            {
                self.emit(boundary, false, &mut consume)?;
            }
        }
        Ok(())
    }

    /// Finish the stream: emit any pending cut, then the final owned tail once.
    /// Commit completion only after every consume call succeeds.
    pub fn finish<E>(
        &mut self,
        mut consume: impl FnMut(&AudioWindow) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.finished {
            return Ok(());
        }
        // Keep identical ASR PCM/ownership with and without speakers, even when
        // EOF truncates right context. A pending cut can carry the native EOF
        // flag only if no later owned tail remains.
        while let Some(boundary) = self.boundary {
            let final_window = self.flush_pending_on_finish
                && boundary == self.start + self.size as i64;
            self.emit(boundary, final_window, &mut consume)?;
        }
        if self.start + self.size as i64 > self.owned_start {
            let end = self.start + self.size as i64;
            self.emit(end, true, &mut consume)?;
        }
        self.finished = true;
        Ok(())
    }

    fn emit<E>(
        &mut self,
        end: i64,
        is_final: bool,
        consume: &mut impl FnMut(&AudioWindow) -> Result<(), E>,
    ) -> Result<(), E> {
        let audio_end = (self.start + self.size as i64).min(end + self.right_context as i64);
        let len = (audio_end - self.start).max(0) as usize;
        let window = AudioWindow {
            samples: self.buffer[..len.min(self.size)].to_vec(),
            start_sample: self.start,
            owned_start: self.owned_start,
            owned_end: end,
            is_final,
        };
        consume(&window)?;
        let keep_start = self.start.max(end - self.left_context as i64);
        let drop = (keep_start - self.start).max(0) as usize;
        let drop = drop.min(self.size);
        self.buffer.drain(..drop);
        self.size -= drop;
        self.start = keep_start;
        self.owned_start = end;
        self.boundary = None;
        self.quiet_samples = 0;
        // Right context may itself contain several short ownership windows.
        // Reconsider only retained future PCM, so independently configured long
        // right context cannot overrun the buffer or skip ownership cuts.
        if !is_final {
            let from = (self.owned_start - self.start).max(0) as usize;
            for index in from..self.size {
                let sample = self.buffer[index];
                self.consider_boundary(sample, self.start + index as i64 + 1);
                if self.boundary.is_some() {
                    break;
                }
            }
        }
        Ok(())
    }

    fn observe_level(&mut self, sample: i16) {
        let magnitude = i32::from(sample).abs();
        if magnitude > self.block_peak {
            self.block_peak = magnitude;
        }
        self.block_filled += 1;
        if self.block_filled < self.block_samples {
            return;
        }
        if self.recent_blocks.len() == 50 {
            self.recent_blocks.pop_front();
        }
        self.recent_blocks.push_back(self.block_peak);
        self.block_peak = 0;
        self.block_filled = 0;
        let mut low = i32::MAX;
        let mut high = 0;
        for &peak in &self.recent_blocks {
            if peak < low {
                low = peak;
            }
            if peak > high {
                high = peak;
            }
        }
        self.quiet_threshold = if low > 0 && high >= low.saturating_mul(2) {
            self.amplitude.max(low.saturating_mul(2))
        } else {
            self.amplitude
        };
    }

    fn consider_boundary(&mut self, sample: i16, end: i64) {
        if self.boundary.is_some() {
            return;
        }
        self.quiet_samples = if i32::from(sample).abs() < self.quiet_threshold {
            (self.quiet_samples + 1).min(self.silence)
        } else {
            0
        };
        let length = end - self.owned_start;
        // Energy only chooses a cut; even quiet speech and silence are retained.
        if length >= self.maximum as i64 {
            self.boundary = Some(end);
        } else if length >= self.minimum as i64 && self.quiet_samples >= self.silence {
            // Place a pause cut at the middle of the observed quiet run.
            let centered = (end - (self.silence / 2) as i64).max(self.owned_start + 1);
            self.boundary = Some(if centered - self.owned_start >= self.minimum as i64 {
                centered
            } else {
                end
            });
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}

/// One grouped word with absolute sample positions on the session clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    pub start: i64,
    pub end: i64,
    pub coarse: bool,
}

/// Group subword tokens before selecting ownership, so a cut never emits half a word.
pub struct WindowText;

impl WindowText {
    /// Mobile `WindowText.hasTimings`: equal lengths, finite non-negative
    /// monotonic timestamps. Collapsed/placeholder clocks are rejected.
    pub fn has_timings(result: &WindowResult) -> bool {
        !result.tokens.is_empty()
            && result.tokens.len() == result.timestamps.len()
            && result.timestamps.iter().enumerate().all(|(index, timestamp)| {
                timestamp.is_finite()
                    && *timestamp >= 0.0
                    && (index == 0 || result.timestamps[index - 1] <= *timestamp)
            })
    }

    /// Mobile `WindowText.select`.
    pub fn select(
        tokens: &[String],
        timestamps: &[f32],
        window: &AudioWindow,
        sample_rate: u32,
    ) -> String {
        Self::owned_words(tokens, timestamps, window, &[], sample_rate, 400)
            .into_iter()
            .map(|word| word.text)
            .collect::<String>()
            .trim()
            .to_owned()
    }

    /// Group subword tokens into every word in the window, including context
    /// words outside the owned range. Seam reconciliation needs both sides of a
    /// cut to compare hypotheses before deciding ownership.
    pub fn candidate_words(
        tokens: &[String],
        timestamps: &[f32],
        window: &AudioWindow,
        ends: &[f32],
        sample_rate: u32,
        word_fallback_ms: u32,
    ) -> Result<Vec<Word>, String> {
        if tokens.len() != timestamps.len() {
            return Err("Recognizer did not return token timestamps".into());
        }
        let mut words = Vec::new();
        let mut word = String::new();
        let mut position = 0i64;
        let mut word_end = 0i64;
        let rate = i64::from(sample_rate);
        let audio_end = window.start_sample + window.samples.len() as i64;
        for (index, token) in tokens.iter().enumerate() {
            // Preserve Mobile's original Off ownership rule: every
            // whitespace-prefixed token starts a group, including whitespace-only
            // BPE and punctuation. Otherwise following digits can inherit a
            // left-context timestamp and disappear.
            let lexical = token.chars().any(char::is_alphanumeric);
            if token.starts_with(char::is_whitespace) && !word.is_empty() {
                words.push(Word {
                    text: std::mem::take(&mut word),
                    start: position,
                    end: word_end,
                    coarse: false,
                });
                word_end = 0;
            }
            if word.is_empty() {
                let timestamp = f64::from(timestamps[index]);
                position = window.start_sample + (timestamp * f64::from(sample_rate)) as i64;
            }
            if lexical {
                let native_end = ends
                    .get(index)
                    .copied()
                    .filter(|end| end.is_finite() && *end > timestamps[index])
                    .map(|end| {
                        window.start_sample
                            + (f64::from(end) * f64::from(sample_rate)) as i64
                    });
                word_end = native_end.unwrap_or(0);
            }
            word.push_str(token);
        }
        if !word.is_empty() {
            words.push(Word {
                text: word,
                start: position,
                end: word_end,
                coarse: false,
            });
        }
        let fallback = rate * i64::from(word_fallback_ms) / 1000;
        for index in 0..words.len() {
            let next = words
                .get(index + 1)
                .map_or(audio_end, |next| next.start);
            let item = &mut words[index];
            let inferred = next.min(item.start + fallback);
            let end = if item.end > item.start {
                item.end
            } else {
                inferred
            };
            let upper = audio_end.max(item.start);
            item.end = end.max(item.start).min(upper);
        }
        Ok(words)
    }

    /// Native ends take precedence. Only inferred intervals use the configured cap.
    pub fn owned_words(
        tokens: &[String],
        timestamps: &[f32],
        window: &AudioWindow,
        ends: &[f32],
        sample_rate: u32,
        word_fallback_ms: u32,
    ) -> Vec<Word> {
        Self::candidate_words(
            tokens,
            timestamps,
            window,
            ends,
            sample_rate,
            word_fallback_ms,
        )
        .unwrap_or_default()
        .into_iter()
        .filter(|word| word.start >= window.owned_start && word.start < window.owned_end)
        .collect()
    }

    /// Mobile `WindowText.alignRawText`: generic backends may return whole words
    /// without leading BPE whitespace. Locate them monotonically in the
    /// authoritative raw result, preserving all separators and punctuation.
    pub fn align_raw_text(
        result: &WindowResult,
        window: &AudioWindow,
        word_fallback_ms: u32,
    ) -> Option<Vec<Word>> {
        let text = result.text.as_deref()?;
        if !Self::has_timings(result)
            || result
                .timestamps
                .iter()
                .any(|timestamp| timestamp * 16_000.0 >= window.samples.len() as f32)
        {
            return None;
        }
        let mut aligned: Vec<String> = vec![String::new(); result.tokens.len()];
        let mut cursor = 0usize;
        for (index, token) in result.tokens.iter().enumerate() {
            let lexical = token.trim();
            if lexical.is_empty() {
                return None;
            }
            let at = text[cursor..].find(lexical)? + cursor;
            let gap = &text[cursor..at];
            if gap.chars().any(char::is_alphanumeric) {
                return None;
            }
            if index > 0 && lexical.chars().any(char::is_alphanumeric) {
                let punctuation_end = gap
                    .char_indices()
                    .rev()
                    .find(|(_, character)| !character.is_whitespace())
                    .map_or(0, |(offset, character)| offset + character.len_utf8());
                aligned[index - 1].push_str(&gap[..punctuation_end]);
                aligned[index].push_str(&gap[punctuation_end..]);
                aligned[index].push_str(lexical);
            } else {
                aligned[index].push_str(gap);
                aligned[index].push_str(lexical);
            }
            cursor = at + lexical.len();
        }
        let suffix = &text[cursor..];
        if suffix.chars().any(char::is_alphanumeric) {
            return None;
        }
        if let Some(last) = aligned.last_mut() {
            last.push_str(suffix);
        }
        let words = Self::candidate_words(
            &aligned,
            &result.timestamps,
            window,
            &result.ends,
            16_000,
            word_fallback_ms,
        )
        .ok()?;
        Some(
            words
                .into_iter()
                .filter(|word| {
                    word.start >= window.owned_start && word.start < window.owned_end
                })
                .collect(),
        )
    }
}
