use crate::finalization::{RateEstimate, estimate_expired, estimate_expiry};
use local_asr::DecodeProgress;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImportAudioProgress {
    pub processed: Option<Duration>,
    pub total: Option<Duration>,
    /// Recognition reached a verified EOF. Optional work and publication can still be pending.
    pub decoded: bool,
    /// Throughput measured from advancing decoder observations; ignored once its observation window expires.
    pub rate: Option<RateEstimate>,
    /// Monotone time of the last advancing observation or decoder window entry that refreshed the estimate.
    pub last_observation: Option<Instant>,
}

impl ImportAudioProgress {
    pub fn percent(self) -> Option<u8> {
        let total = self.total?.as_nanos();
        if total == 0 {
            return None;
        }
        let processed = self.processed.unwrap_or_default().as_nanos();
        let limit = if self.decoded { 100 } else { 99 };
        Some((100 * processed / total).min(limit) as u8)
    }

    fn pending_remaining(self) -> Option<(Duration, RateEstimate)> {
        if self.decoded {
            return None;
        }
        let remaining = self.total?.checked_sub(self.processed?)?;
        if remaining.is_zero() {
            return None;
        }
        Some((remaining, self.rate?))
    }

    /// True only after a rate-based estimate existed and the inclusive five-second observation window expired.
    pub fn estimate_unavailable_at(self, now: Instant) -> bool {
        self.pending_remaining().is_some()
            && self
                .last_observation
                .is_some_and(|observed| estimate_expired(observed, now))
    }

    /// The one-shot monotone deadline at which a rate-based estimate becomes unavailable, if one is pending.
    pub fn stale_at(self) -> Option<Instant> {
        self.pending_remaining()?;
        self.last_observation.and_then(estimate_expiry)
    }

    pub fn eta_at(self, now: Instant) -> Option<Duration> {
        let remaining = self.total?.checked_sub(self.processed?)?;
        if self.decoded || remaining.is_zero() {
            return None;
        }
        if self.estimate_unavailable_at(now) {
            return None;
        }
        wall_time(remaining, self.rate?)
    }

    pub fn eta(self) -> Option<Duration> {
        self.eta_at(Instant::now())
    }
}

#[derive(Debug, Default)]
pub(super) struct ImportMeter {
    audio: ImportAudioProgress,
    last_sample: Option<Instant>,
    paused: bool,
    stale_reported: bool,
}

impl ImportMeter {
    pub(super) fn set_total(&mut self, total: Duration) {
        self.audio.total = (!total.is_zero() && self.audio.processed.is_none_or(|done| done <= total)).then_some(total);
    }

    pub(super) fn observe(&mut self, processed: Duration, now: Instant) {
        if self.audio.decoded || self.audio.processed.is_some_and(|previous| processed <= previous) {
            return;
        }
        if self.audio.last_observation.is_some_and(|previous| now < previous)
            || self.last_sample.is_some_and(|previous| now < previous)
        {
            return;
        }
        if let Some((previous, before)) = self.audio.processed.zip(self.last_sample)
            && let Some(elapsed) = now.checked_duration_since(before).filter(|time| !time.is_zero())
        {
            let delta = processed - previous;
            match self.audio.rate.as_mut() {
                Some(rate) => rate.observe(delta, elapsed),
                None => self.audio.rate = Some(RateEstimate::new(delta.as_secs_f64() / elapsed.as_secs_f64())),
            }
        }
        self.audio.processed = Some(processed);
        if self.audio.total.is_some_and(|total| processed > total) {
            // Container metadata or resampling may disagree with work on the decoder's clock. Report measured time until verified EOF instead of clamping away evidence.
            self.audio.total = None;
        }
        if self.paused {
            self.last_sample = None;
            self.audio.last_observation = None;
        } else {
            self.last_sample = Some(now);
            self.audio.last_observation = Some(now);
            self.stale_reported = false;
        }
    }

    /// Record entry into a real recognition window after any background yield wait. A window starting at the current
    /// processed offset refreshes freshness without inventing progress or extending an earlier rate interval.
    pub(super) fn start_decode(&mut self, processed: Duration, now: Instant) {
        if self.audio.decoded || self.paused {
            return;
        }
        if self.audio.last_observation.is_some_and(|previous| now < previous)
            || self.last_sample.is_some_and(|previous| now < previous)
        {
            return;
        }
        match self.audio.processed {
            None => {
                self.audio.processed = Some(processed);
                if self.audio.total.is_some_and(|total| processed > total) {
                    self.audio.total = None;
                }
                self.last_sample = Some(now);
                self.audio.last_observation = Some(now);
                self.stale_reported = false;
            }
            Some(previous) if processed > previous => self.observe(processed, now),
            Some(previous) if processed == previous => {
                self.audio.last_observation = Some(now);
                self.stale_reported = false;
            }
            Some(_) => {}
        }
    }

