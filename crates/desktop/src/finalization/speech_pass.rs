//! A saved-audio pass has its own measurement origin. A discarded attempt cannot contribute work or throughput to the new bar.

use super::{RateEstimate, estimate_expired, estimate_expiry, frames_to_seconds};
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

/// Bounded, local-only counters for join and safe-seam decisions. No transcript, audio or path data belongs here.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LiveJoinDiagnostics {
    pub join_attempts: u64,
    pub join_conflicts: u64,
    pub join_conflict_no_shared: u64,
    pub join_conflict_ambiguous_repeat: u64,
    pub safe_seam_candidates: u64,
    pub safe_seams_recorded: u64,
    pub safe_seam_rejected_timing: u64,
    pub safe_seam_rejected_pcm: u64,
    pub safe_seam_rejected_words: u64,
    pub safe_seam_ledger_overflow: bool,
}

/// Why a stored or absent live proof could not authorize reuse. Kept separate
/// from the approved HUD wording so diagnostics and tests can name the real cause.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ProofRejection {
    #[default]
    None,
    UnsupportedTiming,
    IdentityMismatch,
    JournalMismatch,
    QuietGuard,
    Coverage,
    BoundaryOwnership,
    UnsupportedGaps,
    GapTooLarge,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LiveProofOutcome {
    #[default]
    Absent,
    Accepted,
    IdentityMismatch,
    RejectedValidation,
    WorkerOrTimingFailure,
    UnsafeJoin,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProofDiagnostics {
    pub rejection: ProofRejection,
    pub gap_count: u32,
    pub gap_frames: u64,
    pub gap_samples: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LiveFinalizationDiagnostics {
    pub joins: LiveJoinDiagnostics,
    pub proof: LiveProofOutcome,
    pub rejection: ProofRejection,
    pub gap_count: u32,
    pub gap_frames: u64,
    pub gap_samples: u64,
    pub full_pass: Option<SpeechPassKind>,
}

/// Snapshot only the information the saved-audio finalizer cannot recover from the journal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveSpeechContext {
    pub requested_full_decode: bool,
    pub had_live_result: bool,
    pub unsafe_join: bool,
    pub worker_or_timing_failure: bool,
    pub measured_audio_per_wall: Option<f64>,
    pub join_diagnostics: LiveJoinDiagnostics,
}

impl LiveSpeechContext {
    /// Classify observed live proof evidence without conflating a stored proof
    /// with a rejected one or an absent proof with an unsafe join.
    pub(crate) fn proof_outcome(
        self,
        proof_present: bool,
        identity_matches: bool,
        accepted: bool,
    ) -> LiveProofOutcome {
        if accepted {
            LiveProofOutcome::Accepted
        } else if proof_present {
            if identity_matches {
                LiveProofOutcome::RejectedValidation
            } else {
                LiveProofOutcome::IdentityMismatch
            }
        } else if self.worker_or_timing_failure {
            LiveProofOutcome::WorkerOrTimingFailure
        } else if self.unsafe_join {
            LiveProofOutcome::UnsafeJoin
        } else {
            LiveProofOutcome::Absent
        }
    }

    pub(crate) fn full_pass_kind(
        self,
        outcome: LiveProofOutcome,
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
        } else if self.unsafe_join && outcome != LiveProofOutcome::WorkerOrTimingFailure {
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
    /// Frames after the decoded region already proven reusable (a preserved committed suffix). Zero for ordinary prefix-only remainder work.
    pub reused_suffix_frames: u64,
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
    /// The decoder has actually begun this attempt; preparation time does not expire the estimate.
    Active,
    Decoder { completed: u64, total: u64 },
    Reused,
    /// Local-only numeric proof/join diagnostics for the session log. HUD surfaces ignore it.
    Diagnostics(LiveFinalizationDiagnostics),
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
    last_measurement: Option<Instant>,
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
            last_measurement: None,
        }
    }

    pub fn new_at(pass: SavedSpeechPass, at: Instant) -> Self {
        let mut progress = Self::new(pass);
        progress.last_measurement = Some(at);
        progress
    }

    /// Arm the five-second observation window when the decoder actually starts after preparation.
    pub fn active_at(&mut self, at: Instant) {
        if self.last_measurement.is_none_or(|previous| at > previous) {
            self.last_measurement = Some(at);
        }
    }

    /// Decoder work can be reported in input frames or native slices. Use the share of the actual pass, not an assumed source-frame count.
    pub fn observe(&mut self, completed: u64, total: u64, at: Instant) {
        if total == 0 || completed > total {
            return;
        }
        let fraction = completed as f64 / total as f64;
        if fraction <= self.fraction
            || self.last_sample.is_some_and(|(_, previous)| at < previous)
            || self.last_measurement.is_some_and(|previous| at < previous)
        {
            return;
        }
        self.fraction = fraction;
        self.last_measurement = Some(at);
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

    fn remaining_estimate(&self) -> Option<Duration> {
        if self.fraction == 1.0 {
            return Some(Duration::ZERO);
        }
        self.rate
            .filter(|_| self.input_seconds > 0.0)
            .and_then(|rate| {
                Duration::try_from_secs_f64(
                    self.input_seconds * (1.0 - self.fraction) / rate.audio_per_wall(),
                )
                .ok()
            })
    }

    pub fn estimate_unavailable_at(&self, now: Instant) -> bool {
        self.fraction < 1.0
            && self.remaining_estimate().is_some()
            && self
                .last_measurement
                .is_some_and(|at| estimate_expired(at, now))
    }

    /// The next monotone wake that can change this healthy estimate to unavailable, if a rate-based estimate is pending.
    pub fn stale_at(&self) -> Option<Instant> {
        (self.fraction < 1.0 && self.remaining_estimate().is_some())
            .then_some(self.last_measurement)
            .flatten()
            .and_then(estimate_expiry)
    }

    pub fn projection_at(&self, now: Instant) -> SpeechPassProjection {
        let remaining = if self.estimate_unavailable_at(now) {
            None
        } else {
            self.remaining_estimate()
        };
        SpeechPassProjection {
            kind: self.kind,
            fraction: self.fraction,
            remaining,
        }
    }

    pub fn projection(&self) -> SpeechPassProjection {
        self.projection_at(Instant::now())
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
            reused_suffix_frames: 0,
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
    fn a_stale_suffix_estimate_becomes_unavailable_at_the_boundary_and_a_fresh_observation_restores_it() {
        let start = Instant::now();
        let mut tail = SpeechPassProgress::new_at(
            SavedSpeechPass {
                kind: SpeechPassKind::Remainder,
                frames: 1_000,
                sample_rate: 100,
                measured_audio_per_wall: Some(2.0),
                reused_suffix_frames: 0,
            },
            start,
        );
        assert_eq!(tail.projection_at(start).remaining, Some(Duration::from_secs(5)));
        assert_eq!(
            tail.stale_at(),
            Some(start + crate::finalization::ESTIMATE_STALE_AFTER)
        );
        for age in [0, 1, 4] {
            let at = start + Duration::from_secs(age);
            assert_eq!(
                tail.projection_at(at).remaining,
                Some(Duration::from_secs(5))
            );
        }
        tail.observe(1, 4, start + Duration::from_secs(1));
        assert_eq!(
            tail.projection_at(start + Duration::from_secs(1)).remaining,
            Some(Duration::from_millis(3750))
        );
        assert!(!tail.estimate_unavailable_at(
            start + Duration::from_secs(6) - Duration::from_nanos(1)
        ));
        assert!(!tail.estimate_unavailable_at(start + Duration::from_secs(4)));
        assert!(tail.estimate_unavailable_at(start + Duration::from_secs(6)));
        assert_eq!(tail.projection_at(start + Duration::from_secs(6)).remaining, None);
        assert_eq!(tail.projection_at(start + Duration::from_secs(60)).remaining, None);

        // Fresh advancing work restores the measured estimate immediately.
        let fresh = start + Duration::from_secs(7);
        tail.observe(2, 4, fresh);
        assert!(!tail.estimate_unavailable_at(fresh));
        assert!(tail.projection_at(fresh).remaining.is_some());
        assert_eq!(
            tail.stale_at(),
            Some(fresh + crate::finalization::ESTIMATE_STALE_AFTER)
        );
        assert!(!tail.estimate_unavailable_at(
            fresh + crate::finalization::ESTIMATE_STALE_AFTER - Duration::from_nanos(1)
        ));
        assert!(tail.estimate_unavailable_at(
            fresh + crate::finalization::ESTIMATE_STALE_AFTER
        ));

        // Healthy observations more frequent than the window keep the estimate fresh indefinitely.
        let mut healthy = fresh;
        tail.observe(3, 8, healthy + Duration::from_secs(4));
        healthy += Duration::from_secs(4);
        assert!(!tail.estimate_unavailable_at(healthy));
        tail.observe(5, 8, healthy + Duration::from_secs(4));
        healthy += Duration::from_secs(4);
        assert!(!tail.estimate_unavailable_at(healthy));

        // Duplicate/non-advancing work does not hide an expired estimate.
        let duplicate = healthy + Duration::from_secs(6);
        tail.observe(5, 8, duplicate);
        assert!(tail.estimate_unavailable_at(duplicate));
        tail.observe(0, 0, duplicate);
        assert!(tail.estimate_unavailable_at(duplicate));

        // A new attempt with a fresh origin restores the estimate too.
        let replay = duplicate + Duration::from_secs(1);
        let restored = SpeechPassProgress::new_at(
            SavedSpeechPass {
                kind: SpeechPassKind::RemainderFailed,
                frames: 1_000,
                sample_rate: 100,
                measured_audio_per_wall: None,
                reused_suffix_frames: 0,
            },
            replay,
        );
        assert!(!restored.estimate_unavailable_at(replay));
        assert_eq!(restored.projection_at(replay).remaining, None);
        assert_eq!(restored.stale_at(), None, "no rate-based estimate to expire");

        // Confirmed completion is never stale.
        let finished = healthy + Duration::from_secs(8);
        tail.observe(8, 8, finished);
        assert!(!tail.estimate_unavailable_at(finished + Duration::from_secs(30)));
        assert_eq!(tail.projection_at(finished + Duration::from_secs(30)).remaining, Some(Duration::ZERO));
        assert_eq!(tail.stale_at(), None);
    }

    #[test]
    fn preparing_pass_does_not_expire_until_the_decoder_starts() {
        let start = Instant::now();
        let mut progress = SpeechPassProgress::new(pass(
            SpeechPassKind::UnsafeJoin,
            1_000,
            Some(2.0),
        ));
        let preparing = start + Duration::from_secs(6);
        assert!(!progress.estimate_unavailable_at(preparing));
        assert_eq!(progress.stale_at(), None);
        assert_eq!(progress.projection_at(preparing).fraction, 0.0);
        assert_eq!(
            progress.projection_at(preparing).remaining,
            Some(Duration::from_secs(5))
        );

        progress.active_at(preparing);
        let expired = preparing + crate::finalization::ESTIMATE_STALE_AFTER;
        assert!(!progress.estimate_unavailable_at(
            expired - Duration::from_nanos(1)
        ));
        assert_eq!(progress.stale_at(), Some(expired));
        assert!(progress.estimate_unavailable_at(expired));
        assert_eq!(progress.projection_at(expired).fraction, 0.0);
        assert_eq!(progress.projection_at(expired).remaining, None);
        assert_eq!(progress.stale_at(), Some(expired));
        // Progress after decoder entry refreshes the measurement as before.
        let fresh = expired + Duration::from_secs(1);
        progress.observe(1, 4, fresh);
        assert!(!progress.estimate_unavailable_at(fresh));
        assert_eq!(progress.stale_at(), Some(fresh + crate::finalization::ESTIMATE_STALE_AFTER));
    }

    #[test]
    fn a_full_decode_has_only_the_reason_observed_at_stop() {
        let context = LiveSpeechContext {
            had_live_result: true,
            unsafe_join: true,
            ..Default::default()
        };
        assert_eq!(
            context.full_pass_kind(LiveProofOutcome::UnsafeJoin, false),
            SpeechPassKind::UnsafeJoin
        );
        assert_eq!(
            context.full_pass_kind(LiveProofOutcome::RejectedValidation, false),
            SpeechPassKind::UnsafeJoin,
            "a stored proof rejected after a join conflict must not hide the real join cause"
        );
        assert_eq!(
            context.full_pass_kind(LiveProofOutcome::WorkerOrTimingFailure, false),
            SpeechPassKind::MissingProof
        );
        assert_eq!(
            context.full_pass_kind(LiveProofOutcome::Absent, true),
            SpeechPassKind::RemainderFailed
        );
        assert_eq!(
            LiveSpeechContext {
                requested_full_decode: true,
                ..context
            }
            .full_pass_kind(LiveProofOutcome::Absent, false),
            SpeechPassKind::Requested,
        );
        assert_eq!(
            LiveSpeechContext {
                requested_full_decode: true,
                ..Default::default()
            }
            .full_pass_kind(LiveProofOutcome::Absent, false),
            SpeechPassKind::Initial { requested: true },
        );
        assert_eq!(
            LiveSpeechContext::default().full_pass_kind(LiveProofOutcome::Absent, false),
            SpeechPassKind::Initial { requested: false }
        );
        assert_eq!(
            LiveSpeechContext {
                unsafe_join: true,
                ..Default::default()
            }
            .full_pass_kind(LiveProofOutcome::UnsafeJoin, false),
            SpeechPassKind::Initial { requested: false }
        );
    }

    #[test]
    fn proof_outcome_distinguishes_absence_identity_rejection_worker_and_unsafe_join() {
        let live = LiveSpeechContext {
            had_live_result: true,
            ..Default::default()
        };
        assert_eq!(
            live.proof_outcome(false, false, false),
            LiveProofOutcome::Absent
        );
        assert_eq!(
            live.proof_outcome(true, false, false),
            LiveProofOutcome::IdentityMismatch
        );
        assert_eq!(
            live.proof_outcome(true, true, false),
            LiveProofOutcome::RejectedValidation
        );
        assert_eq!(
            live.proof_outcome(true, true, true),
            LiveProofOutcome::Accepted
        );
        let timed_failure = LiveSpeechContext {
            had_live_result: true,
            worker_or_timing_failure: true,
            unsafe_join: true,
            ..Default::default()
        };
        assert_eq!(
            timed_failure.proof_outcome(false, false, false),
            LiveProofOutcome::WorkerOrTimingFailure,
            "a timed-worker failure is not reported as a join conflict even if an earlier join was unsafe"
        );
        let unsafe_join = LiveSpeechContext {
            had_live_result: true,
            unsafe_join: true,
            ..Default::default()
        };
        assert_eq!(
            unsafe_join.proof_outcome(false, false, false),
            LiveProofOutcome::UnsafeJoin
        );
        assert_eq!(
            unsafe_join.proof_outcome(true, true, false),
            LiveProofOutcome::RejectedValidation
        );
    }
}
