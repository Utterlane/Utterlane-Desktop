use super::LiveSegment;
use super::final_decode::{
    BoundaryWord, WindowCommitReceipt, WindowCommitValidation,
};
use crate::live_speakers::{SpeakerWord, speaker_words};
use local_asr::TimedWord;
use std::ops::Range;

const MAX_RECEIPT_BOUNDARY_WORDS: usize = 32;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum JoinConflictCause {
    NoSharedWord,
    AmbiguousRepeat,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) enum SafeSeamRejection {
    Timing,
    Pcm,
    Words,
}

/// A strict join found no shared word at the seam. This is a scheduling
/// disagreement, not an audio or capture failure: the caller freezes the accepted
/// frontier and resumes from a later window with its own words.
#[derive(Debug)]
pub(super) struct JoinConflict(pub(super) JoinConflictCause);

impl std::fmt::Display for JoinConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Adjacent recognition windows disagree at the join.")
    }
}

impl std::error::Error for JoinConflict {}

pub(super) struct WindowText {
    owned: Range<u64>,
    first: u64,
    start: usize,
    words: Vec<TimedWord>,
}

impl Clone for WindowText {
    fn clone(&self) -> Self {
        Self {
            owned: self.owned.clone(),
            first: self.first,
            start: self.start,
            words: self
                .words
                .iter()
                .map(|word| TimedWord {
                    start_frame: word.start_frame,
                    end_frame: word.end_frame,
                    text: word.text.clone(),
                })
                .collect(),
        }
    }
}

impl WindowText {
    pub(super) fn new(first: u64, owned: Range<u64>, words: Vec<TimedWord>) -> Self {
        Self {
            owned,
            first,
            start: 0,
            words,
        }
    }

    fn at(&self, index: usize) -> u64 {
        self.first + u64::from(self.words[index].start_frame)
    }

    fn bounds(&self, around: u64, radius: u64) -> Range<usize> {
        self.words.partition_point(|word| {
            self.first + u64::from(word.start_frame) < around.saturating_sub(radius)
        })
            ..self
                .words
                .partition_point(|word| self.first + u64::from(word.start_frame) <= around + radius)
    }

    /// An independent resume point needs the two hypotheses to place all nearby words on the same side of the quiet interval. A shared word is enough for the ordinary live join, but not for throwing away the right-hand hypothesis and decoding afresh.
    pub(super) fn clears_boundary(
        &self,
        seam: u64,
        quiet: u64,
        radius: u64,
        rate: u32,
    ) -> bool {
        if !self.bounds(seam, radius).is_empty() || seam < quiet {
            return false;
        }
        let boundary = seam - quiet;
        let max_inferred = (u64::from(rate) * crate::live_speakers::MAX_INFERRED_WORD_MS)
            .div_ceil(1000);
        self.words[..self.before_end(seam)]
            .iter()
            .enumerate()
            .all(|(index, word)| {
                let start = self.at(index);
                let end = match word.end_frame {
                    Some(end) => self.first + u64::from(end),
                    None => {
                        // The worker may omit native ends. As in speaker word clocks,
                        // infer at most MAX_INFERRED_WORD_MS but never past the next word.
                        let cap = start.saturating_add(max_inferred);
                        self.words
                            .get(index + 1)
                            .map_or(cap, |next| {
                                self.first
                                    .saturating_add(u64::from(next.start_frame))
                                    .min(cap)
                            })
                    }
                };
                end > start && end <= boundary
            })
    }

    /// A verified quiet seam needs no shared word, but neither hypothesis may place a word start inside the quiet guard on either side of the seam.
    pub(super) fn places_words_clear_of_seam(&self, seam: u64, quiet: u64) -> bool {
        seam >= quiet && self.bounds(seam, quiet).is_empty()
    }

    /// Cut once at a jointly recognized word in the overlap, rather than applying two independent timestamp thresholds.
    pub(super) fn join(self, next: &mut Self, rate: u32, words: Option<&mut Vec<SpeakerWord>>) -> Result<LiveSegment, JoinConflict> {
        self.join_inner(next, rate, words)
            .map(|(segment, _, _)| segment)
    }