    pub(super) fn pause(&mut self, paused: bool) {
        if self.paused != paused {
            self.paused = paused;
            self.reset_rate();
        }
    }

    pub(super) fn reset_rate(&mut self) {
        self.last_sample = None;
        self.audio.rate = None;
        self.audio.last_observation = None;
        self.stale_reported = false;
    }

    pub(super) fn reset(&mut self) {
        self.audio.processed = None;
        self.audio.decoded = false;
        self.reset_rate();
    }

    pub(super) fn finish(&mut self) {
        // A whole-file decoder may have no intermediate timed events. Its verified input total is genuine progress only after recognition returns.
        let total = self.audio.processed.filter(|time| !time.is_zero()).or(self.audio.total);
        self.audio.processed = total;
        self.audio.total = total;
        self.audio.decoded = true;
        self.reset_rate();
    }

    pub(super) fn stale_at(&self) -> Option<Instant> {
        self.audio.stale_at()
    }

    /// Consume the one-shot transition into rate-estimate staleness so the controller wakes the UI once.
    pub(super) fn take_expired(&mut self, now: Instant) -> bool {
        if self.stale_reported {
            return false;
        }
        if self.stale_at().is_some_and(|deadline| now >= deadline) {
            self.stale_reported = true;
            true
        } else {
            false
        }
    }

    pub(super) fn snapshot(&self) -> ImportAudioProgress {
        self.audio
    }
}

pub(super) fn window_progress_duration(start: Duration, end: Duration, sample: DecodeProgress) -> Option<Duration> {
    if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total || start >= end {
        return None;
    }
    let span = end.checked_sub(start)?;
    let nanos = span.as_nanos().checked_mul(u128::from(sample.completed))? / u128::from(sample.total);
    let offset = Duration::from_nanos(u64::try_from(nanos).ok()?);
    start.checked_add(offset).filter(|at| *at <= end)
}

fn wall_time(audio: Duration, rate: RateEstimate) -> Option<Duration> {
    Duration::try_from_secs_f64(audio.as_secs_f64() / rate.audio_per_wall()).ok()
}

/// Estimate the drain time with only the parallel capacity already demonstrated by running imports. Use the slowest observed fresh lane for waiting work; unavailable or expired lanes or totals make the result unknown.
pub fn import_queue_eta(running: &[ImportAudioProgress], queued: impl IntoIterator<Item = Option<Duration>>) -> Option<Duration> {
    import_queue_eta_at(Instant::now(), running, queued)
}

