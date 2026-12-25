//! HUD finalization presentation for the Mobile-style streaming pipeline.
//!
//! A completed live take already owns its committed text; at Stop there is no
//! full replay or finishing-time planner. This view only reports the real
//! remaining post-Stop work (optional speaker labels or an explicit import
//! decode) with measured progress and no ETA estimate.

use std::time::Instant;

#[derive(Default)]
pub(in crate::app) struct Finishing(Option<Take>);

pub(crate) struct FinishingDisplay {
    pub(crate) fraction: Option<f64>,
    pub(crate) title: &'static str,
    pub(crate) reason: Option<&'static str>,
    pub(crate) replay: bool,
    pub(crate) measurement: String,
    pub(crate) estimate_unavailable: bool,
}

pub(crate) fn percentage(fraction: f64) -> u32 {
    if fraction >= 1.0 {
        100
    } else {
        ((fraction * 100.0).round() as u32).min(99)
    }
}

pub(crate) struct Take {
    id: String,
    pub(in crate::app) caption: String,
    completed: u64,
    total: u64,
    speaker: bool,
}

impl Finishing {
    #[cfg(test)]
    pub(in crate::app) fn start(&mut self, id: String, caption: String) {
        self.begin(id, caption);
    }

    pub(in crate::app) fn begin(&mut self, id: String, caption: String) {
        self.begin_at(id, caption, Instant::now());
    }

    pub(in crate::app) fn begin_at(&mut self, id: String, caption: String, _at: Instant) {
        self.0 = Some(Take {
            id,
            caption,
            completed: 0,
            total: 0,
            speaker: false,
        });
    }

    pub(in crate::app) fn progress(
        &mut self,
        id: &str,
        sample: local_asr::DecodeProgress,
        _at: Instant,
    ) {
        let Some(take) = self.0.as_mut().filter(|take| take.id == id) else {
            return;
        };
        if sample == local_asr::DecodeProgress::RESET {
            take.completed = 0;
            take.total = 0;
        } else if sample.total > 0 && sample.completed <= sample.total {
            take.completed = sample.completed;
            take.total = sample.total;
        }
    }

    pub(in crate::app) fn speaker_started_at(&mut self, id: &str, _at: Instant) {
        if let Some(take) = self.0.as_mut().filter(|take| take.id == id) {
            take.speaker = true;
        }
    }

    pub(in crate::app) fn speaker_progress(
        &mut self,
        id: &str,
        completed: u64,
        total: u64,
        at: Instant,
    ) {
        if total > 0 && completed > total {
            return;
        }
        self.speaker_started_at(id, at);
        if let Some(take) = self.0.as_mut().filter(|take| take.id == id)
            && total > 0
        {
            take.completed = completed;
            take.total = total;
        }
    }

    pub(in crate::app) fn live_speaker(
        &mut self,
        id: &str,
        _completed_frames: u64,
        _audio_per_wall: f64,
        _finishing: bool,
        at: Instant,
    ) {
        self.speaker_started_at(id, at);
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

impl Take {
    pub(crate) fn title(&self) -> &'static str {
        if self.speaker {
            "Labeling speakers"
        } else {
            "Finalizing"
        }
    }

    pub(crate) fn reason(&self) -> Option<&'static str> {
        None
    }

    pub(crate) fn replay(&self) -> bool {
        false
    }

    pub(crate) fn fraction(&self) -> Option<f64> {
        self.fraction_at(Instant::now())
    }

    pub(crate) fn fraction_at(&self, _now: Instant) -> Option<f64> {
        (self.total > 0).then(|| (self.completed as f64 / self.total as f64).clamp(0.0, 1.0))
    }

    pub(crate) fn measurement_at(&self, _now: Instant, _compact: bool) -> String {
        if self.total > 0 {
            format!("{}%", percentage(self.fraction_at(Instant::now()).unwrap_or(0.0)))
        } else {
            self.title().into()
        }
    }

    pub(crate) fn estimate_unavailable_at(&self, _now: Instant) -> bool {
        false
    }

    pub(in crate::app) fn stale_deadline(&self, _now: Instant) -> Option<Instant> {
        None
    }

    pub(crate) fn display_at(&self, now: Instant) -> FinishingDisplay {
        FinishingDisplay {
            fraction: self.fraction_at(now),
            title: self.title(),
            reason: None,
            replay: false,
            measurement: self.measurement_at(now, false),
            estimate_unavailable: false,
        }
    }
}
