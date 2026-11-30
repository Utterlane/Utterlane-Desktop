use local_asr::DecodeProgress;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(in crate::app) struct Finishing(Option<Take>);

pub(in crate::app) struct Take {
    id: String,
    pub(in crate::app) caption: String,
    progress: Option<DecodeProgress>,
    first_measurement: Option<(u64, Instant)>,
    remaining: Option<Duration>,
}

impl Finishing {
    pub(in crate::app) fn start(&mut self, id: String, caption: String) {
        self.0 = Some(Take {
            id,
            caption,
            progress: None,
            first_measurement: None,
            remaining: None,
        });
    }

    pub(in crate::app) fn progress(&mut self, id: &str, sample: DecodeProgress, at: Instant) {
        let Some(take) = self.0.as_mut().filter(|take| take.id == id) else {
            return;
        };
        if sample == DecodeProgress::RESET {
            take.progress = None;
            take.first_measurement = None;
            take.remaining = None;
            return;
        }
        if sample.completed == 0 || sample.total <= 1 || sample.completed > sample.total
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
            let remaining = elapsed.as_secs_f64() * (sample.total - sample.completed) as f64
                / advanced as f64;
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
    pub(in crate::app) fn measurement(&self) -> String {
        let Some(progress) = self.progress else {
            return "Time remaining unavailable".to_owned();
        };
        if progress.completed == progress.total {
            return "Speech decoded · Finishing transcript".to_owned();
        }
        let percent = u128::from(progress.completed) * 100 / u128::from(progress.total);
        let Some(remaining) = self.remaining else {
            return format!("{percent}% · Estimating time");
        };
        let seconds = remaining.as_secs_f64().ceil().max(1.0) as u64;
        if seconds < 60 {
            format!("{percent}% · About {seconds} s left")
        } else {
            let minutes = seconds.div_ceil(60);
            format!("{percent}% · About {minutes} min left")
        }
    }
}
