//! A saved-audio pass has its own measurement origin. A discarded attempt cannot contribute work or throughput to the new bar.

use super::{RateEstimate, frames_to_seconds};
use std::time::{Duration, Instant};

/// Why the finalizer selected the saved-audio pass. Only the decision point can distinguish an unsafe seam from missing evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpeechPassKind {
    Remainder,
    Initial { requested: bool },
    Requested,
    UnsafeJoin,
    MissingProof,
    RemainderFailed,
    SpeakerTiming,
}

/// Snapshot only the information the saved-audio finalizer cannot recover from the journal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveSpeechContext {
    pub requested_full_decode: bool,
    pub had_live_result: bool,
    pub unsafe_join: bool,
    pub measured_audio_per_wall: Option<f64>,
}

impl LiveSpeechContext {
    pub(crate) fn full_pass_kind(
        self,
        rejected_proof: bool,
        failed_remainder: bool,
    ) -> SpeechPassKind {
        if failed_remainder {
            SpeechPassKind::RemainderFailed
        } else if self.requested_full_decode {
            if self.had_live_result {
                SpeechPassKind::Requested
            } else {
                SpeechPassKind::Initial { requested: true }
            }
        } else if !self.had_live_result {
            SpeechPassKind::Initial { requested: false }
        } else if self.unsafe_join && !rejected_proof {
            SpeechPassKind::UnsafeJoin
        } else {
            SpeechPassKind::MissingProof
        }
    }
}

