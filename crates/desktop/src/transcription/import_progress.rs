use crate::finalization::RateEstimate;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImportAudioProgress {
    pub processed: Option<Duration>,
    pub total: Option<Duration>,
    /// Recognition reached a verified EOF. Optional work and publication can still be pending.
    pub decoded: bool,
    rate: Option<RateEstimate>,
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

    pub fn eta(self) -> Option<Duration> {
        let remaining = self.total?.checked_sub(self.processed?)?;
        if self.decoded || remaining.is_zero() {
            return None;
        }
        wall_time(remaining, self.rate?)
    }
}

#[derive(Debug, Default)]
pub(super) struct ImportMeter {
    audio: ImportAudioProgress,
    last_sample: Option<Instant>,
    paused: bool,
}

impl ImportMeter {
    pub(super) fn set_total(&mut self, total: Duration) {
        self.audio.total = (!total.is_zero() && self.audio.processed.is_none_or(|done| done <= total)).then_some(total);
    }

    pub(super) fn observe(&mut self, processed: Duration, now: Instant) {
        if self.audio.decoded || self.audio.processed.is_some_and(|previous| processed <= previous) {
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
        self.last_sample = (!self.paused).then_some(now);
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

    pub(super) fn snapshot(&self) -> ImportAudioProgress {
        self.audio
    }
}

fn wall_time(audio: Duration, rate: RateEstimate) -> Option<Duration> {
    Duration::try_from_secs_f64(audio.as_secs_f64() / rate.audio_per_wall()).ok()
}

/// Estimate the drain time with only the parallel capacity already demonstrated by running imports. Use the slowest observed lane for waiting work; unavailable lanes or totals make the result unknown.
pub fn import_queue_eta(
    running: &[ImportAudioProgress],
    queued: impl IntoIterator<Item = Option<Duration>>,
) -> Option<Duration> {
    let mut lanes = running.iter().map(|file| file.eta()).collect::<Option<Vec<_>>>()?;
    let rate = running.iter().filter_map(|file| file.rate)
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
        meter.observe(seconds(24), start + seconds(3));
        assert_eq!(meter.snapshot().percent(), Some(50));
        assert_eq!(meter.snapshot().eta(), Some(seconds(6)));
    }

    #[test]
    fn verified_eof_can_supply_a_missing_total_without_claiming_a_saved_result() {
        let mut meter = ImportMeter::default();
        meter.observe(seconds(7), Instant::now());
        assert_eq!(meter.snapshot().processed, Some(seconds(7)));
        assert_eq!(meter.snapshot().percent(), None);
        assert_eq!(meter.snapshot().eta(), None);
        meter.finish();
        let audio = meter.snapshot();
        assert_eq!(audio.total, Some(seconds(7)));
        assert_eq!(audio.percent(), Some(100));
        assert!(audio.decoded);
        assert_eq!(audio.eta(), None);
    }

    #[test]
    fn yielding_invalidates_rate_without_advancing_audio_or_including_the_pause() {
        let start = Instant::now();
        let mut meter = started(48, start);
        meter.observe(seconds(16), start + seconds(1));
        meter.pause(true);
        assert_eq!(meter.snapshot().processed, Some(seconds(16)));
        assert_eq!(meter.snapshot().eta(), None);
        meter.pause(false);
        meter.observe(seconds(20), start + seconds(501));
        assert_eq!(meter.snapshot().eta(), None);
        meter.observe(seconds(24), start + seconds(502));
        assert_eq!(meter.snapshot().eta(), Some(seconds(6)));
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
        meter.observe(seconds(25), start + seconds(10));
        assert_eq!(meter.snapshot().processed, Some(seconds(25)));
        assert_eq!(meter.snapshot().percent(), None);
    }

    #[test]
    fn aggregate_drains_parallel_lanes_and_refuses_unknown_work() {
        let start = Instant::now();
        let mut first = started(64, start);
        let mut second = started(60, start);
        first.observe(seconds(24), start + seconds(3));
        second.observe(seconds(24), start + seconds(3));
        let running = [first.snapshot(), second.snapshot()];
        assert_eq!(import_queue_eta(&running, [Some(seconds(20))]), Some(seconds(14)));
        assert_eq!(import_queue_eta(&running, [None]), None);
        second.pause(true);
        assert_eq!(import_queue_eta(&[first.snapshot(), second.snapshot()], []), None);
        second.finish();
        assert_eq!(import_queue_eta(&[first.snapshot(), second.snapshot()], []), None);
    }
}
