//! Work-weighted projection of how long a take still needs before it is fully finalized.
//!
//! Live recognition and live speaker labeling overlap, so their remaining wall time is the
//! slower of the two, not a sum. Final passes run after Stop and add serially. The projection
//! deliberately uses wall-time weights rather than raw audio seconds: a speaker stage that
//! processes one audio second per wall second is a hundred times more expensive than a speech
//! stage that processes ten, and the bar must reflect that before the final pass starts.
//!
//! Throughput is learned per stage with a bounded exponential moving average. A conservative
//! seed keeps the first estimate honest, and a sample is clamped relative to the current rate
//! so one unusually fast or slow window cannot dominate the estimate.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

/// A frozen estimate becomes unavailable after this monotone wall-clock interval without a usable, advancing decoder observation.
pub const ESTIMATE_STALE_AFTER: Duration = Duration::from_secs(5);

/// Single monotone expiry rule shared by every decoder estimate surface. The boundary is inclusive; an earlier or equal observation clock is fresh.
pub fn estimate_expired(observed: Instant, now: Instant) -> bool {
    now.saturating_duration_since(observed) >= ESTIMATE_STALE_AFTER
}

/// The one-shot monotone deadline at which an observation becomes stale.
pub fn estimate_expiry(observed: Instant) -> Option<Instant> {
    observed.checked_add(ESTIMATE_STALE_AFTER)
}

#[path = "finalization/speech_pass.rs"]
mod speech_pass;
pub use speech_pass::{
    LiveFinalizationDiagnostics, LiveJoinDiagnostics, LiveProofOutcome, LiveSpeechContext,
    ProofDiagnostics, ProofRejection, SavedSpeechPass, SpeechPassEvent, SpeechPassKind,
    SpeechPassProgress, SpeechPassProjection, SpeechPassUpdate,
};

/// Conservative speech throughput until a real window is measured (audio seconds per wall second).
pub const ASR_AUDIO_PER_WALL_SEED: f64 = 1.0;
/// Conservative speaker throughput until a real window is measured. The recorded Meeting
/// baseline was about 0.75 audio/wall, so 0.5 leaves room for slower machines and contention.
pub const SPEAKER_AUDIO_PER_WALL_SEED: f64 = 0.5;

/// A new sample moves the estimate by this share. Higher values react faster to a genuinely
/// slower stage, at the cost of more visible ETA movement.
const EMA_WEIGHT: f64 = 0.35;
/// A sample may not move the estimate by more than this factor in one update. A stalled window
/// still slows the estimate, but one outlier cannot redefine it.
const OUTLIER_FACTOR: f64 = 4.0;
const MIN_AUDIO_PER_WALL: f64 = 0.02;
const MAX_AUDIO_PER_WALL: f64 = 100.0;

/// One throughput estimate, in audio seconds processed per wall second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateEstimate {
    audio_per_wall: f64,
}

impl RateEstimate {
    pub fn new(seed: f64) -> Self {
        Self {
            audio_per_wall: finite_positive(seed).clamp(MIN_AUDIO_PER_WALL, MAX_AUDIO_PER_WALL),
        }
    }

    pub fn audio_per_wall(self) -> f64 {
        self.audio_per_wall
    }

    /// Update from one measured window. `audio` is the duration of input the stage consumed and
    /// `elapsed` is the wall time spent on that window, excluding idle waiting.
    pub fn observe(&mut self, audio: Duration, elapsed: Duration) {
        if audio.is_zero() || elapsed.is_zero() {
            return;
        }
        let sample = audio.as_secs_f64() / elapsed.as_secs_f64();
        self.observe_rate(sample);
    }

    pub fn observe_frames(&mut self, frames: u64, sample_rate: u32, elapsed: Duration) {
        if frames == 0 || sample_rate == 0 {
            return;
        }
        self.observe(
            Duration::from_secs_f64(frames as f64 / f64::from(sample_rate)),
            elapsed,
        );
    }

    fn observe_rate(&mut self, sample: f64) {
        if !sample.is_finite() || sample <= 0.0 {
            return;
        }
        let lower = (self.audio_per_wall / OUTLIER_FACTOR).max(MIN_AUDIO_PER_WALL);
        let upper = (self.audio_per_wall * OUTLIER_FACTOR).min(MAX_AUDIO_PER_WALL);
        let bounded = sample.clamp(lower, upper);
        self.audio_per_wall = self.audio_per_wall * (1.0 - EMA_WEIGHT) + bounded * EMA_WEIGHT;
    }
}

/// How much audio a stage has to process and how far it has got.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StagePlan {
    pub total: Duration,
    pub completed: Duration,
    pub rate: f64,
}

impl StagePlan {
    pub fn new(total: Duration, completed: Duration, rate: f64) -> Self {
        let total = total.as_secs_f64().max(0.0);
        Self {
            total: Duration::from_secs_f64(total),
            completed: Duration::from_secs_f64(completed.as_secs_f64().clamp(0.0, total)),
            rate: RateEstimate::new(rate).audio_per_wall(),
        }
    }

    pub fn from_seconds(total: f64, completed: f64, rate: f64) -> Self {
        Self::new(
            Duration::from_secs_f64(finite_non_negative(total)),
            Duration::from_secs_f64(finite_non_negative(completed)),
            rate,
        )
    }

    pub fn from_frames(total: u64, completed: u64, sample_rate: u32, rate: f64) -> Self {
        if sample_rate == 0 {
            return Self::from_seconds(0.0, 0.0, rate);
        }
        let seconds = |frames: u64| frames as f64 / f64::from(sample_rate);
        Self::from_seconds(seconds(total), seconds(completed.min(total)), rate)
    }

    pub fn enabled(&self) -> bool {
        !self.total.is_zero()
    }
}

/// The stages that will run before this take is complete. A missing stage is a stage that will
/// not run, which is how disabled final passes are excluded from both the work weight and the ETA.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishingPlan {
    pub sample_rate: u32,
    pub live_asr: StagePlan,
    pub live_speakers: Option<StagePlan>,
    pub final_asr: Option<StagePlan>,
    pub final_speakers: Option<StagePlan>,
}