impl SpeechPassKind {
    pub fn is_replay(self) -> bool {
        !matches!(self, Self::Remainder | Self::Initial { .. })
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Requested | Self::Initial { requested: true } => "Full final decode",
            Self::UnsafeJoin | Self::MissingProof | Self::RemainderFailed | Self::SpeakerTiming => {
                "Reprocessing audio"
            }
            Self::Remainder | Self::Initial { requested: false } => "Transcribing",
        }
    }

    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Remainder => None,
            Self::Initial { requested: false } => {
                Some("Transcribing saved audio: no live result was available.")
            }
            Self::Initial { requested: true } | Self::Requested => {
                Some("Full final decode is enabled in Models.")
            }
            Self::UnsafeJoin => {
                Some("Reprocessing audio: live segments could not be joined reliably.")
            }
            Self::MissingProof => Some("Reprocessing audio: live coverage could not be verified."),
            Self::RemainderFailed => {
                Some("Reprocessing audio: the remaining audio could not be transcribed separately.")
            }
            Self::SpeakerTiming => {
                Some("Reprocessing audio: speaker labels need one verified word timeline.")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedSpeechPass {
    pub kind: SpeechPassKind,
    pub frames: u64,
    pub sample_rate: u32,
    pub measured_audio_per_wall: Option<f64>,
}

/// Attempts are local to one take's job. The start event carries the new measurement origin and its presentation in one update.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeechPassEvent {
    pub attempt: u32,
    pub update: SpeechPassUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SpeechPassUpdate {
    Started(SavedSpeechPass),
    Decoder { completed: u64, total: u64 },
    Reused,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeechPassProjection {
    pub kind: SpeechPassKind,
    pub fraction: f64,
    pub remaining: Option<Duration>,
}

pub struct SpeechPassProgress {
    kind: SpeechPassKind,
    input_seconds: f64,
    fraction: f64,
    rate: Option<RateEstimate>,
    last_sample: Option<(f64, Instant)>,
}

impl SpeechPassProgress {
    pub fn new(pass: SavedSpeechPass) -> Self {
        Self {
            kind: pass.kind,
            input_seconds: frames_to_seconds(pass.frames, pass.sample_rate),
            fraction: 0.0,
            rate: pass
                .measured_audio_per_wall
                .filter(|rate| rate.is_finite() && *rate > 0.0)
                .map(RateEstimate::new),
            last_sample: None,
        }
    }

    /// Decoder work can be reported in input frames or native slices. Use the share of the actual pass, not an assumed source-frame count.
    pub fn observe(&mut self, completed: u64, total: u64, at: Instant) {
        if total == 0 || completed > total {
            return;
        }
        let fraction = completed as f64 / total as f64;
        if fraction <= self.fraction || self.last_sample.is_some_and(|(_, previous)| at < previous)
        {
            return;
        }
        self.fraction = fraction;
        let (previous, started) = *self.last_sample.get_or_insert((fraction, at));
        let elapsed = at.duration_since(started);
        if elapsed < Duration::from_millis(100) || self.input_seconds == 0.0 {
            return;
        }
        let audio = self.input_seconds * (fraction - previous);
        if let Some(rate) = &mut self.rate {
            rate.observe(Duration::from_secs_f64(audio), elapsed);
        } else {
            self.rate = Some(RateEstimate::new(audio / elapsed.as_secs_f64()));
        }
        self.last_sample = Some((fraction, at));
    }

    pub fn projection(&self) -> SpeechPassProjection {
        let remaining = if self.fraction == 1.0 {
            Some(Duration::ZERO)
        } else {
            self.rate
                .filter(|_| self.input_seconds > 0.0)
                .and_then(|rate| {
                    Duration::try_from_secs_f64(
                        self.input_seconds * (1.0 - self.fraction) / rate.audio_per_wall(),
                    )
                    .ok()
                })
        };
        SpeechPassProjection {
            kind: self.kind,
            fraction: self.fraction,
            remaining,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn pass(kind: SpeechPassKind, frames: u64, rate: Option<f64>) -> SavedSpeechPass {
        SavedSpeechPass {
            kind,
            frames,
            sample_rate: 100,
            measured_audio_per_wall: rate,
        }
    }

    #[test]
    fn a_full_pass_replaces_tail_progress_and_eta_together() {
        let now = Instant::now();
        let mut tail = SpeechPassProgress::new(pass(SpeechPassKind::Remainder, 200, Some(2.0)));
        tail.observe(3, 4, now);
        assert_eq!(tail.projection().fraction, 0.75);
        assert_eq!(
            tail.projection().remaining,
            Some(Duration::from_millis(250))
        );

        let mut full = SpeechPassProgress::new(pass(SpeechPassKind::UnsafeJoin, 2000, Some(2.0)));
        let start = full.projection();
        assert_eq!(
            start.kind.reason(),
            Some("Reprocessing audio: live segments could not be joined reliably.")
        );
        assert!(start.kind.is_replay());
        assert_eq!(start.fraction, 0.0);
        assert_eq!(start.remaining, Some(Duration::from_secs(10)));

        full.observe(3, 12, now);
        assert_eq!(
            full.projection().remaining,
            Some(Duration::from_millis(7500))
        );
        full.observe(6, 12, now + Duration::from_secs(5));
        let measured = full.projection();
        assert_eq!(measured.fraction, 0.5);
        // A genuine 5 s window for 5 s of input refines the old 2x live estimate toward 1x.
        assert!((measured.remaining.unwrap().as_secs_f64() - 10.0 / 1.65).abs() < 0.001);
        full.observe(5, 12, now + Duration::from_secs(6));
        assert_eq!(full.projection(), measured);
    }

    #[test]
    fn first_decode_stays_unknown_until_it_has_an_actual_rate() {
        let now = Instant::now();
        let mut initial = SpeechPassProgress::new(pass(
            SpeechPassKind::Initial { requested: false },
            2000,
            None,
        ));
        assert!(!initial.projection().kind.is_replay());
        assert_eq!(initial.projection().remaining, None);
        initial.observe(1, 4, now);
        assert_eq!(initial.projection().remaining, None);
        initial.observe(2, 4, now + Duration::from_secs(5));
        assert_eq!(
            initial.projection().remaining,
            Some(Duration::from_secs(10))
        );
        initial.observe(4, 4, now + Duration::from_secs(15));
        assert_eq!(initial.projection().fraction, 1.0);
        assert_eq!(initial.projection().remaining, Some(Duration::ZERO));
        initial.observe(1, 4, now + Duration::from_secs(16));
        assert_eq!(initial.projection().fraction, 1.0);
    }

    #[test]
    fn a_full_decode_has_only_the_reason_observed_at_stop() {
        let context = LiveSpeechContext {
            had_live_result: true,
            unsafe_join: true,
            ..Default::default()
        };
        assert_eq!(
            context.full_pass_kind(false, false),
            SpeechPassKind::UnsafeJoin
        );
        assert_eq!(
            context.full_pass_kind(true, false),
            SpeechPassKind::MissingProof
        );
        assert_eq!(
            context.full_pass_kind(false, true),
            SpeechPassKind::RemainderFailed
        );
        assert_eq!(
            LiveSpeechContext {
                requested_full_decode: true,
                ..context
            }
            .full_pass_kind(false, false),
            SpeechPassKind::Requested,
        );
        assert_eq!(
            LiveSpeechContext {
                requested_full_decode: true,
                ..Default::default()
            }
            .full_pass_kind(false, false),
            SpeechPassKind::Initial { requested: true },
        );
        assert_eq!(
            LiveSpeechContext::default().full_pass_kind(false, false),
            SpeechPassKind::Initial { requested: false }
        );
        assert_eq!(
            LiveSpeechContext {
                unsafe_join: true,
                ..Default::default()
            }
            .full_pass_kind(false, false),
            SpeechPassKind::Initial { requested: false }
        );
    }
}