    pub(super) fn join_sealed(
        self,
        next: &mut Self,
        rate: u32,
        words: Option<&mut Vec<SpeakerWord>>,
    ) -> Result<(LiveSegment, WindowCommitReceipt), JoinConflict> {
        self.join_inner_with_quiet_fallback(next, rate, words, false)
            .map(|(segment, receipt, _)| (segment, receipt))
    }

    /// At a seam whose original PCM is verified quiet on both sides and whose
    /// decoded word starts stay outside that guard, a missing shared word must
    /// not discard the right window. The pause itself proves that no word
    /// begins at the cut; coarse native word timing near the pause may still
    /// fail the wider strict clearance test.
    pub(super) fn join_sealed_quiet(
        self,
        next: &mut Self,
        rate: u32,
        words: Option<&mut Vec<SpeakerWord>>,
    ) -> Result<(LiveSegment, WindowCommitReceipt), JoinConflict> {
        self.join_inner_with_quiet_fallback(next, rate, words, true)
            .map(|(segment, receipt, _)| (segment, receipt))
    }

    pub(super) fn join_collect(
        self,
        next: &mut Self,
        rate: u32,
    ) -> Result<(LiveSegment, Vec<BoundaryWord>), JoinConflict> {
        self.join_inner(next, rate, None)
            .map(|(segment, _, words)| (segment, words))
    }

    fn join_inner(
        self,
        next: &mut Self,
        rate: u32,
        words: Option<&mut Vec<SpeakerWord>>,
    ) -> Result<(LiveSegment, WindowCommitReceipt, Vec<BoundaryWord>), JoinConflict> {
        self.join_inner_with_quiet_fallback(next, rate, words, false)
    }