impl FinishingPlan {
    pub fn new(sample_rate: u32, live_asr: StagePlan) -> Self {
        Self {
            sample_rate,
            live_asr,
            live_speakers: None,
            final_asr: None,
            final_speakers: None,
        }
    }

    pub fn with_live_speakers(mut self, stage: Option<StagePlan>) -> Self {
        self.live_speakers = stage;
        self
    }

    pub fn with_final_asr(mut self, stage: Option<StagePlan>) -> Self {
        self.final_asr = stage;
        self
    }

    pub fn with_final_speakers(mut self, stage: Option<StagePlan>) -> Self {
        self.final_speakers = stage;
        self
    }
}

/// The value both surfaces render. `fraction` is already clamped and monotone within the take.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FinishingProjection {
    pub fraction: f64,
    pub remaining: Duration,
}

#[derive(Clone, Debug)]
struct Stage {
    total: f64,
    completed: f64,
    rate: RateEstimate,
}

impl Stage {
    fn from_plan(plan: StagePlan) -> Self {
        Self {
            total: plan.total.as_secs_f64().max(0.0),
            completed: plan
                .completed
                .as_secs_f64()
                .clamp(0.0, plan.total.as_secs_f64().max(0.0)),
            rate: RateEstimate::new(plan.rate),
        }
    }

    fn enabled(&self) -> bool {
        self.total > 0.0
    }

    fn remaining_audio(&self) -> f64 {
        (self.total - self.completed).max(0.0)
    }

    fn remaining_wall(&self) -> f64 {
        self.remaining_audio() / self.rate.audio_per_wall()
    }

    fn total_wall(&self) -> f64 {
        self.total / self.rate.audio_per_wall()
    }

    fn observe(&mut self, completed: f64) {
        self.completed = completed.clamp(0.0, self.total);
    }

    fn finish(&mut self) {
        self.completed = self.total;
    }
}

/// Mutable tracker. Observations are cheap and lock-free; the UI can update it from progress
/// events without waiting for inference or for the journal writer.
#[derive(Clone, Debug)]
pub struct FinishingProgress {
    sample_rate: u32,
    live_asr: Stage,
    live_speakers: Option<Stage>,
    final_asr: Option<Stage>,
    final_speakers: Option<Stage>,
    last_final_asr: Option<(f64, Instant)>,
    last_final_speakers: Option<(f64, Instant)>,
    last_measurement: Option<Instant>,
    last_live_speaker_measurement: Option<Instant>,
    last_final_speaker_measurement: Option<Instant>,
    last_fraction: Cell<f64>,
}

impl FinishingProgress {
    pub fn new(plan: FinishingPlan) -> Self {
        let sample_rate = plan.sample_rate;
        Self {
            sample_rate,
            live_asr: Stage::from_plan(plan.live_asr),
            live_speakers: plan
                .live_speakers
                .filter(StagePlan::enabled)
                .map(Stage::from_plan),
            final_asr: plan
                .final_asr
                .filter(StagePlan::enabled)
                .map(Stage::from_plan),
            final_speakers: plan
                .final_speakers
                .filter(StagePlan::enabled)
                .map(Stage::from_plan),
            last_final_asr: None,
            last_final_speakers: None,
            last_measurement: None,
            last_live_speaker_measurement: None,
            last_final_speaker_measurement: None,
            last_fraction: Cell::new(0.0),
        }
    }

    pub fn new_at(plan: FinishingPlan, at: Instant) -> Self {
        let mut progress = Self::new(plan);
        let at = at.min(Instant::now());
        progress.last_measurement = Some(at);
        if progress.live_speakers.as_ref().is_some_and(|stage| stage.remaining_audio() > 0.0) {
            progress.last_live_speaker_measurement = Some(at);
        }
        if progress.final_speakers.as_ref().is_some_and(|stage| stage.remaining_audio() > 0.0) {
            progress.last_final_speaker_measurement = Some(at);
        }
        progress
    }

    /// True when at least one stage has work. An empty plan is a take that needs no estimate.
    pub fn is_empty(&self) -> bool {
        !self.live_asr.enabled()
            && self
                .live_speakers
                .as_ref()
                .is_none_or(|stage| !stage.enabled())
            && self.final_asr.as_ref().is_none_or(|stage| !stage.enabled())
            && self
                .final_speakers
                .as_ref()
                .is_none_or(|stage| !stage.enabled())
    }

    pub fn observe_live_asr(&mut self, completed: Duration) {
        self.live_asr.observe(completed.as_secs_f64());
    }

    /// Saved-audio drain counts only live-stage coverage. It must not advance or complete the final ASR tail.
    pub fn observe_live_drain(&mut self, completed_frames: u64, total_frames: u64, at: Instant) {
        if total_frames == 0 || completed_frames == 0 || completed_frames > total_frames || self.sample_rate == 0 {
            return;
        }
        let before = self.live_asr.completed;
        self.live_asr.observe(frames_to_seconds(completed_frames, self.sample_rate));
        if self.live_asr.completed > before {
            self.last_measurement = Some(at);
            self.refresh_final_speaker_if_ready(at);
        }
    }

    pub fn measure_live_asr(&mut self, audio: Duration, elapsed: Duration) {
        self.live_asr.rate.observe(audio, elapsed);
    }

    pub fn observe_live_speakers(&mut self, completed: Duration) {
        if let Some(stage) = &mut self.live_speakers {
            stage.observe(stage.completed.max(completed.as_secs_f64()));
        }
    }

    /// True when the frozen plan reserved a live or final speaker stage.
    pub fn has_live_speakers(&self) -> bool {
        self.live_speakers.is_some()
    }

    pub fn has_final_speakers(&self) -> bool {
        self.final_speakers.is_some()
    }

    /// A new speaker stage starts a fresh monotone observation window without changing its
    /// reserved total or rate.
    pub fn start_speakers(&mut self, at: Instant) {
        if self.live_speakers_pending() {
            self.refresh_live_speaker_measurement(at);
        }
        if self.final_speakers_pending() {
            self.refresh_final_speaker_measurement(at);
        }
    }

