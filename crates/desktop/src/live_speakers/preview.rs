use super::{LiveSpeakerCaption, SpeakerWord};
use crate::speaker_timeline::SpeakerTimeline;
use local_asr::speaker_stream::SPEAKER_CHANNELS;
use std::sync::{Mutex, atomic::{AtomicU8, Ordering}};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeakerActivity {
    Unknown,
    Speaking(u8),
    Unavailable,
}

#[derive(Default)]
pub(super) struct ActivityFilter {
    current: u8,
    candidate: u8,
    frames: u8,
}

impl ActivityFilter {
    pub(super) fn observe(&mut self, rows: &[[f32; SPEAKER_CHANNELS]]) -> u8 {
        for row in rows {
            let mut active = row.iter().enumerate().filter(|(_, score)| **score >= 0.5);
            let first = active.next();
            let candidate = match (first, active.next()) {
                (Some((index, score)), None)
                    if row.iter().enumerate().all(|(other, other_score)| other == index || score - other_score >= 0.08) =>
                {
                    index as u8 + 1
                }
                _ => 0,
            };
            if candidate != self.candidate {
                self.candidate = candidate;
                self.frames = 0;
            }
            self.frames = self.frames.saturating_add(1);
            let settle = match (self.current, candidate) {
                (_, 0) => 30,
                (0, _) => 12,
                _ => 18,
            };
            if self.frames >= settle {
                self.current = candidate;
            }
        }
        self.current
    }
}

#[derive(Default)]
pub(super) struct Presentation {
    activity: AtomicU8,
    captions: Mutex<Captions>,
}

#[derive(Default)]
struct Captions {
    accepted: Option<LiveSpeakerCaption>,
    draft: Option<Draft>,
}

struct Draft {
    start_ms: u64,
    end_ms: u64,
    preview: LiveSpeakerCaption,
    reconciled: Option<LiveSpeakerCaption>,
    superseded_at: Option<u64>,
}

impl Presentation {
    pub(super) fn activity(&self) -> SpeakerActivity {
        match self.activity.load(Ordering::Acquire) {
            0 => SpeakerActivity::Unknown,
            speaker => SpeakerActivity::Speaking(speaker),
        }
    }

    pub(super) fn publish_activity(&self, speaker: u8) {
        self.activity.store(speaker, Ordering::Release);
    }

    pub(super) fn caption(&self, committed: u64) -> Option<LiveSpeakerCaption> {
        let state = self.captions.lock().ok()?;
        if let Some(draft) = &state.draft {
            if let Some(reconciled) = &draft.reconciled
                && reconciled.journal_boundary <= committed
            {
                return Some(reconciled.clone());
            }
            if draft.superseded_at.is_none_or(|boundary| committed < boundary) {
                return Some(draft.preview.clone());
            }
        }
        state.accepted.as_ref().filter(|caption| caption.journal_boundary <= committed).cloned()
    }

    pub(super) fn publish_draft(
        &self, words: &[SpeakerWord], timeline: &SpeakerTimeline<'_>,
    ) -> bool {
        let Some((word, speaker)) = words.iter().rev().take(32).find_map(|word| {
            if !word.text.chars().any(char::is_alphanumeric) {
                return None;
            }
            timeline.direct(word.start_ms..word.end_ms, None).map(|id| (word, id))
        }) else {
            return false;
        };
        let text = word.text.trim();
        if text.chars().count() > 96 {
            return false;
        }
        let mut state = self.captions.lock().unwrap();
        // A new hypothesis may borrow older context. It may not replace an already visible excerpt from the same time range.
        if state.draft.as_ref().is_some_and(|draft| word.start_ms <= draft.start_ms.saturating_add(120)) {
            return true;
        }
        state.draft = Some(Draft {
            start_ms: word.start_ms,
            end_ms: word.end_ms,
            preview: LiveSpeakerCaption { speaker: Some(speaker), text: text.to_owned(), journal_boundary: 0, provisional: true },
            reconciled: None,
            superseded_at: None,
        });
        true
    }

    pub(super) fn reconcile(&self, word: &SpeakerWord, speaker: Option<u8>) {
        let mut state = self.captions.lock().unwrap();
        let Some(draft) = &mut state.draft else { return };
        if draft.reconciled.is_none()
            && draft.start_ms.abs_diff(word.start_ms) <= 120
            && draft.start_ms < word.end_ms && word.start_ms < draft.end_ms
            && draft.preview.text == word.text.trim() {
            draft.reconciled = Some(LiveSpeakerCaption {
                speaker,
                text: draft.preview.text.clone(),
                journal_boundary: word.journal_boundary,
                provisional: false,
            });
        } else if word.start_ms >= draft.end_ms.saturating_add(120) && draft.superseded_at.is_none() {
            // A seam can carry the matching word into a later segment. Only the word stream, not the preceding window checkpoint, can retire the excerpt.
            draft.superseded_at = Some(word.journal_boundary);
        }
    }

    pub(super) fn publish_accepted(&self, caption: LiveSpeakerCaption) {
        let mut state = self.captions.lock().unwrap();
        if let Some(draft) = &mut state.draft
            && draft.reconciled.as_ref().is_some_and(|same| same.journal_boundary < caption.journal_boundary)
        {
            state.draft = None;
        }
        state.accepted = Some(caption);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(id: usize) -> [f32; SPEAKER_CHANNELS] {
        let mut row = [0.0; SPEAKER_CHANNELS];
        row[id - 1] = 0.92;
        row
    }

    #[test]
    fn speaking_indicator_requires_sustained_activity_and_does_not_flash_between_turns() {
        let mut filter = ActivityFilter::default();
        assert_eq!(filter.observe(&[observation(1); 11]), 0);
        assert_eq!(filter.observe(&[observation(1)]), 1);
        assert_eq!(filter.observe(&[observation(2); 17]), 1);
        assert_eq!(filter.observe(&[observation(1)]), 1);
        assert_eq!(filter.observe(&[observation(2); 18]), 2);
        let mut overlap = observation(2);
        overlap[0] = 0.93;
        assert_eq!(filter.observe(&[overlap; 29]), 2);
        assert_eq!(filter.observe(&[overlap]), 0);
        assert_eq!(filter.observe(&[observation(1); 12]), 1);
    }

    #[test]
    fn matching_checkpoint_can_change_only_the_speaker_of_a_provisional_word() {
        let presentation = Presentation::default();
        let rows = [observation(1); 80];
        let timeline = SpeakerTimeline::new(&rows, 0).unwrap();
        let word = SpeakerWord { start_ms: 100, end_ms: 300, text: " original".into(), journal_boundary: 0 };
        assert!(presentation.publish_draft(&[word], &timeline));
        let first = presentation.caption(0).unwrap();
        assert!(first.provisional);
        assert_eq!(first.speaker, Some(1));
        let mut changed = SpeakerWord { start_ms: 110, end_ms: 290, text: "revised".into(), journal_boundary: 1000 };
        presentation.reconcile(&changed, Some(2));
        assert_eq!(presentation.caption(800).unwrap().text, first.text);
        changed.text = "original".into();
        presentation.reconcile(&changed, Some(2));
        assert!(presentation.caption(999).unwrap().provisional);
        let settled = presentation.caption(1000).unwrap();
        assert_eq!(settled.text, first.text);
        assert_eq!(settled.speaker, Some(2));
        assert!(!settled.provisional);
    }
}
