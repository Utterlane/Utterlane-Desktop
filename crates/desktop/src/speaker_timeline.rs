use std::{io, ops::Range};

const SPEAKERS: usize = 8;
const FRAME_MS: u64 = 10;
const FLOOR: f64 = 0.5;
const MARGIN: f64 = 0.08;
const STRONG_MS: u64 = 30;
const CONFIRM_MS: u64 = 200;
const BRIDGE_MS: u64 = 1000;
const TOLERANCE_MS: u64 = 120;

/// One bounded slice of the recording's 10 ms Sortformer probability clock. Automatic speaker IDs are the model's stable channels.
pub(crate) struct SpeakerTimeline<'a> {
    rows: &'a [[f32; SPEAKERS]],
    first: u64,
    end: u64,
    initial: Option<(u8, u64)>,
}

impl<'a> SpeakerTimeline<'a> {
    pub(crate) fn new(rows: &'a [[f32; SPEAKERS]], first_frame: u64) -> io::Result<Self> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "Invalid speaker probabilities.");
        if !rows.iter().flatten().all(|p| (0.0..=1.0).contains(p)) {
            return Err(invalid());
        }
        let first = first_frame.checked_mul(FRAME_MS).ok_or_else(invalid)?;
        let end = first_frame
            .checked_add(rows.len() as u64)
            .and_then(|frame| frame.checked_mul(FRAME_MS))
            .ok_or_else(invalid)?;
        Ok(Self {
            rows,
            first,
            end,
            initial: None,
        })
    }

    pub(crate) fn speaker(
        &self,
        word: Range<u64>,
        previous: Option<u8>,
        coarse: bool,
    ) -> Option<u8> {
        self.resolve(word, previous, coarse, true)
    }

    pub(crate) fn direct(&self, word: Range<u64>, previous: Option<u8>) -> Option<u8> {
        self.resolve(word, previous, false, false)
    }

    pub(crate) fn with_initial(mut self, evidence: &InitialSpeaker) -> Self {
        self.initial = evidence.unambiguous();
        self
    }

    fn resolve(
        &self,
        word: Range<u64>,
        previous: Option<u8>,
        coarse: bool,
        fallback: bool,
    ) -> Option<u8> {
        if word.start < self.first || word.end > self.end || word.is_empty() {
            return None;
        }
        let evidence = self.evidence(word.clone());
        let overlapping = evidence.overlap >= STRONG_MS || evidence.overlap > evidence.voiced / 2;
        if overlapping || (coarse
            && evidence
                .active
                .iter()
                .filter(|&&ms| ms >= STRONG_MS)
                .count()
                > 1)
        {
            return None;
        }
        if let Some(speaker) = evidence.winner(previous) {
            return Some(speaker);
        }
        if !fallback {
            return None;
        }
        // A boundary near an unvoiced phoneme can use its explicit alignment tolerance, but extra context must not outvote a competing voice.
        if !coarse && word.end - word.start <= BRIDGE_MS + 2 * TOLERANCE_MS {
            let expanded = self.evidence(
                word.start.saturating_sub(TOLERANCE_MS).max(self.first)
                    ..word.end.saturating_add(TOLERANCE_MS).min(self.end),
            );
            if let Some(speaker) = expanded.winner(previous)
                && expanded.active[usize::from(speaker - 1)] >= STRONG_MS
                && expanded
                    .active
                    .iter()
                    .filter(|&&ms| ms >= STRONG_MS)
                    .count()
                    == 1
            {
                return Some(speaker);
            }
        }
        if evidence.voiced >= STRONG_MS {
            return None;
        }
        if !coarse
            && let Some((speaker, onset)) = self.initial
            && (word.end..=word.end.saturating_add(BRIDGE_MS)).contains(&onset)
        {
            return Some(speaker);
        }
        let start = word.start / FRAME_MS;
        let end = word.end.div_ceil(FRAME_MS);
        let floor = self.first / FRAME_MS;
        let ceiling = self.end / FRAME_MS;
        let left =
            self.neighbor((floor.max(start.saturating_sub(BRIDGE_MS / FRAME_MS))..start).rev());
        let right = self.neighbor(end..ceiling.min(end + BRIDGE_MS / FRAME_MS));
        match (left, right) {
            (Some((a, left)), Some((b, right)))
                if a == b && (right - left - 1) * FRAME_MS <= BRIDGE_MS =>
            {
                Some(a)
            }
            (None, Some((speaker, frame))) if !coarse => {
                self.next_isolated_speaker(word, speaker, frame * FRAME_MS)
            }
            // Only a genuinely clipped edge can borrow the sole nearby voice.
            (Some((speaker, frame)), None)
                if word.end > self.end.saturating_sub(TOLERANCE_MS)
                    && word.end.saturating_sub((frame + 1) * FRAME_MS) <= TOLERANCE_MS =>
            {
                Some(speaker)
            }
            _ => None,
        }
    }

