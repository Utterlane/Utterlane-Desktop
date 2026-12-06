use std::time::{Duration, Instant};
use utterlane_desktop::finalization::{FinishingPlan, FinishingProgress};

#[derive(Default)]
pub(in crate::app) struct Finishing(Option<Take>);

/// Plan-less takes still deserve progress when a final decoder reports its own work. This is a
/// narrow fallback for surfaces that cannot supply stage weights; the shared tracker remains the
/// product path.
#[derive(Default)]
struct Fallback {
    completed: u64,
    total: u64,
    first: Option<(u64, Instant)>,
    remaining: Option<Duration>,
}

pub(in crate::app) struct Take {
    id: String,
    pub(in crate::app) caption: String,
    progress: Option<FinishingProgress>,
    fallback: Fallback,
}

impl Finishing {
    #[cfg(test)]
    pub(in crate::app) fn start(&mut self, id: String, caption: String) {
        self.begin(id, caption, None);
    }

    pub(in crate::app) fn begin(
        &mut self,
        id: String,
        caption: String,
        plan: Option<FinishingPlan>,
    ) {
        self.0 = Some(Take {
            id,
            caption,
            progress: plan.map(FinishingProgress::new),
            fallback: Fallback::default(),
        });
    }

    pub(in crate::app) fn progress(&mut self, id: &str, sample: local_asr::DecodeProgress, at: Instant) {
        let Some(take) = self.0.as_mut().filter(|take| take.id == id) else {
            return;
        };
        let Some(progress) = &mut take.progress else {
            take.fallback.progress(sample, at);
            return;
        };
        if sample == local_asr::DecodeProgress::RESET {
            // The plan already holds the full-source weight. Reset only the completed share.
            progress.reset_final_asr(0);
            return;
        }
        if sample == (local_asr::DecodeProgress { completed: 1, total: 1 }) {
            progress.finish_final_asr();
            return;
        }
        if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total {
            return;
        }
        progress.observe_final_asr(sample.completed, sample.total, at);
    }

    pub(in crate::app) fn speaker_progress(
        &mut self,
        id: &str,
        completed: u64,
        total: u64,
        at: Instant,
    ) {
        if let Some(progress) = self
            .0
            .as_mut()
            .filter(|take| take.id == id)
            .and_then(|take| take.progress.as_mut())
        {
            progress.observe_final_speakers(completed, total, at);
        }
    }

    /// The live speaker follower reports its 16 kHz clock. It never waits for the worker.
    pub(in crate::app) fn live_speaker(&mut self, id: &str, completed_frames: u64) {
        if let Some(progress) = self
            .0
            .as_mut()
            .filter(|take| take.id == id)
            .and_then(|take| take.progress.as_mut())
        {
            progress.observe_live_speakers(Duration::from_secs_f64(completed_frames as f64 / 16_000.0));
        }
    }

    pub(in crate::app) fn caption(&mut self, id: &str, caption: String) {
        if let Some(take) = self.0.as_mut().filter(|take| take.id == id) {
            take.caption = caption;
        }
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

impl Fallback {
    fn progress(&mut self, sample: local_asr::DecodeProgress, at: Instant) {
        if sample == local_asr::DecodeProgress::RESET {
            self.completed = 0;
            self.total = 0;
            self.first = None;
            self.remaining = None;
            return;
        }
        if sample == (local_asr::DecodeProgress { completed: 1, total: 1 }) {
            self.completed = 1;
            self.total = 1;
            self.remaining = Some(Duration::ZERO);
            return;
        }
        if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total {
            return;
        }
        let (first, started) = *self.first.get_or_insert((sample.completed, at));
        let elapsed = at.saturating_duration_since(started);
        let advanced = sample.completed - first;
        if advanced != 0 && elapsed >= Duration::from_millis(100) {
            let remaining = elapsed.as_secs_f64() * (sample.total - sample.completed) as f64
                / advanced as f64;
            self.remaining = Duration::try_from_secs_f64(remaining).ok();
        }
        self.completed = sample.completed;
        self.total = sample.total;
    }

    fn fraction(&self) -> Option<f64> {
        (self.total > 0).then(|| self.completed as f64 / self.total as f64)
    }
}

impl Take {
    #[cfg(target_os = "linux")]
    pub(in crate::app) fn eta_seconds(&self) -> Option<u32> {
        self.progress
            .as_ref()
            .map(|progress| progress.projection().remaining.as_secs_f64().ceil().max(1.0) as u32)
            .or_else(|| {
                self.fallback
                    .remaining
                    .map(|remaining| remaining.as_secs_f64().ceil().max(1.0) as u32)
            })
    }

    pub(in crate::app) fn fraction(&self) -> Option<f64> {
        self.progress
            .as_ref()
            .map(|progress| progress.projection().fraction)
            .or_else(|| self.fallback.fraction())
    }

    pub(in crate::app) fn measurement(&self, compact: bool) -> String {
        let Some(progress) = &self.progress else {
            let Some(fraction) = self.fallback.fraction() else {
                return if compact {
                    "No ETA"
                } else {
                    "Time unavailable"
                }
                .into();
            };
            if fraction >= 1.0 {
                return "Finishing…".into();
            }
            let Some(remaining) = self.fallback.remaining else {
                return if compact {
                    "Estimating"
                } else {
                    "Estimating…"
                }
                .into();
            };
            return eta_text(remaining, compact);
        };
        let projection = progress.projection();
        if projection.fraction >= 1.0 {
            return "Finishing…".into();
        }
        eta_text(projection.remaining, compact)
    }
}

fn eta_text(remaining: Duration, compact: bool) -> String {
    let seconds = remaining.as_secs_f64().ceil().max(1.0) as u64;
    let text = super::format_recording_time(seconds);
    if compact {
        format!("≈{text}")
    } else {
        format!("≈ {text} left")
    }
}
