use super::LiveSegment;
use crate::live_speakers::{SpeakerWord, speaker_words};
use local_asr::TimedWord;
use std::ops::Range;

/// A strict join found no shared word at the seam. This is a scheduling
/// disagreement, not an audio or capture failure: the caller freezes the accepted
/// frontier and resumes from a later window with its own words.
#[derive(Debug)]
pub(super) struct JoinConflict;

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
    pub(super) fn clears_boundary(&self, seam: u64, quiet: u64, radius: u64) -> bool {
        if !self.bounds(seam, radius).is_empty() {
            return false;
        }
        let previous = &self.words[..self.before_end(seam)];
        previous.last().is_none_or(|word| word.end_frame.is_some())
            && previous.iter().all(|word| {
                word.end_frame.is_none_or(|end| self.first + u64::from(end) <= seam - quiet)
            })
    }

    /// Cut once at a jointly recognized word in the overlap, rather than applying two independent timestamp thresholds.
    pub(super) fn join(self, next: &mut Self, rate: u32, words: Option<&mut Vec<SpeakerWord>>) -> Result<LiveSegment, JoinConflict> {
        let seam = self.owned.end;
        let radius = u64::from(rate) / 2;
        let jitter = u64::from(rate) * 3 / 10;
        let left = self.bounds(seam, radius);
        let right = next.bounds(seam, radius);
        let mut best = None;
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
        let i = if let Some((_, i, j)) = best {
            next.start = j;
            i
        } else if left.is_empty() && right.is_empty() {
            next.start = next.before_end(seam);
            self.before_end(seam)
        } else {
            return Err(JoinConflict);
        };
        Ok(self.commit(i, rate, words))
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
        self.commit(end, rate, words)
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

    fn commit(self, end: usize, rate: u32, output: Option<&mut Vec<SpeakerWord>>) -> LiveSegment {
        let text = self.text(end);
        if let Some(output) = output
            && !text.is_empty()
        {
            let end = end.max(self.start);
            let limit = if end < self.words.len() { self.at(end) } else { self.owned.end };
            *output = speaker_words(&self.words[self.start..end], self.first, limit, rate);
        }
        LiveSegment {
            start_frame: self.owned.start,
            end_frame: self.owned.end,
            text: if text.is_empty() { " ".into() } else { text },
        }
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
}