    fn next_isolated_speaker(&self, word: Range<u64>, speaker: u8, onset: u64) -> Option<u8> {
        let prior = word.start.checked_sub(2 * BRIDGE_MS)?;
        if prior < self.first
            || onset < word.end
            || onset - word.end > BRIDGE_MS
            || self.evidence(prior..word.start).voiced != 0
        {
            return None;
        }
        for duration in [STRONG_MS, CONFIRM_MS] {
            let end = word
                .end
                .saturating_add(TOLERANCE_MS)
                .max(onset + duration)
                .min(self.end);
            let evidence = self.evidence(word.start.saturating_sub(TOLERANCE_MS)..end);
            if evidence
                .active
                .iter()
                .enumerate()
                .any(|(channel, &ms)| channel + 1 != usize::from(speaker) && ms > 0)
            {
                return None;
            }
            if evidence.winner(None) == Some(speaker) {
                return Some(speaker);
            }
        }
        None
    }

    fn neighbor(&self, frames: impl Iterator<Item = u64>) -> Option<(u8, u64)> {
        let mut candidate = None;
        let mut onset = 0;
        let mut run = 0;
        for frame in frames {
            let row = &self.rows[(frame - self.first / FRAME_MS) as usize];
            let next = frame_speaker(row, FLOOR, MARGIN);
            if next != candidate {
                candidate = next;
                onset = frame;
                run = 0;
            }
            if let Some(speaker) = candidate {
                run += FRAME_MS;
                if run >= STRONG_MS {
                    return Some((speaker, onset));
                }
            }
        }
        None
    }

    fn evidence(&self, span: Range<u64>) -> Evidence {
        let mut evidence = Evidence::default();
        let first = self.first / FRAME_MS;
        for frame in span.start / FRAME_MS..span.end.div_ceil(FRAME_MS) {
            let row = &self.rows[(frame - first) as usize];
            if !row.iter().any(|&p| f64::from(p) > FLOOR) {
                continue;
            }
            let weight = span.end.min((frame + 1) * FRAME_MS) - span.start.max(frame * FRAME_MS);
            evidence.voiced += weight;
            if row.iter().filter(|&&p| f64::from(p) > FLOOR).take(2).count() == 2 {
                evidence.overlap += weight;
            }
            for (i, &p) in row.iter().enumerate() {
                let p = f64::from(p);
                evidence.mass[i] += p * weight as f64;
                if p > FLOOR {
                    evidence.active[i] += weight;
                }
            }
        }
        evidence
    }
}

fn frame_speaker(row: &[f32; SPEAKERS], threshold: f64, margin: f64) -> Option<u8> {
    let (best, second) = strongest(row);
    (f64::from(row[best]) > threshold && f64::from(row[best] - row[second]) >= margin)
        .then_some(best as u8 + 1)
}

/// Keep first-voice evidence across retention of the rolling probability window.
#[derive(Default)]
pub(crate) struct InitialSpeaker {
    active: [u8; SPEAKERS],
    candidate: Option<u8>,
    candidate_ms: u64,
    strong_ms: u64,
    confirmed: Option<(u8, u64)>,
}

impl InitialSpeaker {
    pub(crate) fn observe(&mut self, first_frame: u64, rows: &[[f32; SPEAKERS]]) {
        for (index, row) in rows.iter().enumerate() {
            if self.confirmed.is_some() {
                return;
            }
            for (counter, probability) in self.active.iter_mut().zip(row) {
                if f64::from(*probability) > FLOOR && *counter < (STRONG_MS / FRAME_MS) as u8 {
                    *counter += 1;
                }
            }
            let best = frame_speaker(row, FLOOR, MARGIN);
            if best != self.candidate {
                self.candidate = best;
                self.candidate_ms = 0;
                self.strong_ms = 0;
            }
            if let Some(speaker) = best {
                self.candidate_ms += FRAME_MS;
                self.strong_ms = if frame_speaker(row, 0.7, 0.2) == best {
                    self.strong_ms + FRAME_MS
                } else {
                    0
                };
                let ready = if self.strong_ms >= STRONG_MS {
                    STRONG_MS
                } else {
                    CONFIRM_MS
                };
                if self.strong_ms >= STRONG_MS || self.candidate_ms >= CONFIRM_MS {
                    let end = (first_frame + index as u64 + 1) * FRAME_MS;
                    self.confirmed = Some((speaker, end - ready));
                }
            }
        }
    }

    fn unambiguous(&self) -> Option<(u8, u64)> {
        self.confirmed.filter(|&(speaker, _)| {
            self.active.iter().enumerate().all(|(i, &frames)| {
                i + 1 == usize::from(speaker) || u64::from(frames) * FRAME_MS < STRONG_MS
            })
        })
    }
}

fn strongest<T: PartialOrd>(values: &[T; SPEAKERS]) -> (usize, usize) {
    let (mut best, mut second) = if values[0] >= values[1] {
        (0, 1)
    } else {
        (1, 0)
    };
    for i in 2..SPEAKERS {
        if values[i] > values[best] {
            second = best;
            best = i;
        } else if values[i] > values[second] {
            second = i;
        }
    }
    (best, second)
}