    /// Advance live speaker coverage from the follower's 16 kHz frame clock without letting
    /// repeated non-advancing samples rewrite the stage or the stale clock.
    pub fn observe_live_speakers_at(&mut self, completed_frames: u64, at: Instant) {
        let advanced = self.live_speakers.as_mut().is_some_and(|stage| {
            let before = stage.completed;
            stage.observe(stage.completed.max(frames_to_seconds(completed_frames, 16_000)));
            stage.completed > before
        });
        if advanced {
            self.refresh_live_speaker_measurement(at);
            self.refresh_final_speaker_if_ready(at);
        }
    }

    /// Apply the live worker's current throughput snapshot. The snapshot already carries the
    /// live worker's bounded EMA, so adopting it immediately reflects a slower stage instead of
    /// keeping the rate captured at Stop. A changed count or rate refreshes the stale clock;
    /// repeated identical snapshots do not.
    pub fn observe_live_speaker_snapshot(
        &mut self,
        completed_frames: u64,
        audio_per_wall: f64,
        at: Instant,
    ) {
        let changed = self.live_speakers.as_mut().is_some_and(|stage| {
            let before = stage.completed;
            stage.observe(stage.completed.max(frames_to_seconds(completed_frames, 16_000)));
            let mut changed = stage.completed > before;
            if audio_per_wall.is_finite() && audio_per_wall > 0.0 {
                let normalized = RateEstimate::new(audio_per_wall).audio_per_wall();
                if stage.rate.audio_per_wall().to_bits() != normalized.to_bits() {
                    stage.rate = RateEstimate::new(audio_per_wall);
                    changed = true;
                }
            }
            changed
        });
        if changed {
            self.refresh_live_speaker_measurement(at);
            self.refresh_final_speaker_if_ready(at);
        }
    }

    /// Once the same live speaker stream is the only stage left, expose its own measurements rather than the earlier whole-take plan.
    pub fn live_speaker_projection(&self) -> Option<FinishingProjection> {
        let stage = self.live_speakers.as_ref()?;
        Some(FinishingProjection {
            fraction: stage.completed / stage.total,
            remaining: Duration::from_secs_f64(stage.remaining_wall()),
        })
    }

    pub fn measure_live_speakers(&mut self, audio: Duration, elapsed: Duration) {
        if let Some(stage) = &mut self.live_speakers {
            stage.rate.observe(audio, elapsed);
        }
    }

    /// A full final decode replaces the planned tail with the actual pass span and a fresh
    /// measurement origin. The current stage rate is kept, or the live rate is adopted when no
    /// final stage existed. A new work span restarts the visible bar rather than retaining 100%.
    pub fn replace_final_asr(&mut self, total_frames: u64, at: Instant) {
        self.replace_final_asr_with_rate(total_frames, at, None);
    }

    /// As [`Self::replace_final_asr`], optionally adopting a measured decoder rate from the new pass.
    pub fn replace_final_asr_with_rate(
        &mut self,
        total_frames: u64,
        at: Instant,
        rate: Option<f64>,
    ) {
        if total_frames == 0 || self.sample_rate == 0 {
            return;
        }
        let total = frames_to_seconds(total_frames, self.sample_rate);
        if !(total > 0.0) {
            return;
        }
        let rate = rate
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(RateEstimate::new)
            .or_else(|| self.final_asr.as_ref().map(|stage| stage.rate))
            .unwrap_or(self.live_asr.rate);
        self.final_asr = Some(Stage {
            total,
            completed: 0.0,
            rate,
        });
        self.last_final_asr = None;
        self.last_fraction.set(0.0);
        self.last_measurement = Some(at);
    }

    /// Reset the completed share of the final pass. A nonzero frame count explicitly replaces
    /// the total (or creates the stage); zero preserves the current total for a same-total reset.
    pub fn reset_final_asr(&mut self, total_frames: u64) {
        if total_frames > 0 {
            if self.sample_rate == 0 {
                return;
            }
            let total = frames_to_seconds(total_frames, self.sample_rate);
            if !(total > 0.0) {
                return;
            }
            if let Some(stage) = &mut self.final_asr {
                stage.total = total;
            } else {
                self.final_asr = Some(Stage {
                    total,
                    completed: 0.0,
                    rate: self.live_asr.rate,
                });
            }
        }
        if let Some(stage) = &mut self.final_asr {
            stage.completed = 0.0;
            self.last_fraction.set(0.0);
        }
        self.last_final_asr = None;
    }

    pub fn reset_final_asr_at(&mut self, total_frames: u64, at: Instant) {
        self.reset_final_asr(total_frames);
        self.last_measurement = Some(at);
    }

    /// Observe ratio-based decoder progress (for example native worker slices). The stage's
    /// planned audio duration remains invariant; rate is derived from the fraction delta.
    pub fn observe_final_asr_fraction(&mut self, completed: u64, total: u64, at: Instant) {
        if total == 0 || completed > total {
            return;
        }
        self.observe_final_asr_share(completed as f64 / total as f64, at);
    }

    /// Observe audio-frame progress at the plan's sample rate. The stage duration stays invariant.
    pub fn observe_final_asr_frames(&mut self, completed_frames: u64, total_frames: u64, at: Instant) {
        if total_frames == 0 || completed_frames > total_frames {
            return;
        }
        self.observe_final_asr_share(completed_frames as f64 / total_frames as f64, at);
    }

    /// Backwards-compatible frame-based observation used by existing measured integration callers.
    pub fn observe_final_asr(&mut self, completed_frames: u64, total_frames: u64, at: Instant) {
        self.observe_final_asr_frames(completed_frames, total_frames, at);
    }

    fn observe_final_asr_share(&mut self, fraction: f64, at: Instant) {
        let Some(stage) = &mut self.final_asr else {
            return;
        };
        if !fraction.is_finite() || fraction <= 0.0 || fraction > 1.0 {
            return;
        }
        if let Some((previous, _)) = self.last_final_asr
            && fraction <= previous
        {
            return;
        }
        if let Some((previous, started)) = self.last_final_asr
            && let Some(elapsed) = at.checked_duration_since(started)
            && !elapsed.is_zero()
        {
            stage.rate.observe(
                Duration::from_secs_f64(stage.total * (fraction - previous)),
                elapsed,
            );
        }
        let before = stage.completed;
        self.last_final_asr = Some((fraction, at));
        stage.observe(stage.total * fraction);
        let completed = stage.completed >= stage.total;
        if stage.completed > before && fraction > 0.0 {
            self.last_measurement = Some(at);
        }
        if completed {
            self.refresh_final_speaker_if_ready(at);
        }
    }

