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
    accepted_through_ms: u64,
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
        let accepted = state.accepted.as_ref().filter(|caption| caption.journal_boundary <= committed);
        if let Some(draft) = &state.draft {
            if let Some(reconciled) = &draft.reconciled
                && reconciled.journal_boundary <= committed
            {
                return accepted.filter(|caption| caption.journal_boundary > reconciled.journal_boundary)
                    .or(Some(reconciled)).cloned();
            }
            if draft.superseded_at.is_none_or(|boundary| committed < boundary) {
                return Some(draft.preview.clone());
            }
        }
        accepted.cloned()
    }

    pub(super) fn publish_draft(
        &self, words: &[SpeakerWord], timeline: &SpeakerTimeline<'_>,
    ) -> bool {
        let mut state = self.captions.lock().unwrap();
        if words.last().is_some_and(|word| word.end_ms <= state.accepted_through_ms) {
            return true;
        }
        let Some((word, speaker)) = words.iter().rev().take(32).find_map(|word| {
            if word.start_ms < state.accepted_through_ms || !word.text.chars().any(char::is_alphanumeric) {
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
        state.accepted_through_ms = state.accepted_through_ms.max(word.end_ms);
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
        } else if (word.start_ms >= draft.start_ms || word.end_ms > draft.start_ms)
            && draft.superseded_at.is_none()
        {
            // Only acknowledged word evidence can replace an excerpt. A window
            // boundary alone may precede the matching word at a seam.
            draft.superseded_at = Some(word.journal_boundary);
        }
    }

    pub(super) fn publish_accepted(&self, caption: LiveSpeakerCaption) {
        let mut state = self.captions.lock().unwrap();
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
        presentation.publish_accepted(LiveSpeakerCaption {
            speaker: Some(2), text: "later".into(), journal_boundary: 1200, provisional: false,
        });
        assert_eq!(presentation.caption(1199).unwrap().text, first.text);
        assert_eq!(presentation.caption(1200).unwrap().text, "later");
    }

    #[test]
    fn acknowledged_replacement_retires_stale_provisional_text() {
        let presentation = Presentation::default();
        let rows = [observation(1); 80];
        let timeline = SpeakerTimeline::new(&rows, 0).unwrap();
        let draft = SpeakerWord { start_ms: 100, end_ms: 300, text: "draft".into(), journal_boundary: 0 };
        assert!(presentation.publish_draft(&[draft], &timeline));
        let accepted = SpeakerWord { start_ms: 100, end_ms: 300, text: "actual".into(), journal_boundary: 800 };
        presentation.reconcile(&accepted, Some(1));
        presentation.publish_accepted(LiveSpeakerCaption {
            speaker: Some(1), text: accepted.text, journal_boundary: 800, provisional: false,
        });
        assert_eq!(presentation.caption(799).unwrap().text, "draft");
        let settled = presentation.caption(800).unwrap();
        assert_eq!(settled.text, "actual");
        assert!(!settled.provisional);
    }

    #[test]
    fn draft_delayed_by_speaker_evidence_cannot_cover_accepted_text() {
        let presentation = Presentation::default();
        let rows = [observation(1); 80];
        let timeline = SpeakerTimeline::new(&rows, 0).unwrap();
        let accepted = SpeakerWord { start_ms: 100, end_ms: 300, text: "accepted".into(), journal_boundary: 800 };
        presentation.reconcile(&accepted, Some(1));
        presentation.publish_accepted(LiveSpeakerCaption {
            speaker: Some(1), text: accepted.text, journal_boundary: 800, provisional: false,
        });
        let delayed = SpeakerWord { start_ms: 110, end_ms: 290, text: "delayed draft".into(), journal_boundary: 0 };
        assert!(presentation.publish_draft(&[delayed], &timeline));
        assert_eq!(presentation.caption(800).unwrap().text, "accepted");
    }
}
