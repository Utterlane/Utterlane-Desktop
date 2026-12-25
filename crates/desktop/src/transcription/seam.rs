//! Faithful Rust port of Mobile `SeamReconciler.kt`.
//!
//! Reconciles word ownership across two adjacent overlapping window decodes.
//! Each window still decodes its own audio, but a word near the cut can receive
//! timestamps on opposite sides of the cut in the two decodes. Independent
//! timestamp thresholds then keep both copies (a duplicate) or discard both (a
//! dropped word). The reconciler compares the complete candidate word lists of
//! the previous and current windows and flips only the later window's decision
//! when the two local hypotheses place the same word on opposite sides of the
//! seam while the baseline decision is identical for both copies. Keeping the
//! decision in the later window means already-published live text never needs
//! to be retracted, and no extra inference or delayed delivery is required.

use crate::transcription::segmenter::{AudioWindow, Word};

pub struct SeamReconciler {
    tolerance: i64,
    unique_window: i64,
    previous: Vec<Entry>,
    seam: i64,
}

struct Entry {
    word: Word,
    identity: String,
    kept: bool,
}

impl Default for SeamReconciler {
    fn default() -> Self {
        Self::new(16_000, 320, 1000)
    }
}

impl SeamReconciler {
    pub fn new(sample_rate: u32, tolerance_ms: u32, unique_window_ms: u32) -> Self {
        assert!(sample_rate > 0);
        let rate = i64::from(sample_rate);
        Self {
            tolerance: (rate * i64::from(tolerance_ms) / 1000).max(0),
            unique_window: (rate * i64::from(unique_window_ms) / 1000).max(0),
            previous: Vec::new(),
            seam: 0,
        }
    }

    /// Forget the previous window, for example when starting a new recording or after a gap.
    pub fn reset(&mut self) {
        self.previous.clear();
        self.seam = 0;
    }

    /// Return the words owned by `window` after reconciling its seam with the
    /// previous window. Candidate words must be in monotonic time order and
    /// include the contextual words outside this window's owned range.
    pub fn accept(&mut self, window: &AudioWindow, candidates: Vec<Word>) -> Vec<Word> {
        let identities: Vec<String> = candidates
            .iter()
            .map(|candidate| identity(&candidate.text))
            .collect();
        let mut kept: Vec<bool> = candidates
            .iter()
            .map(|candidate| {
                candidate.start >= window.owned_start && candidate.start < window.owned_end
            })
            .collect();
        if !self.previous.is_empty() && self.seam == window.owned_start {
            self.reconcile(&candidates, &identities, &mut kept);
        }
        self.previous = candidates
            .iter()
            .cloned()
            .zip(identities)
            .zip(kept.iter().copied())
            .map(|((word, identity), kept)| Entry {
                word,
                identity,
                kept,
            })
            .collect();
        self.seam = window.owned_end;
        candidates
            .into_iter()
            .zip(kept)
            .filter_map(|(word, kept)| kept.then_some(word))
            .collect()
    }

    fn reconcile(&self, candidates: &[Word], identities: &[String], kept: &mut [bool]) {
        for index in 0..candidates.len() {
            let current = &candidates[index];
            let id = &identities[index];
            if id.is_empty() || (current.start - self.seam).abs() > self.tolerance {
                continue;
            }
            let current_occurrences: Vec<usize> = candidates
                .iter()
                .enumerate()
                .filter(|(other, candidate)| {
                    identities[*other] == *id
                        && (candidate.start - current.start).abs() <= self.unique_window
                })
                .map(|(other, _)| other)
                .collect();
            let previous_occurrences: Vec<&Entry> = self
                .previous
                .iter()
                .filter(|entry| {
                    entry.identity == *id
                        && (entry.word.start - current.start).abs() <= self.unique_window
                })
                .collect();
            // Different occurrence counts mean one window heard a repetition the
            // other did not. Refrain from guessing which copy is real.
            if current_occurrences.len() != previous_occurrences.len() {
                continue;
            }
            let Some(rank) = current_occurrences.iter().position(|other| *other == index) else {
                continue;
            };
            let Some(left) = previous_occurrences.get(rank) else {
                continue;
            };
            if (left.word.start - current.start).abs() > self.tolerance {
                continue;
            }
            // Ownership only conflicts when the two estimates straddle the cut.
            if (left.word.start < self.seam) == (current.start < self.seam) {
                continue;
            }
            // Opposite timestamps with different baseline decisions already keep
            // exactly one copy; only identical decisions duplicate or drop it.
            if left.kept != kept[index] {
                continue;
            }
            kept[index] = !kept[index];
        }
    }
}

fn identity(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