    pub fn finish_final_asr(&mut self) {
        if let Some(stage) = &mut self.final_asr {
            stage.finish();
        }
    }

    pub fn finish_final_asr_at(&mut self, at: Instant) {
        self.finish_final_asr();
        self.refresh_final_speaker_if_ready(at);
    }

    pub fn observe_final_speakers(
        &mut self,
        completed_frames: u64,
        total_frames: u64,
        at: Instant,
    ) {
        let Some(stage) = &mut self.final_speakers else {
            return;
        };
        if total_frames == 0 || completed_frames == 0 || completed_frames > total_frames {
            return;
        }
        let fraction = completed_frames as f64 / total_frames as f64;
        if let Some((previous, previous_at)) = self.last_final_speakers
            && (fraction <= previous || at < previous_at)
        {
            return;
        }
        if let Some((previous, started)) = self.last_final_speakers
            && let Some(elapsed) = at.checked_duration_since(started)
            && !elapsed.is_zero()
        {
            stage.rate.observe(
                Duration::from_secs_f64(stage.total * (fraction - previous)),
                elapsed,
            );
        }
        self.last_final_speakers = Some((fraction, at));
        stage.observe(stage.total * fraction);
        self.refresh_final_speaker_measurement(at);
    }

    pub fn finish_final_speakers(&mut self) {
        if let Some(stage) = &mut self.final_speakers {
            stage.finish();
        }
    }

    /// Enter the speaker worker's final flush phase. The speaker stage is complete for progress
    /// display, so surfaces show Finishing without an ETA while the backend drains its tail.
    /// Completing the live speaker stage can make a pending final speaker stage ready; arm its
    /// stale clock from the finishing observation timestamp rather than an earlier plan origin.
    pub fn finish_live_speakers(&mut self, at: Instant) {
        if let Some(stage) = &mut self.live_speakers {
            stage.finish();
        }
        self.refresh_final_speaker_if_ready(at);
    }

    /// Called when the live worker has ended, so a small scheduling remainder does not keep the
    /// bar below 100 percent after everything else has been published.
    pub fn finish_live(&mut self) {
        self.live_asr.finish();
        if let Some(stage) = &mut self.live_speakers {
            stage.finish();
        }
    }

    pub fn finish(&mut self) {
        self.finish_live();
        self.finish_final_asr();
        self.finish_final_speakers();
    }

    fn decoder_pending(&self) -> bool {
        match &self.final_asr {
            Some(stage) => stage.remaining_audio() > 0.0,
            None => self.live_asr.remaining_audio() > 0.0,
        }
    }

    fn live_speakers_pending(&self) -> bool {
        self.live_speakers
            .as_ref()
            .is_some_and(|stage| stage.remaining_audio() > 0.0)
    }

    fn final_speakers_pending(&self) -> bool {
        self.final_speakers
            .as_ref()
            .is_some_and(|stage| stage.remaining_audio() > 0.0)
    }

    fn final_speakers_ready(&self) -> bool {
        self.final_speakers_pending() && !self.decoder_pending() && !self.live_speakers_pending()
    }

    fn refresh_live_speaker_measurement(&mut self, at: Instant) {
        if self
            .last_live_speaker_measurement
            .is_none_or(|previous| at >= previous)
        {
            self.last_live_speaker_measurement = Some(at);
        }
    }

    fn refresh_final_speaker_measurement(&mut self, at: Instant) {
        if self
            .last_final_speaker_measurement
            .is_none_or(|previous| at >= previous)
        {
            self.last_final_speaker_measurement = Some(at);
        }
    }

    fn refresh_final_speaker_if_ready(&mut self, at: Instant) {
        if self.final_speakers_ready() {
            self.refresh_final_speaker_measurement(at);
        }
    }

    pub fn estimate_unavailable_at(&self, now: Instant) -> bool {
        let expired = |observed: Option<Instant>| {
            observed.is_some_and(|at| estimate_expired(at, now))
        };
        (self.decoder_pending() && expired(self.last_measurement))
            || (self.live_speakers_pending() && expired(self.last_live_speaker_measurement))
            || (self.final_speakers_ready() && expired(self.last_final_speaker_measurement))
    }

    /// The next monotone wake that can change this healthy estimate to unavailable, if any staged rate estimate is pending.
    pub fn stale_at(&self) -> Option<Instant> {
        let mut deadline: Option<Instant> = None;
        let mut include = |observed: Option<Instant>| {
            if let Some(expiry) = observed.and_then(estimate_expiry) {
                deadline = Some(deadline.map_or(expiry, |current| current.min(expiry)));
            }
        };
        if self.decoder_pending() {
            include(self.last_measurement);
        }
        if self.live_speakers_pending() {
            include(self.last_live_speaker_measurement);
        }
        if self.final_speakers_ready() {
            include(self.last_final_speaker_measurement);
        }
        deadline
    }

    pub fn remaining_at(&self, now: Instant) -> Option<Duration> {
        (!self.is_empty() && !self.estimate_unavailable_at(now))
            .then(|| self.projection().remaining)
    }

    /// Current projection. A non-empty tracker keeps its visible fraction monotone until a stage
    /// replacement or reset starts new work; an empty/zero-total plan has no estimate.
    pub fn projection(&self) -> FinishingProjection {
        if self.is_empty() {
            return FinishingProjection {
                fraction: 0.0,
                remaining: Duration::ZERO,
            };
        }
        let live_remaining = self.live_asr.remaining_wall().max(
            self.live_speakers
                .as_ref()
                .map_or(0.0, Stage::remaining_wall),
        );
        let live_total = self
            .live_asr
            .total_wall()
            .max(self.live_speakers.as_ref().map_or(0.0, Stage::total_wall));
        let final_asr_remaining = self.final_asr.as_ref().map_or(0.0, Stage::remaining_wall);
        let final_asr_total = self.final_asr.as_ref().map_or(0.0, Stage::total_wall);
        let final_speakers_remaining = self
            .final_speakers
            .as_ref()
            .map_or(0.0, Stage::remaining_wall);
        let final_speakers_total = self.final_speakers.as_ref().map_or(0.0, Stage::total_wall);

        let total = live_total + final_asr_total + final_speakers_total;
        let remaining = live_remaining + final_asr_remaining + final_speakers_remaining;
        let raw = if total <= 0.0 {
            1.0
        } else {
            (1.0 - remaining / total).clamp(0.0, 1.0)
        };
        let fraction = raw.max(self.last_fraction.get()).clamp(0.0, 1.0);
        self.last_fraction.set(fraction);
        FinishingProjection {
            fraction,
            remaining: Duration::from_secs_f64(finite_non_negative(remaining)),
        }
    }
}