/// Timestamped form of [`import_queue_eta`] sharing the inclusive five-second staleness boundary.
pub fn import_queue_eta_at(
    now: Instant,
    running: &[ImportAudioProgress],
    queued: impl IntoIterator<Item = Option<Duration>>,
) -> Option<Duration> {
    let mut lanes = running.iter().map(|file| file.eta_at(now)).collect::<Option<Vec<_>>>()?;
    let rate = running.iter()
        .filter(|file| !file.estimate_unavailable_at(now))
        .filter_map(|file| file.rate)
        .min_by(|a, b| a.audio_per_wall().total_cmp(&b.audio_per_wall()))?;
    for total in queued {
        let lane = lanes.iter_mut().min()?;
        *lane = lane.checked_add(wall_time(total?, rate)?)?;
    }
    lanes.into_iter().max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finalization::ESTIMATE_STALE_AFTER;

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn started(total: u64, now: Instant) -> ImportMeter {
        let mut meter = ImportMeter::default();
        meter.set_total(seconds(total));
        meter.observe(seconds(12), now);
        meter
    }

    #[test]
    fn known_total_uses_completed_audio_and_observed_throughput() {
        let start = Instant::now();
        let mut meter = started(48, start);
        assert_eq!(meter.snapshot().processed, Some(seconds(12)));
        assert_eq!(meter.snapshot().total, Some(seconds(48)));
        assert_eq!(meter.snapshot().percent(), Some(25));
        assert_eq!(meter.snapshot().eta(), None);
        assert_eq!(meter.snapshot().last_observation, Some(start));
        meter.observe(seconds(24), start + seconds(3));
        let fresh = meter.snapshot();
        assert_eq!(fresh.percent(), Some(50));
        assert_eq!(fresh.eta_at(start + seconds(3)), Some(seconds(6)));
        assert_eq!(fresh.last_observation, Some(start + seconds(3)));
        assert_eq!(fresh.stale_at(), Some(start + seconds(3) + ESTIMATE_STALE_AFTER));
        assert!(!fresh.estimate_unavailable_at(start + seconds(3) + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)));
        let stale_at = start + seconds(3) + ESTIMATE_STALE_AFTER;
        assert!(fresh.estimate_unavailable_at(stale_at));
        assert_eq!(fresh.eta_at(stale_at), None);
        assert_eq!(fresh.processed, Some(seconds(24)));
        assert_eq!(fresh.percent(), Some(50));
        // A fresh advancing observation restores the measured estimate immediately.
        let restored_at = start + seconds(9);
        meter.observe(seconds(30), restored_at);
        let restored = meter.snapshot();
        assert_eq!(restored.processed, Some(seconds(30)));
        assert_eq!(restored.last_observation, Some(restored_at));
        assert!(!restored.estimate_unavailable_at(restored_at));
        assert!(restored.eta_at(restored_at).is_some());
        assert_eq!(restored.stale_at(), Some(restored_at + ESTIMATE_STALE_AFTER));
        assert!(restored.estimate_unavailable_at(restored_at + ESTIMATE_STALE_AFTER));
    }

    #[test]
    fn stale_rate_does_not_keep_frozen_eta() {
        let start = Instant::now() - Duration::from_secs(10);
        let mut meter = started(48, start);
        meter.observe(seconds(24), start + seconds(3));
        let snapshot = meter.snapshot();
        assert_eq!(snapshot.processed, Some(seconds(24)));
        assert_eq!(snapshot.percent(), Some(50));
        assert_eq!(snapshot.eta(), None);
    }

    #[test]
    fn duplicate_and_nonmonotone_observations_do_not_refresh_stale_estimates() {
        let start = Instant::now();
        let mut meter = started(48, start);
        meter.observe(seconds(24), start + seconds(3));
        let stale = start + seconds(3) + ESTIMATE_STALE_AFTER;
        assert!(meter.snapshot().estimate_unavailable_at(stale));
        meter.observe(seconds(24), stale);
        assert_eq!(meter.snapshot().last_observation, Some(start + seconds(3)));
        assert!(meter.snapshot().estimate_unavailable_at(stale));
        meter.observe(seconds(28), start + seconds(2));
        assert_eq!(meter.snapshot().processed, Some(seconds(24)));
        assert!(meter.snapshot().estimate_unavailable_at(stale));
    }

    #[test]
    fn window_entry_observes_initial_decode_and_refreshes_freshness_without_inventing_progress() {
        let start = Instant::now();
        let mut initial = ImportMeter::default();
        initial.set_total(seconds(48));
        initial.start_decode(Duration::ZERO, start);
        let entered = initial.snapshot();
        assert_eq!(entered.processed, Some(Duration::ZERO));
        assert_eq!(entered.percent(), Some(0));
        assert_eq!(entered.last_observation, Some(start));
        assert_eq!(entered.eta_at(start), None);
        assert_eq!(entered.stale_at(), None);

        let mut meter = started(48, start);
        meter.observe(seconds(24), start + seconds(3));
        let next_window = start + seconds(3) + ESTIMATE_STALE_AFTER;
        assert!(meter.snapshot().estimate_unavailable_at(next_window));
        meter.start_decode(seconds(24), next_window);
        let observed = meter.snapshot();
        assert_eq!(observed.processed, Some(seconds(24)));
        assert_eq!(observed.percent(), Some(50));
        assert_eq!(observed.last_observation, Some(next_window));
        assert!(!observed.estimate_unavailable_at(next_window));
        assert_eq!(observed.eta_at(next_window), Some(seconds(6)));
        assert_eq!(observed.stale_at(), Some(next_window + ESTIMATE_STALE_AFTER));
    }

    #[test]
    fn verified_eof_can_supply_a_missing_total_without_claiming_a_saved_result() {
        let mut meter = ImportMeter::default();
        meter.observe(seconds(7), Instant::now());
        let initial = meter.snapshot();
        assert_eq!(initial.processed, Some(seconds(7)));
        assert_eq!(initial.percent(), None);
        assert_eq!(initial.eta(), None);
        assert_eq!(initial.stale_at(), None);
        assert!(!initial.estimate_unavailable_at(Instant::now() + ESTIMATE_STALE_AFTER * 10));
        meter.finish();
        let audio = meter.snapshot();
        assert_eq!(audio.total, Some(seconds(7)));
        assert_eq!(audio.percent(), Some(100));
        assert!(audio.decoded);
        assert_eq!(audio.eta(), None);
        assert_eq!(audio.last_observation, None);
        assert_eq!(audio.stale_at(), None);
    }

    #[test]
    fn yielding_invalidates_rate_without_advancing_audio_or_including_the_pause() {
        let start = Instant::now();
        let mut meter = started(48, start);
        meter.observe(seconds(16), start + seconds(1));
        let before_pause = meter.snapshot();
        assert_eq!(before_pause.eta_at(start + seconds(1)), Some(seconds(8)));
        meter.pause(true);
        let yielding = meter.snapshot();
        assert_eq!(yielding.processed, Some(seconds(16)));
        assert_eq!(yielding.eta(), None);
        assert_eq!(yielding.last_observation, None);
        assert_eq!(yielding.stale_at(), None);
        assert!(!yielding.estimate_unavailable_at(start + seconds(600)));
        meter.pause(false);
        assert_eq!(meter.snapshot().last_observation, None);
        assert_eq!(meter.snapshot().eta(), None);
        meter.observe(seconds(20), start + seconds(501));
        assert_eq!(meter.snapshot().eta(), None);
        assert_eq!(meter.snapshot().stale_at(), None);
        assert_eq!(meter.snapshot().last_observation, Some(start + seconds(501)));
        meter.observe(seconds(24), start + seconds(502));
        let restored = meter.snapshot();
        assert_eq!(restored.eta_at(start + seconds(502)), Some(seconds(6)));
        assert_eq!(restored.stale_at(), Some(start + seconds(502) + ESTIMATE_STALE_AFTER));
        assert_eq!(restored.eta_at(start + seconds(502) + ESTIMATE_STALE_AFTER), None);
    }

    #[test]
    fn replay_clears_work_and_an_inconsistent_total_is_not_a_percentage() {
        let start = Instant::now();
        let mut meter = started(24, start);
        meter.observe(seconds(24), start + seconds(3));
        assert_eq!(meter.snapshot().percent(), Some(99));
        meter.reset();
        assert_eq!(meter.snapshot().processed, None);
        assert_eq!(meter.snapshot().eta(), None);
        assert_eq!(meter.snapshot().last_observation, None);
        assert_eq!(meter.snapshot().stale_at(), None);
        meter.observe(seconds(25), start + seconds(10));
        assert_eq!(meter.snapshot().processed, Some(seconds(25)));
        assert_eq!(meter.snapshot().percent(), None);
        assert_eq!(meter.snapshot().stale_at(), None);
    }

    #[test]
    fn initial_and_unknown_total_states_never_claim_a_measured_rate_expired() {
        let start = Instant::now();
        let empty = ImportAudioProgress::default();
        assert_eq!(empty.eta(), None);
        assert_eq!(empty.stale_at(), None);
        assert!(!empty.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER * 100));

        let mut initial = ImportMeter::default();
        initial.set_total(seconds(48));
        initial.observe(seconds(12), start);
        let partial = initial.snapshot();
        assert_eq!(partial.percent(), Some(25));
        assert_eq!(partial.eta_at(start + seconds(600)), None);
        assert_eq!(partial.stale_at(), None);
        assert!(!partial.estimate_unavailable_at(start + seconds(600)));

        let mut unknown = ImportMeter::default();
        unknown.observe(seconds(7), start);
        unknown.observe(seconds(14), start + seconds(1));
        let measured = unknown.snapshot();
        assert_eq!(measured.percent(), None);
        assert_eq!(measured.eta_at(start + seconds(600)), None);
        assert_eq!(measured.stale_at(), None);
        assert!(!measured.estimate_unavailable_at(start + seconds(600)));
    }

    #[test]
    fn one_shot_expiry_reports_once_and_rearms_after_fresh_progress_or_reset() {
        let start = Instant::now();
        let mut meter = started(48, start);
        meter.observe(seconds(24), start + seconds(3));
        let deadline = start + seconds(3) + ESTIMATE_STALE_AFTER;
        assert!(!meter.take_expired(deadline - Duration::from_nanos(1)));
        assert!(meter.take_expired(deadline));
        assert!(!meter.take_expired(deadline + seconds(1)));
        meter.observe(seconds(30), deadline + seconds(2));
        assert!(!meter.take_expired(deadline + seconds(2)));
        assert!(!meter.take_expired(deadline + seconds(3)));
        assert!(meter.take_expired(deadline + seconds(2) + ESTIMATE_STALE_AFTER));
        meter.pause(true);
        assert!(!meter.take_expired(deadline + seconds(600)));
        meter.pause(false);
        assert!(!meter.take_expired(deadline + seconds(600)));
        meter.reset();
        assert!(!meter.take_expired(deadline + seconds(600)));
        meter.finish();
        assert!(!meter.take_expired(deadline + seconds(600)));
    }

    #[test]
    fn aggregate_drains_parallel_lanes_and_refuses_unknown_work() {
        let start = Instant::now();
        let mut first = started(64, start);
        let mut second = started(60, start);
        first.observe(seconds(24), start + seconds(3));
        second.observe(seconds(24), start + seconds(3));
        let fresh = start + seconds(3);
        let running = [first.snapshot(), second.snapshot()];
        assert_eq!(import_queue_eta_at(fresh, &running, [Some(seconds(20))]), Some(seconds(14)));
        let stale = fresh + ESTIMATE_STALE_AFTER;
        assert_eq!(import_queue_eta_at(stale - Duration::from_nanos(1), &running, [Some(seconds(20))]), Some(seconds(14)));
        assert_eq!(import_queue_eta_at(stale, &running, [Some(seconds(20))]), None);
        assert_eq!(import_queue_eta_at(fresh, &running, [None]), None);

        // One stale lane makes the queue unavailable even when the other lane is fresh.
        first.observe(seconds(32), stale + seconds(1));
        let mixed = [first.snapshot(), second.snapshot()];
        assert_eq!(import_queue_eta_at(stale + seconds(1), &mixed, [Some(seconds(20))]), None);
        // Fresh observations in every running lane restore the aggregate estimate.
        second.observe(seconds(32), stale + seconds(1));
        let restored = [first.snapshot(), second.snapshot()];
        assert!(import_queue_eta_at(stale + seconds(1), &restored, [Some(seconds(20))]).is_some());

        // Initial unmeasured lanes and unknown totals stay unavailable without pretending a rate expired.
        let mut initial = ImportMeter::default();
        initial.set_total(seconds(64));
        initial.observe(seconds(12), stale + seconds(1));
        let mut unknown = ImportMeter::default();
        unknown.observe(seconds(12), stale + seconds(1));
        let unavailable = [initial.snapshot(), unknown.snapshot()];
        assert_eq!(import_queue_eta_at(stale + seconds(1), &unavailable, [Some(seconds(20))]), None);
        assert!(unavailable.iter().all(|audio| !audio.estimate_unavailable_at(stale + seconds(1) + ESTIMATE_STALE_AFTER * 10)));

        second.pause(true);
        assert_eq!(import_queue_eta_at(stale + seconds(1), &[first.snapshot(), second.snapshot()], []), None);
        second.finish();
        assert_eq!(import_queue_eta_at(stale + seconds(1), &[first.snapshot(), second.snapshot()], []), None);
    }

    #[test]
    fn window_slice_pairs_normalize_to_the_window_duration() {
        let start = seconds(0);
        let end = seconds(12);
        assert_eq!(
            window_progress_duration(start, end, DecodeProgress { completed: 1, total: 4 }),
            Some(seconds(3))
        );
        assert_eq!(
            window_progress_duration(start, end, DecodeProgress { completed: 4, total: 4 }),
            Some(seconds(12))
        );
        for invalid in [
            DecodeProgress { completed: 0, total: 4 },
            DecodeProgress { completed: 5, total: 4 },
            DecodeProgress { completed: 1, total: 0 },
        ] {
            assert_eq!(window_progress_duration(start, end, invalid), None);
        }
        assert_eq!(window_progress_duration(end, end, DecodeProgress { completed: 1, total: 4 }), None);
        assert_eq!(window_progress_duration(end, start, DecodeProgress { completed: 1, total: 4 }), None);
    }
}