    fn join_inner_with_quiet_fallback(
        self,
        next: &mut Self,
        rate: u32,
        words: Option<&mut Vec<SpeakerWord>>,
        quiet_boundary: bool,
    ) -> Result<(LiveSegment, WindowCommitReceipt, Vec<BoundaryWord>), JoinConflict> {
        let seam = self.owned.end;
        let jitter = u64::from(rate) * 3 / 10;
        let radius = u64::from(rate) / 2;
        // A pair may sit up to jitter apart across the ±radius window boundary.
        // Search that reach, but keep the join anchored to at least one word
        // inside the original seam radius so a phrase far from the cut is not
        // pulled across the ownership boundary.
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
                let gap = self.at(i).abs_diff(next.at(j));
                if gap > jitter || key != identity(&next.words[j].text) {
                    continue;
                }
                if self.at(i).abs_diff(seam) > radius
                    && next.at(j).abs_diff(seam) > radius
                {
                    continue;
                }
                // Prefer a whole matching phrase over a coincidental repeat of one word.
                let before = i > self.start
                    && j > 0
                    && self.at(i - 1).abs_diff(next.at(j - 1)) <= jitter
                    && identity(&self.words[i - 1].text) == identity(&next.words[j - 1].text);
                let after = i + 1 < self.words.len()
                    && j + 1 < next.words.len()
                    && self.at(i + 1).abs_diff(next.at(j + 1)) <= jitter
                    && identity(&self.words[i + 1].text) == identity(&next.words[j + 1].text);
                // A lone word at two different times can be two genuine repetitions.
                if gap != 0 && !before && !after {
                    ambiguous_repeat = true;
                    continue;
                }
                let score = (
                    2 - usize::from(before) - usize::from(after),
                    self.at(i).abs_diff(seam) + next.at(j).abs_diff(seam),
                    gap,
                );
                if best.is_none_or(|(current, _, _)| score < current) {
                    best = Some((score, i, j));
                }
            }
        }
        let (i, validation) = if let Some((_, i, j)) = best {
            next.start = j;
            (i, WindowCommitValidation::SharedWordJoin)
        } else if quiet_boundary || (near_left.is_empty() && near_right.is_empty()) {
            next.start = next.before_end(seam);
            (self.before_end(seam), WindowCommitValidation::BoundaryFallback)
        } else {
            let cause = if ambiguous_repeat {
                JoinConflictCause::AmbiguousRepeat
            } else {
                JoinConflictCause::NoSharedWord
            };
            return Err(JoinConflict(cause));
        };
        Ok(self.commit_parts(i, rate, words, validation))
    }

    /// The end of this window's owned range, exposed to the scheduler for the
    /// recovery frontier without making the whole range public.
    pub(crate) fn owned_end(&self) -> u64 {
        self.owned.end
    }

    /// A fresh recovery window owns only words at or after its own boundary. Its
    /// overlap context belongs to the frozen frontier or the explicit skip, so it
    /// must not become accepted text again.
    pub(super) fn start_owned(&mut self) {
        self.start = self.before_end(self.owned.start);
    }

    fn before_end(&self, frame: u64) -> usize {
        self.words
            .partition_point(|word| self.first + u64::from(word.start_frame) < frame)
    }

    pub(super) fn finish(self, rate: u32, words: Option<&mut Vec<SpeakerWord>>) -> LiveSegment {
        let end = self.before_end(self.owned.end);
        self.commit_parts(end, rate, words, WindowCommitValidation::FinalTail)
            .0
    }

    pub(super) fn finish_sealed(
        self,
        rate: u32,
        words: Option<&mut Vec<SpeakerWord>>,
        validation: WindowCommitValidation,
    ) -> (LiveSegment, WindowCommitReceipt) {
        let end = self.before_end(self.owned.end);
        let (segment, receipt, _) = self.commit_parts(end, rate, words, validation);
        (segment, receipt)
    }

    pub(super) fn finish_collect(
        self,
        rate: u32,
    ) -> (LiveSegment, Vec<BoundaryWord>) {
        let end = self.before_end(self.owned.end);
        let (segment, _, words) =
            self.commit_parts(end, rate, None, WindowCommitValidation::FinalTail);
        (segment, words)
    }

    pub(super) fn draft(&self) -> Option<LiveSegment> {
        let text = self.text(self.before_end(self.owned.end));
        (!text.is_empty()).then(|| LiveSegment {
            start_frame: self.owned.start,
            end_frame: self.owned.end,
            text,
        })
    }

    pub(super) fn speaker_draft(&self, rate: u32) -> Vec<SpeakerWord> {
        let end = self.before_end(self.owned.end).max(self.start);
        let first = self.start.max(end.saturating_sub(32));
        speaker_words(&self.words[first..end], self.first, self.owned.end, rate)
    }

    fn text(&self, end: usize) -> String {
        let text: String = self.words[self.start..end.max(self.start)]
            .iter()
            .map(|word| word.text.as_str())
            .collect();
        text.trim().to_owned()
    }

    /// Mobile-style timestamp ownership: keep every word whose start lies in
    /// this window's owned range, with no adjacent-hypothesis word comparison.
    pub(super) fn timestamp_owned_sealed(
        self,
        rate: u32,
        output: Option<&mut Vec<SpeakerWord>>,
    ) -> (LiveSegment, WindowCommitReceipt) {
        let start = self.before_end(self.owned.start);
        let end = self.before_end(self.owned.end).max(start);
        let (segment, receipt, _) = self.commit_range(
            start,
            end,
            rate,
            output,
            WindowCommitValidation::TimestampOwned,
        );
        (segment, receipt)
    }

    pub(super) fn timestamp_owned_collect(self, rate: u32) -> Vec<BoundaryWord> {
        let start = self.before_end(self.owned.start);
        let end = self.before_end(self.owned.end).max(start);
        let (_, _, words) = self.commit_range(
            start,
            end,
            rate,
            None,
            WindowCommitValidation::TimestampOwned,
        );
        words
    }

    fn commit_parts(
        self,
        end: usize,
        rate: u32,
        output: Option<&mut Vec<SpeakerWord>>,
        validation: WindowCommitValidation,
    ) -> (LiveSegment, WindowCommitReceipt, Vec<BoundaryWord>) {
        let start = self.start;
        let end = end.max(start).min(self.words.len());
        self.commit_range(start, end, rate, output, validation)
    }

    fn commit_range(
        self,
        start: usize,
        end: usize,
        rate: u32,
        output: Option<&mut Vec<SpeakerWord>>,
        validation: WindowCommitValidation,
    ) -> (LiveSegment, WindowCommitReceipt, Vec<BoundaryWord>) {
        let start = start.min(self.words.len());
        let end = end.max(start).min(self.words.len());
        let committed = &self.words[start..end];
        let raw: String = committed
            .iter()
            .map(|word| word.text.as_str())
            .collect();
        let text = raw.trim().to_owned();
        let all_words: Vec<BoundaryWord> = committed
            .iter()
            .map(|word| BoundaryWord {
                start_frame: self.first + u64::from(word.start_frame),
                end_frame: word
                    .end_frame
                    .map(|end| self.first + u64::from(end)),
                text: word.text.trim().to_owned(),
            })
            .collect();
        if let Some(output) = output
            && !text.is_empty()
        {
            let limit = if end < self.words.len() {
                self.at(end)
            } else {
                self.owned.end
            };
            *output = speaker_words(committed, self.first, limit, rate);
        }
        let first_words = all_words
            .iter()
            .take(MAX_RECEIPT_BOUNDARY_WORDS)
            .cloned()
            .collect();
        let last_words = all_words
            .iter()
            .rev()
            .take(MAX_RECEIPT_BOUNDARY_WORDS)
            .rev()
            .cloned()
            .collect();
        let receipt = WindowCommitReceipt {
            start_frame: self.owned.start,
            end_frame: self.owned.end,
            validation,
            first_words,
            last_words,
            content_sha256: None,
        };
        (
            LiveSegment {
                start_frame: self.owned.start,
                end_frame: self.owned.end,
                text: if text.is_empty() { " ".into() } else { text },
            },
            receipt,
            all_words,
        )
    }
}

