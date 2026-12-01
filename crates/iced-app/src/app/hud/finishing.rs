use local_asr::DecodeProgress;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(in crate::app) struct Finishing(Option<Take>);

pub(in crate::app) struct Take {
    id: String,
    pub(in crate::app) caption: String,
    progress: Option<DecodeProgress>,
    live_progress: Option<DecodeProgress>,
    first_measurement: Option<(u64, Instant)>,
    remaining: Option<Duration>,
}

impl Finishing {
    #[cfg(test)]
    pub(in crate::app) fn start(&mut self, id: String, caption: String) {
        self.start_estimated(id, caption, None);
    }

    pub(in crate::app) fn start_estimated(
        &mut self,
        id: String,
        caption: String,
        estimate: Option<(DecodeProgress, Duration)>,
    ) {
        self.0 = Some(Take {
            id,
            caption,
            progress: None,
            live_progress: estimate.map(|(progress, _)| progress),
            first_measurement: None,
            remaining: estimate.map(|(_, remaining)| remaining),
        });
    }

    pub(in crate::app) fn progress(&mut self, id: &str, sample: DecodeProgress, at: Instant) {
        let Some(take) = self.0.as_mut().filter(|take| take.id == id) else {
            return;
        };
        if sample == DecodeProgress::RESET {
            take.progress = None;
            take.live_progress = None;
            take.first_measurement = None;
            take.remaining = None;
            return;
        }
        if sample.completed == 0
            || sample.total == 0
            || sample.completed > sample.total
            || take.progress.is_some_and(|prior| {
                sample.total != prior.total || sample.completed <= prior.completed
            })
        {
            return;
        }
        let (first, started) = *take.first_measurement.get_or_insert((sample.completed, at));
        let elapsed = at.saturating_duration_since(started);
        let advanced = sample.completed - first;
        // Ignore the initial model load and IPC bursts: derive a rate only from distinct, timed completions.
        if advanced != 0 && elapsed >= Duration::from_millis(100) {
            let remaining =
                elapsed.as_secs_f64() * (sample.total - sample.completed) as f64 / advanced as f64;
            take.remaining = Duration::try_from_secs_f64(remaining).ok();
        }
        take.progress = Some(sample);
    }

    pub(in crate::app) fn finish(&mut self, id: &str) {
        if self.0.as_ref().is_some_and(|take| take.id == id) {
            self.0 = None;
        }
    }

    pub(in crate::app) fn visible(&self, recording: bool) -> Option<&Take> {
        self.0.as_ref().filter(|_| !recording)
    }
}

impl Take {
    pub(in crate::app) fn fraction(&self) -> Option<f64> {
        self.progress.or(self.live_progress)
            .map(|work| work.completed as f64 / work.total as f64)
    }

    pub(in crate::app) fn measurement(&self, compact: bool) -> String {
        let Some(progress) = self.progress.or(self.live_progress) else {
            return if compact {
                "No ETA"
            } else {
                "Time unavailable"
            }
            .into();
        };
        if progress.completed == progress.total {
            return "Finishing…".into();
        }
        let Some(remaining) = self.remaining else {
            return if compact {
                "Estimating"
            } else {
                "Estimating…"
            }
            .into();
        };
        let seconds = remaining.as_secs_f64().ceil().max(1.0) as u64;
        let (amount, unit) = if seconds < 60 {
            (seconds, "s")
        } else {
            (seconds.div_ceil(60), "min")
        };
        if compact {
            format!("≈{amount}{unit}")
        } else {
            format!("≈ {amount} {unit} left")
        }
    }
}
