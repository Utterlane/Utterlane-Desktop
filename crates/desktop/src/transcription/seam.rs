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

/// One decoded window as a pending boundary-safe candidate. Window ownership is
/// contiguous and checked against the next window before its words are emitted.
#[derive(Clone, Debug)]
pub struct BoundarySafeWindow {
    owned_start: i64,
    owned_end: i64,
    start: usize,
    words: Vec<Word>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundaryCommit {
    pub start_frame: u64,
    pub end_frame: u64,
    pub text: String,
    pub words: Vec<Word>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundarySkip {
    pub start_frame: u64,
    pub end_frame: u64,
}

impl BoundarySafeWindow {
    pub fn new(window: &AudioWindow, words: Vec<Word>) -> Self {
        Self {
            owned_start: window.owned_start,
            owned_end: window.owned_end,
            start: words.partition_point(|word| word.start < window.owned_start),
            words,
        }
    }

    pub fn owned_end(&self) -> i64 {
        self.owned_end
    }

    /// True when no candidate word start lies inside the quiet guard around `seam`.
    pub fn places_words_clear_of_seam(&self, seam: i64, quiet: i64) -> bool {
        seam >= quiet && self.bounds(seam, quiet).is_empty()
    }

    fn at(&self, index: usize) -> i64 {
        self.words[index].start
    }

    fn bounds(&self, around: i64, radius: i64) -> std::ops::Range<usize> {
        let low = around.saturating_sub(radius);
        let high = around.saturating_add(radius);
        let start = self.words.partition_point(|word| word.start < low);
        let end = self.words.partition_point(|word| word.start <= high);
        start..end
    }

    fn before_end(&self, frame: i64) -> usize {
        self.words.partition_point(|word| word.start < frame)
    }

    fn commit(&self, end: usize) -> BoundaryCommit {
        let start = self.start.min(self.words.len());
        let end = end.max(start).min(self.words.len());
        let committed = &self.words[start..end];
        let raw: String = committed.iter().map(|word| word.text.as_str()).collect();
        BoundaryCommit {
            start_frame: self.owned_start.max(0) as u64,
            end_frame: self.owned_end.max(0) as u64,
            text: raw.trim().to_owned(),
            words: committed.to_vec(),
        }
    }

    /// Join the previous pending window with the next decoded window.
    ///
    /// Boundary-safe mode requires a shared word near the seam, or an
    /// independently quiet boundary with both decodes placing words clear of the
    /// quiet guard. A disagreement returns the committed previous window and the
    /// owned range of the skipped next window; it never replays the take.
    pub fn join(
        self,
        mut next: Self,
        rate: i64,
        quiet_boundary: bool,
    ) -> Result<(BoundaryCommit, Self), (BoundaryCommit, BoundarySkip)> {
        let seam = self.owned_end;
        let jitter = rate * 3 / 10;
        let radius = rate / 2;
        let reach = radius + jitter;
        let left = self.bounds(seam, reach);
        let right = next.bounds(seam, reach);
        let near_left = self.bounds(seam, radius);
        let near_right = next.bounds(seam, radius);
        let mut best = None;
        let mut ambiguous_repeat = false;
        for i in left.clone().filter(|&i| i >= self.start) {
            let key = identity(&self.words[i].text);
            if key.is_empty() {
                continue;
            }
            for j in right.clone() {
                let gap = self.at(i).abs_diff(next.at(j)) as i64;
                if gap > jitter || key != identity(&next.words[j].text) {
                    continue;
                }
                if self.at(i).abs_diff(seam) as i64 > radius
                    && next.at(j).abs_diff(seam) as i64 > radius
                {
                    continue;
                }
                let before = i > self.start
                    && j > 0
                    && self.at(i - 1).abs_diff(next.at(j - 1)) as i64 <= jitter
                    && identity(&self.words[i - 1].text) == identity(&next.words[j - 1].text);
                let after = i + 1 < self.words.len()
                    && j + 1 < next.words.len()
                    && self.at(i + 1).abs_diff(next.at(j + 1)) as i64 <= jitter
                    && identity(&self.words[i + 1].text) == identity(&next.words[j + 1].text);
                // A lone word at two different times can be two genuine repetitions.
                if gap != 0 && !before && !after {
                    ambiguous_repeat = true;
                    continue;
                }
                let score = (
                    2 - usize::from(before) - usize::from(after),
                    self.at(i).abs_diff(seam) as i64 + next.at(j).abs_diff(seam) as i64,
                    gap,
                );
                if best.is_none_or(|(current, _, _)| score < current) {
                    best = Some((score, i, j));
                }
            }
        }
        if let Some((_, i, j)) = best {
            let end = i.min(self.before_end(self.owned_end));
            let commit = self.commit(end);
            next.start = j;
            return Ok((commit, next));
        }
        if quiet_boundary || (near_left.is_empty() && near_right.is_empty()) {
            let end = self.before_end(seam);
            let commit = self.commit(end);
            next.start = next.before_end(seam);
            return Ok((commit, next));
        }
        let _ = ambiguous_repeat;
        let commit = self.finish();
        let skip = BoundarySkip {
            start_frame: next.owned_start.max(0) as u64,
            end_frame: next.owned_end.max(0) as u64,
        };
        Err((commit, skip))
    }

    pub fn finish(&self) -> BoundaryCommit {
        let end = self.before_end(self.owned_end);
        self.commit(end)
    }
}

fn identity(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