fn frames_to_seconds(frames: u64, sample_rate: u32) -> f64 {
    if sample_rate == 0 {
        0.0
    } else {
        frames as f64 / f64::from(sample_rate)
    }
}

fn finite_positive(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        ASR_AUDIO_PER_WALL_SEED
    }
}

fn finite_non_negative(value: f64) -> f64 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(value: f64) -> Duration {
        Duration::from_secs_f64(value)
    }

    fn plan(
        live_asr: StagePlan,
        live_speakers: Option<StagePlan>,
        final_asr: Option<StagePlan>,
        final_speakers: Option<StagePlan>,
    ) -> FinishingPlan {
        FinishingPlan::new(16_000, live_asr)
            .with_live_speakers(live_speakers)
            .with_final_asr(final_asr)
            .with_final_speakers(final_speakers)
    }

    #[test]
    fn ema_clamps_an_outlier_and_recovers_toward_the_measured_rate() {
        let mut rate = RateEstimate::new(1.0);
        // One ten-times window may not turn a one-times seed into a ten-times estimate.
        rate.observe(seconds(10.0), seconds(1.0));
        assert!(rate.audio_per_wall() > 1.0);
        assert!(rate.audio_per_wall() < 4.0);
        // Ordinary windows pull the estimate back toward the real throughput.
        for _ in 0..12 {
            rate.observe(seconds(1.0), seconds(1.0));
        }
        assert!((0.8..1.2).contains(&rate.audio_per_wall()), "{rate:?}");
    }

    #[test]
    fn a_stalled_window_slows_the_estimate_without_zeroing_it() {
        let mut rate = RateEstimate::new(1.0);
        rate.observe(seconds(1.0), seconds(100.0));
        assert!(rate.audio_per_wall() >= 0.25, "{rate:?}");
        assert!(rate.audio_per_wall() < 1.0, "{rate:?}");
    }

    #[test]
    fn overlap_uses_the_slower_live_stage_not_the_sum() {
        let progress = FinishingProgress::new(plan(
            StagePlan::from_seconds(60.0, 60.0, 6.0),
            Some(StagePlan::from_seconds(60.0, 30.0, 1.0)),
            None,
            None,
        ));
        let projection = progress.projection();
        assert_eq!(projection.remaining, seconds(30.0));
        assert!((projection.fraction - 0.5).abs() < 0.001, "{projection:?}");
    }

    #[test]
    fn final_passes_add_serially_and_only_when_present() {
        let without_finals = plan(
            StagePlan::from_seconds(60.0, 60.0, 6.0),
            Some(StagePlan::from_seconds(60.0, 60.0, 1.0)),
            None,
            None,
        );
        assert_eq!(
            FinishingProgress::new(without_finals)
                .projection()
                .remaining,
            Duration::ZERO
        );

        let with_finals = plan(
            StagePlan::from_seconds(60.0, 60.0, 6.0),
            Some(StagePlan::from_seconds(60.0, 60.0, 1.0)),
            Some(StagePlan::from_seconds(10.0, 0.0, 2.0)),
            Some(StagePlan::from_seconds(20.0, 0.0, 1.0)),
        );
        assert_eq!(
            FinishingProgress::new(with_finals).projection().remaining,
            seconds(25.0)
        );
    }

    #[test]
    fn the_expiry_boundary_is_inclusive_and_one_nanosecond_earlier_stays_fresh() {
        let start = Instant::now();
        assert!(!estimate_expired(start, start));
        assert!(!estimate_expired(
            start,
            start + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)
        ));
        assert!(estimate_expired(start, start + ESTIMATE_STALE_AFTER));
        assert_eq!(
            estimate_expiry(start),
            Some(start + ESTIMATE_STALE_AFTER)
        );
        // A backwards/earlier clock never invents expiry.
        assert!(!estimate_expired(start, start - Duration::from_secs(1)));
    }

    #[test]
    fn a_stale_decoder_estimate_becomes_unavailable_and_a_fresh_observation_restores_it() {
        let start = Instant::now();
        let mut progress = FinishingProgress::new_at(
            plan(
                StagePlan::from_seconds(10.0, 10.0, 1.0),
                None,
                Some(StagePlan::from_seconds(10.0, 0.0, 2.0)),
                None,
            ),
            start,
        );
        assert_eq!(progress.remaining_at(start), Some(seconds(5.0)));
        assert_eq!(
            progress.stale_at(),
            Some(start + ESTIMATE_STALE_AFTER)
        );
        for age in [Duration::ZERO, Duration::from_secs(1), Duration::from_secs(4)] {
            let at = start + age;
            assert!(!progress.estimate_unavailable_at(at));
            assert_eq!(progress.remaining_at(at), Some(seconds(5.0)));
        }
        assert!(!progress.estimate_unavailable_at(
            start + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)
        ));
        assert!(progress.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER));
        assert_eq!(progress.remaining_at(start + ESTIMATE_STALE_AFTER), None);

        let fresh = start + Duration::from_secs(7);
        progress.observe_final_asr(32_000, 160_000, fresh);
        assert!(!progress.estimate_unavailable_at(fresh));
        assert!(progress.remaining_at(fresh).is_some());
        assert_eq!(
            progress.stale_at(),
            Some(fresh + ESTIMATE_STALE_AFTER)
        );
        // A long healthy stream of observations keeps the estimate fresh indefinitely.
        let mut observed = fresh;
        progress.observe_final_asr(64_000, 160_000, observed + Duration::from_secs(4));
        observed += Duration::from_secs(4);
        assert!(!progress.estimate_unavailable_at(observed));
        progress.observe_final_asr(96_000, 160_000, observed + Duration::from_secs(4));
        observed += Duration::from_secs(4);
        assert!(!progress.estimate_unavailable_at(observed));
        assert!(!progress.estimate_unavailable_at(
            observed + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)
        ));
        assert!(progress.estimate_unavailable_at(observed + ESTIMATE_STALE_AFTER));

        let fresh = observed + Duration::from_secs(6);
        progress.observe_final_asr(128_000, 160_000, fresh);
        assert!(!progress.estimate_unavailable_at(fresh));
        assert!(progress.remaining_at(fresh).is_some());
        assert!(!progress.estimate_unavailable_at(
            fresh + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)
        ));
        assert!(progress.estimate_unavailable_at(fresh + ESTIMATE_STALE_AFTER));

        // A non-advancing observation and an incomplete/non-positional report do not refresh an expired estimate.
        let duplicate = fresh + ESTIMATE_STALE_AFTER + Duration::from_secs(1);
        progress.observe_final_asr(128_000, 160_000, duplicate);
        assert!(progress.estimate_unavailable_at(duplicate));
        progress.observe_final_asr(0, 0, duplicate);
        assert!(progress.estimate_unavailable_at(duplicate));

        // A reset starts a fresh measurement origin and immediately restores the estimate.
        let reset = duplicate + Duration::from_secs(1);
        progress.reset_final_asr_at(160_000, reset);
        assert!(!progress.estimate_unavailable_at(reset));
        assert!(progress.remaining_at(reset).is_some());
        assert_eq!(progress.stale_at(), Some(reset + ESTIMATE_STALE_AFTER));
        // Confirmed completion is never unavailable even long after the last observation.
        progress.finish_final_asr();
        assert!(!progress.estimate_unavailable_at(reset + Duration::from_secs(300)));
        assert_eq!(progress.stale_at(), None);
    }

    #[test]
    fn a_completed_plan_is_never_stale_and_a_pending_speaker_plan_expires() {
        let start = Instant::now();
        let complete = FinishingProgress::new_at(
            plan(
                StagePlan::from_seconds(10.0, 10.0, 1.0),
                None,
                Some(StagePlan::from_seconds(10.0, 10.0, 2.0)),
                None,
            ),
            start,
        );
        assert!(!complete.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER * 10));
        let speaker_only = FinishingProgress::new_at(
            plan(
                StagePlan::from_seconds(10.0, 10.0, 1.0),
                None,
                None,
                Some(StagePlan::from_seconds(10.0, 0.0, 1.0)),
            ),
            start,
        );
        assert!(!speaker_only.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)));
        assert!(speaker_only.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER));
        assert!((speaker_only.projection().fraction - 0.5).abs() < 0.001);
    }

    #[test]
    fn final_speaker_progress_preserves_the_planned_stage_and_refines_its_rate() {
        let start = Instant::now();
        let mut progress = FinishingProgress::new_at(
            plan(
                StagePlan::from_seconds(10.0, 10.0, 2.0),
                None,
                None,
                Some(StagePlan::from_seconds(20.0, 0.0, 1.0)),
            ),
            start,
        );
        // The completed speech weight stays in the plan and the reserved 20 s speaker stage
        // already owns the remaining-time estimate before any speaker sample arrives.
        assert_eq!(progress.projection().remaining, seconds(20.0));
        assert!((progress.projection().fraction - 0.2).abs() < 0.001);
        // A first sample advances the completed share without discarding the planned total or rate.
        progress.observe_final_speakers(10 * 16_000, 20 * 16_000, start + seconds(2.0));
        assert_eq!(progress.projection().remaining, seconds(10.0));
        assert!((progress.projection().fraction - 0.6).abs() < 0.001);
        // A differing observed total is a share of the reserved stage, never a replacement total.
        progress.observe_final_speakers(30 * 16_000, 40 * 16_000, start + seconds(4.0));
        assert!(progress.projection().fraction > 0.6);
        assert!(progress.projection().remaining < seconds(10.0));
        progress.observe_final_speakers(20 * 16_000, 20 * 16_000, start + seconds(6.0));
        assert_eq!(progress.projection().remaining, Duration::ZERO);
        assert_eq!(progress.projection().fraction, 1.0);
    }

    #[test]
    fn a_live_speaker_snapshot_replaces_the_captured_rate_even_when_slower() {
        let start = Instant::now();
        let mut progress = FinishingProgress::new(plan(
            StagePlan::from_seconds(20.0, 20.0, 4.0),
            Some(StagePlan::from_seconds(20.0, 5.0, 2.0)),
            None,
            None,
        ));
        assert_eq!(progress.live_speaker_projection().unwrap().remaining, seconds(7.5));
        progress.observe_live_speaker_snapshot(80_000, 1.0, start);
        let projection = progress.live_speaker_projection().unwrap();
        assert_eq!(projection.remaining, seconds(15.0));
        assert_eq!(projection.fraction, 0.25);
        assert_eq!(progress.projection().remaining, seconds(15.0));
    }

    #[test]
    fn speaker_only_plan_expires_at_five_seconds_keeping_fill_and_restores_on_fresh_progress() {
        let start = Instant::now();
        let mut progress = FinishingProgress::new_at(
            plan(
                StagePlan::from_seconds(10.0, 10.0, 2.0),
                None,
                None,
                Some(StagePlan::from_seconds(20.0, 0.0, 1.0)),
            ),
            start,
        );
        assert_eq!(progress.remaining_at(start), Some(seconds(20.0)));
        assert_eq!(progress.stale_at(), Some(start + ESTIMATE_STALE_AFTER));
        let fill = progress.projection().fraction;
        for age in [
            Duration::ZERO,
            Duration::from_secs(4),
            ESTIMATE_STALE_AFTER - Duration::from_nanos(1),
        ] {
            let at = start + age;
            assert!(!progress.estimate_unavailable_at(at));
            assert_eq!(progress.remaining_at(at), Some(seconds(20.0)));
        }
        let stale = start + ESTIMATE_STALE_AFTER;
        assert!(progress.estimate_unavailable_at(stale));
        assert_eq!(progress.remaining_at(stale), None);
        assert_eq!(progress.projection().fraction, fill);

        let fresh = stale + Duration::from_secs(2);
        progress.observe_final_speakers(10 * 16_000, 20 * 16_000, fresh);
        assert!(!progress.estimate_unavailable_at(fresh));
        assert!(progress.remaining_at(fresh).is_some());
        assert!(progress.projection().fraction > fill);
        assert_eq!(
            progress.stale_at(),
            Some(fresh + ESTIMATE_STALE_AFTER)
        );
    }

    #[test]
    fn live_speaker_progress_and_rate_snapshots_expire_and_refresh_honestly() {
        let start = Instant::now();
        let mut progress = FinishingProgress::new_at(
            plan(
                StagePlan::from_seconds(20.0, 20.0, 4.0),
                Some(StagePlan::from_seconds(20.0, 5.0, 2.0)),
                None,
                None,
            ),
            start,
        );
        assert_eq!(progress.stale_at(), Some(start + ESTIMATE_STALE_AFTER));
        progress.observe_live_speakers_at(160_000, start + Duration::from_secs(1));
        assert_eq!(progress.remaining_at(start + Duration::from_secs(1)), Some(seconds(5.0)));
        assert_eq!(
            progress.stale_at(),
            Some(start + Duration::from_secs(1) + ESTIMATE_STALE_AFTER)
        );
        // The same completed count does not refresh the stale clock.
        progress.observe_live_speakers_at(160_000, start + Duration::from_secs(4));
        let expired = start + Duration::from_secs(1) + ESTIMATE_STALE_AFTER;
        assert!(progress.estimate_unavailable_at(expired));
        assert_eq!(progress.remaining_at(expired), None);
        assert!(progress.projection().fraction >= 0.5);

        // A changed current-rate snapshot is a fresh observation and restores the estimate.
        let slower = expired + Duration::from_secs(1);
        progress.observe_live_speaker_snapshot(160_000, 1.0, slower);
        assert!(!progress.estimate_unavailable_at(slower));
        assert_eq!(progress.remaining_at(slower), Some(seconds(10.0)));
        assert_eq!(progress.stale_at(), Some(slower + ESTIMATE_STALE_AFTER));
        // A duplicate snapshot with the same count and rate does not extend the estimate.
        progress.observe_live_speaker_snapshot(160_000, 1.0, slower + Duration::from_secs(3));
        let duplicate_expired = slower + ESTIMATE_STALE_AFTER;
        assert!(progress.estimate_unavailable_at(duplicate_expired));
        // Advancing completion restores it again.
        let restored = duplicate_expired + Duration::from_secs(1);
        progress.observe_live_speakers_at(240_000, restored);
        assert!(!progress.estimate_unavailable_at(restored));
        assert_eq!(progress.remaining_at(restored), Some(seconds(5.0)));
        assert_eq!(progress.stale_at(), Some(restored + ESTIMATE_STALE_AFTER));
    }

    #[test]
    fn reserved_final_speaker_waits_for_decoder_completion_before_its_stale_clock_starts() {
        let start = Instant::now();
        let mut progress = FinishingProgress::new_at(
            plan(
                StagePlan::from_seconds(10.0, 10.0, 2.0),
                None,
                Some(StagePlan::from_seconds(10.0, 0.0, 2.0)),
                Some(StagePlan::from_seconds(20.0, 0.0, 1.0)),
            ),
            start,
        );
        let decoder_progress = start + Duration::from_secs(4);
        progress.observe_final_asr_fraction(1, 2, decoder_progress);
        assert!(!progress.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER));
        let decoder_done = start + Duration::from_secs(6);
        progress.observe_final_asr_fraction(2, 2, decoder_done);
        assert!(!progress.estimate_unavailable_at(decoder_done));
        assert_eq!(
            progress.stale_at(),
            Some(decoder_done + ESTIMATE_STALE_AFTER)
        );
        assert!(progress.estimate_unavailable_at(decoder_done + ESTIMATE_STALE_AFTER));
    }

    #[test]
    fn a_slow_final_speaker_stage_is_weighted_before_it_starts() {
        let progress = FinishingProgress::new(plan(
            StagePlan::from_seconds(10.0, 10.0, 10.0),
            None,
            Some(StagePlan::from_seconds(10.0, 10.0, 10.0)),
            Some(StagePlan::from_seconds(100.0, 0.0, 1.0)),
        ));
        // Live and the short final ASR are done, but the bar must not sit at 90 percent while
        // the 100-second speaker pass remains. Its weight was present from the start.
        let projection = progress.projection();
        assert!(projection.fraction < 0.02, "{projection:?}");
        assert_eq!(projection.remaining, seconds(100.0));
    }

    #[test]
    fn replacement_resets_the_bar_and_keeps_same_total_reset_working() {
        let mut progress = FinishingProgress::new(plan(
            StagePlan::from_seconds(60.0, 60.0, 10.0),
            None,
            Some(StagePlan::from_seconds(10.0, 0.0, 10.0)),
            None,
        ));
        assert!((progress.projection().fraction - 60.0 / 70.0).abs() < 0.001);
        assert_eq!(progress.projection().remaining, seconds(1.0));
        progress.finish_live();
        // Preparing the full replay must replace the tail total, not keep the old 10 s one.
        let at = Instant::now();
        progress.replace_final_asr(16_000 * 60, at);
        assert_eq!(progress.projection().remaining, seconds(6.0));
        assert!((progress.projection().fraction - 0.5).abs() < 0.001);
        progress.observe_final_asr_frames(16_000 * 10, 16_000 * 60, at + seconds(1.0));
        assert!((progress.projection().fraction - 7.0 / 12.0).abs() < 0.001);
        assert_eq!(progress.projection().remaining, seconds(5.0));
        assert!(progress.projection().fraction < 1.0);
        // A same-total reset restarts the completed share and keeps total and rate.
        progress.reset_final_asr_at(16_000 * 60, at + seconds(2.0));
        assert_eq!(progress.projection().remaining, seconds(6.0));
        assert!(progress.remaining_at(at + seconds(2.0)).is_some());
    }

    #[test]
    fn ratio_progress_uses_the_stage_duration_at_both_sample_rates() {
        let start = Instant::now();
        for (rate, total_frames) in [(48_000, 60 * 48_000), (16_000, 60 * 16_000)] {
            let mut progress = FinishingProgress::new(FinishingPlan::new(
                rate,
                StagePlan::from_seconds(0.0, 0.0, 1.0),
            ).with_final_asr(Some(StagePlan::from_seconds(60.0, 0.0, 10.0))));
            progress.observe_final_asr_fraction(90, 100, start);
            assert!((progress.projection().fraction - 0.9).abs() < 0.001);
            // 6 s of audio at 10 audio-s/wall leaves 0.6 s wall time.
            assert_eq!(progress.projection().remaining, seconds(0.6));
            progress.reset_final_asr_at(total_frames, start + seconds(1.0));
            assert_eq!(progress.projection().remaining, seconds(6.0));
            assert_eq!(progress.projection().fraction, 0.0);
        }
    }

    #[test]
    fn a_lower_than_previous_fraction_observation_is_ignored() {
        let start = Instant::now();
        let mut progress = FinishingProgress::new(FinishingPlan::new(
            16_000,
            StagePlan::from_seconds(0.0, 0.0, 1.0),
        ).with_final_asr(Some(StagePlan::from_seconds(60.0, 0.0, 10.0))));
        progress.observe_final_asr_fraction(50, 100, start);
        assert_eq!(progress.projection().remaining, seconds(3.0));
        progress.observe_final_asr_fraction(40, 100, start + seconds(1.0));
        assert_eq!(progress.projection().remaining, seconds(3.0));
        assert!((progress.projection().fraction - 0.5).abs() < 0.001);
        assert_eq!(progress.stale_at(), Some(start + ESTIMATE_STALE_AFTER));
    }

    #[test]
    fn an_empty_plan_has_no_estimate_or_pending_work() {
        let progress = FinishingProgress::new(plan(
            StagePlan::from_seconds(0.0, 0.0, 1.0),
            None,
            None,
            None,
        ));
        assert!(progress.is_empty());
        let projection = progress.projection();
        assert_eq!(projection.fraction, 0.0);
        assert_eq!(projection.remaining, Duration::ZERO);
        assert_eq!(progress.remaining_at(Instant::now()), None);
        assert!(!progress.estimate_unavailable_at(Instant::now() + seconds(60.0)));
        assert_eq!(progress.stale_at(), None);
    }

    /// Controlled measured run. The stage clocks below are simulated in wall time so the test
    /// measures the tracker's predictions rather than model-loading variance. The same code path
    /// is used by the live UI. Error is reported at each quarter of the known completion time.
    #[test]
    fn measured_projection_tracks_completion_at_each_quarter() {
        // A 120-second Meeting: live ASR at 4x, live speakers at 0.8x, then a 10-second final
        // ASR tail at 4x and a 30-second skipped-speaker pass at 0.8x.
        let mut progress = FinishingProgress::new(plan(
            StagePlan::from_seconds(120.0, 0.0, 4.0),
            Some(StagePlan::from_seconds(120.0, 0.0, 0.8)),
            Some(StagePlan::from_seconds(10.0, 0.0, 4.0)),
            Some(StagePlan::from_seconds(30.0, 0.0, 0.8)),
        ));
        let live_asr: f64 = 120.0 / 4.0;
        let live_speakers: f64 = 120.0 / 0.8;
        let final_asr: f64 = 10.0 / 4.0;
        let final_speakers: f64 = 30.0 / 0.8;
        let live_wall = live_asr.max(live_speakers);
        let total_wall = live_wall + final_asr + final_speakers;
        let mut elapsed: f64 = 0.0;
        let step: f64 = 0.05;
        let mut milestone = 0;
        let targets = [0.25, 0.5, 0.75, 1.0];
        let mut rows = Vec::new();
        let mut last_fraction = 0.0;
        while elapsed < total_wall + 0.001 {
            let live_audio = (elapsed.min(live_wall) * 4.0).min(120.0);
            let speaker_audio = (elapsed.min(live_wall) * 0.8).min(120.0);
            progress.observe_live_asr(seconds(live_audio));
            progress.observe_live_speakers(seconds(speaker_audio));
            if elapsed > live_wall {
                let final_elapsed = elapsed - live_wall;
                let asr_audio = (final_elapsed * 4.0).min(10.0);
                // The final speaker pass starts only after the final ASR pass ends.
                let speaker_elapsed = (final_elapsed - final_asr).max(0.0);
                let speaker_audio = (speaker_elapsed * 0.8).min(30.0);
                progress.observe_final_asr(
                    (asr_audio * 16_000.0) as u64,
                    160_000,
                    Instant::now() + Duration::from_secs_f64(elapsed),
                );
                progress.observe_final_speakers(
                    (speaker_audio * 16_000.0) as u64,
                    480_000,
                    Instant::now() + Duration::from_secs_f64(elapsed),
                );
                if final_elapsed >= final_asr {
                    progress.finish_final_asr();
                }
                if final_elapsed >= final_asr + final_speakers {
                    progress.finish_final_speakers();
                }
            }
            if milestone < targets.len() && elapsed >= total_wall * targets[milestone] {
                let projection = progress.projection();
                assert!(
                    projection.fraction >= last_fraction,
                    "fraction moved backwards at {}",
                    targets[milestone]
                );
                last_fraction = projection.fraction;
                let predicted = projection.remaining.as_secs_f64();
                let actual = (total_wall - elapsed).max(0.0);
                let error = if actual > 0.01 {
                    (predicted - actual).abs() / actual * 100.0
                } else {
                    predicted * 100.0
                };
                rows.push((targets[milestone], predicted, actual, error));
                milestone += 1;
            }
            elapsed += step;
        }
        progress.finish();
        assert_eq!(progress.projection().fraction, 1.0);
        for (quarter, predicted, actual, error) in &rows {
            println!(
                "at {:>3}%: predicted {:.2}s, actual {:.2}s, error {:.1}%",
                quarter * 100.0,
                predicted,
                actual,
                error
            );
            assert!(*error < 12.0, "{quarter}: {error}%");
        }
        assert_eq!(rows.len(), 4);
    }
}