#[derive(Default)]
struct Evidence {
    mass: [f64; SPEAKERS],
    active: [u64; SPEAKERS],
    voiced: u64,
    overlap: u64,
}

impl Evidence {
    fn winner(&self, previous: Option<u8>) -> Option<u8> {
        let (best, second) = strongest(&self.mass);
        let confidence = self.mass[best] / self.voiced as f64;
        let margin = (self.mass[best] - self.mass[second]) / self.voiced as f64;
        let speaker = best as u8 + 1;
        let strong = confidence >= 0.7 && margin >= 0.2;
        let required = if strong || previous == Some(speaker) {
            STRONG_MS
        } else {
            CONFIRM_MS
        };
        (self.voiced >= required && confidence > FLOOR && margin >= MARGIN).then_some(speaker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(speaker: usize) -> [f32; SPEAKERS] {
        let mut row = [0.0; SPEAKERS];
        row[speaker] = 0.9;
        row
    }

    #[test]
    fn evidence_is_integrated_over_the_word_instead_of_sampling_its_onset() {
        let mut rows = vec![voice(0); 4];
        rows.extend([voice(1); 30]);
        let attributor = SpeakerTimeline::new(&rows, 0).unwrap();
        assert_eq!(attributor.speaker(0..300, None, false), Some(2));
    }

    #[test]
    fn overlapping_voices_stay_unknown_even_with_an_obvious_score_leader() {
        let rows = [[0.95, 0.65, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]; 30];
        let timeline = SpeakerTimeline::new(&rows, 0).unwrap();
        assert_eq!(timeline.direct(10..240, Some(1)), None);
        assert_eq!(timeline.speaker(10..240, Some(1), false), None);
    }

    #[test]
    fn a_short_word_with_mostly_overlapping_evidence_stays_unclear() {
        let overlap = [0.95, 0.65, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let rows = [overlap, overlap, voice(0)];
        let timeline = SpeakerTimeline::new(&rows, 0).unwrap();
        assert_eq!(timeline.direct(0..30, Some(1)), None);
        assert_eq!(timeline.speaker(0..30, Some(1), false), None);
    }

    #[test]
    fn a_brief_silence_can_bridge_one_voice_but_not_competing_voices() {
        let mut rows = vec![voice(0); 30];
        rows.extend([[0.0; SPEAKERS]; 50]);
        rows.extend([voice(0); 30]);
        assert_eq!(
            SpeakerTimeline::new(&rows, 0)
                .unwrap()
                .speaker(410..700, None, false),
            Some(1)
        );
        rows[80..].fill(voice(1));
        assert_eq!(
            SpeakerTimeline::new(&rows, 0)
                .unwrap()
                .speaker(410..700, None, false),
            None
        );
        rows[41..70].fill([0.85, 0.85, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        rows[80..].fill(voice(0));
        assert_eq!(
            SpeakerTimeline::new(&rows, 0)
                .unwrap()
                .speaker(410..700, None, false),
            None
        );
    }

    #[test]
    fn lack_of_history_is_not_silence_and_a_spike_cannot_assign_a_speaker() {
        let rows = [voice(0)];
        let attributor = SpeakerTimeline::new(&rows, 1000).unwrap();
        assert_eq!(attributor.speaker(10_000..10_010, None, false), None);
        assert_eq!(attributor.speaker(9990..10_010, None, false), None);
        assert!(SpeakerTimeline::new(&[[f32::NAN; SPEAKERS]], 0).is_err());
    }

    #[test]
    fn untimed_text_cannot_be_assigned_to_multiple_native_voices() {
        let mut rows = vec![voice(0); 20];
        rows.extend([voice(1); 80]);
        let attributor = SpeakerTimeline::new(&rows, 0).unwrap();
        assert_eq!(attributor.speaker(0..1000, None, true), None);
    }

    #[test]
    fn a_returning_voice_keeps_its_identity_after_old_probabilities_are_pruned() {
        let rows = [voice(4); 22];
        let attributor = SpeakerTimeline::new(&rows, 120_000).unwrap();
        assert_eq!(
            attributor.speaker(1_200_000..1_200_210, None, false),
            Some(5)
        );
    }

    #[test]
    fn initial_backfill_requires_a_confirmed_uncontested_voice() {
        let mut rows = vec![[0.0; SPEAKERS]; 50];
        rows.extend([voice(1); 10]);
        let mut initial = InitialSpeaker::default();
        initial.observe(0, &rows);
        assert_eq!(
            SpeakerTimeline::new(&rows, 0)
                .unwrap()
                .with_initial(&initial)
                .speaker(150..220, None, false),
            Some(2)
        );
        // Both channels are credible; neither wins the frame margin. This is
        // initial competition, not a confirmed left neighbor for gap bridging.
        rows[..3].fill([0.78, 0.8, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut initial = InitialSpeaker::default();
        initial.observe(0, &rows);
        assert_eq!(
            SpeakerTimeline::new(&rows, 0)
                .unwrap()
                .with_initial(&initial)
                .speaker(150..220, None, false),
            None
        );
    }
}