fn identity(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[(u32, &str)]) -> Vec<TimedWord> {
        items
            .iter()
            .map(|&(start_frame, text)| TimedWord {
                start_frame,
                end_frame: None,
                text: text.into(),
            })
            .collect()
    }

    #[test]
    fn seam_keeps_one_lexical_word_when_its_two_times_disagree() {
        for (old, new) in [(992, 26), (1012, 14)] {
            let previous = WindowText::new(
                0,
                0..1000,
                words(&[(950, "a"), (old, " word"), (1040, " after")]),
            );
            let mut next =
                WindowText::new(980, 1000..1500, words(&[(new, "word"), (60, " after")]));
            let first = previous.join(&mut next, 100, None).unwrap();
            let second = next.finish(100, None);
            assert_eq!(format!("{} {}", first.text, second.text), "a word after");
        }
    }

    #[test]
    fn seam_disagreement_does_not_make_previous_words_authoritative() {
        let previous = WindowText::new(0, 0..1000, words(&[(994, "different")]));
        let mut next = WindowText::new(950, 1000..1500, words(&[(50, "other")]));
        assert!(previous.join(&mut next, 100, None).is_err());
    }

    #[test]
    fn a_single_widely_separated_match_might_be_two_repetitions() {
        let previous = WindowText::new(0, 0..1000, words(&[(990, "very")]));
        let mut next = WindowText::new(900, 1000..1500, words(&[(110, "very")]));
        assert!(previous.join(&mut next, 100, None).is_err());
    }

    #[test]
    fn ambiguous_repeat_cause_is_independent_of_relative_word_indices() {
        let previous = WindowText::new(
            0,
            0..1000,
            words(&[(900, " other"), (990, " very")]),
        );
        let mut next = WindowText::new(900, 1000..1500, words(&[(110, " very")]));
        let conflict = previous
            .join(&mut next, 100, None)
            .expect_err("a widely separated repeated word is ambiguous");
        assert_eq!(conflict.0, JoinConflictCause::AmbiguousRepeat);
    }

    #[test]
    fn seam_matches_a_phrase_inside_the_shared_overlap_beyond_the_old_radius() {
        // At 100 frames/s the old ±50-frame candidate window omitted both sides,
        // although each pair is within the 30-frame jitter and repeats as a phrase.
        let previous = WindowText::new(
            0,
            0..1000,
            words(&[(900, " alpha"), (940, " beta")]),
        );
        let mut next = WindowText::new(
            800,
            1000..1500,
            words(&[(110, " alpha"), (170, " beta"), (300, " gamma")]),
        );
        let first = previous.join(&mut next, 100, None).unwrap();
        let second = next.finish(100, None);
        assert_eq!(format!("{} {}", first.text, second.text), "alpha beta gamma");
    }

    #[test]
    fn quiet_seam_clearance_uses_word_starts_inside_the_quiet_guard() {
        let clear = WindowText::new(
            0,
            0..2_000,
            vec![
                TimedWord { start_frame: 749, end_frame: Some(1_100), text: " left".into() },
                TimedWord { start_frame: 1_251, end_frame: Some(1_350), text: " right".into() },
            ],
        );
        assert!(clear.places_words_clear_of_seam(1_000, 250));
        for start in [750, 800, 1_000, 1_200, 1_250] {
            let inside = WindowText::new(
                0,
                0..2_000,
                vec![TimedWord { start_frame: start, end_frame: Some(start + 50), text: " edge".into() }],
            );
            assert!(!inside.places_words_clear_of_seam(1_000, 250), "start {start}");
        }
        let empty = WindowText::new(0, 0..2_000, Vec::new());
        assert!(empty.places_words_clear_of_seam(250, 250));
        assert!(!empty.places_words_clear_of_seam(249, 250));
        let offset = WindowText::new(
            10_000,
            10_000..12_000,
            vec![
                TimedWord { start_frame: 749, end_frame: Some(1_100), text: " left".into() },
                TimedWord { start_frame: 1_251, end_frame: Some(1_350), text: " right".into() },
            ],
        );
        assert!(offset.places_words_clear_of_seam(11_000, 250));
        for start in [750, 1_250] {
            let boundary = WindowText::new(
                10_000,
                10_000..12_000,
                vec![TimedWord { start_frame: start, end_frame: Some(start + 50), text: " edge".into() }],
            );
            assert!(!boundary.places_words_clear_of_seam(11_000, 250), "start {start}");
        }
    }

    #[test]
    fn boundary_clearance_infers_bounded_missing_word_ends_and_rejects_crossing() {
        let missing_end = |start_frame, text: &str| TimedWord {
            start_frame,
            end_frame: None,
            text: text.into(),
        };
        // A final left-context word without an end is safe when its bounded
        // inference (MAX_INFERRED_WORD_MS = 400 ms = 40 frames at 100 Hz) ends
        // before the 25-frame quiet guard.
        let safe = WindowText::new(0, 0..500, vec![missing_end(400, " safe")]);
        assert!(safe.clears_boundary(500, 25, 50, 100));
        // The same missing end starting 60 frames before the seam is outside the
        // ±50-frame start window but its inferred end (480) crosses the quiet
        // boundary (475) and must be rejected.
        let crossing = WindowText::new(0, 0..500, vec![missing_end(440, " crossing")]);
        assert!(!crossing.clears_boundary(500, 25, 50, 100));
        // An earlier missing end followed by a later word is bounded by the next
        // word's start as well as the inferred cap.
        let bounded = WindowText::new(
            0,
            0..500,
            vec![missing_end(380, " early"), TimedWord {
                start_frame: 440,
                end_frame: Some(448),
                text: " later".into(),
            }],
        );
        assert!(bounded.clears_boundary(500, 25, 50, 100));
        let unsafe_earlier = WindowText::new(
            0,
            0..500,
            vec![missing_end(430, " early"), TimedWord {
                start_frame: 470,
                end_frame: Some(490),
                text: " later".into(),
            }],
        );
        assert!(!unsafe_earlier.clears_boundary(500, 25, 50, 100));
    }
}
