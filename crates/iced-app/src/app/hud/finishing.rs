use std::time::{Duration, Instant};
use utterlane_desktop::finalization::{
    FinishingPlan, FinishingProgress, SpeechPassEvent, SpeechPassKind, SpeechPassProgress,
    SpeechPassUpdate,
};

#[cfg(test)]
mod tests {
    use super::*;
    use utterlane_desktop::finalization::{
        SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
    };

    #[test]
    fn completely_reused_speech_keeps_the_live_speaker_drain_measurement() {
        use utterlane_desktop::finalization::StagePlan;

        let mut finishing = Finishing::default();
        finishing.begin(
            "meeting".into(),
            "whole live result".into(),
            Some(
                FinishingPlan::new(16_000, StagePlan::from_seconds(20.0, 20.0, 4.0))
                    .with_live_speakers(Some(StagePlan::from_seconds(20.0, 5.0, 2.0))),
            ),
        );
        let now = Instant::now();
        finishing.speech(
            "meeting",
            SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Reused,
            },
            now,
        );
        finishing.speaker_started("meeting");
        finishing.speaker_progress("meeting", 160_000, 0, now);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.title(), "Labeling speakers");
        assert_eq!(take.fraction(), Some(0.5));
        assert_eq!(take.measurement(false), "≈ 5s left");
        finishing.live_speaker("meeting", 80_000);
        assert_eq!(finishing.visible(false).unwrap().fraction(), Some(0.5));
    }

    #[test]
    fn take_and_attempt_boundaries_reset_the_visible_pass_atomically() {
        let mut finishing = Finishing::default();
        let now = Instant::now();
        finishing.start("take-2".into(), "still visible".into());
        let start = |attempt, kind, frames| SpeechPassEvent {
            attempt,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind,
                frames,
                sample_rate: 100,
                measured_audio_per_wall: Some(2.0),
            }),
        };
        let advance = |attempt| SpeechPassEvent {
            attempt,
            update: SpeechPassUpdate::Decoder {
                completed: 3,
                total: 4,
            },
        };
        finishing.speech("take-2", start(1, SpeechPassKind::Remainder, 200), now);
        finishing.speech("take-2", advance(1), now);
        assert_eq!(finishing.visible(false).unwrap().fraction(), Some(0.75));
        let replay = start(2, SpeechPassKind::UnsafeJoin, 2000);
        finishing.speech("take-1", replay, now);
        assert_eq!(finishing.visible(false).unwrap().fraction(), Some(0.75));
        finishing.speech("take-2", replay, now);
        finishing.speech("take-2", advance(1), now);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction(), Some(0.0));
        assert_eq!(take.measurement(false), "≈ 10s left");
        assert_eq!(
            take.reason(),
            Some("Reprocessing audio: live segments could not be joined reliably.")
        );
        assert_eq!(take.caption, "still visible");
        assert!(finishing.visible(true).is_none());
        finishing.speaker_progress("take-2", 1, 4, now);
        finishing.speech("take-2", advance(2), now);
        assert_eq!(
            finishing.visible(false).unwrap().title(),
            "Labeling speakers"
        );
        assert_eq!(finishing.visible(false).unwrap().reason(), None);
        finishing.finish("take-2");
        finishing.speech("take-2", replay, now);
        assert!(finishing.visible(false).is_none());
    }
}

#[derive(Default)]
pub(in crate::app) struct Finishing(Option<Take>);

pub(crate) struct FinishingDisplay {
    pub(crate) fraction: Option<f64>,
    pub(crate) title: &'static str,
    pub(crate) reason: Option<&'static str>,
    pub(crate) replay: bool,
    pub(crate) measurement: String,
}

pub(crate) fn percentage(fraction: f64) -> u32 {
    if fraction >= 1.0 {
        100
    } else {
        ((fraction * 100.0).round() as u32).min(99)
    }
}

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
    speech: Option<(u32, SpeechPassProgress)>,
    speaker: Option<Fallback>,
    speaker_uses_live: bool,
    fully_reused: bool,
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
            speech: None,
            speaker: None,
            speaker_uses_live: false,
            fully_reused: false,
        });
    }

    pub(in crate::app) fn progress(
        &mut self,
        id: &str,
        sample: local_asr::DecodeProgress,
        at: Instant,
    ) {
        let Some(take) = self.0.as_mut().filter(|take| take.id == id) else {
            return;
        };
        if take.speech.is_some() || take.speaker.is_some() || take.fully_reused {
            return;
        }
        let Some(progress) = &mut take.progress else {
            take.fallback.progress(sample, at);
            return;
        };
        if sample == local_asr::DecodeProgress::RESET {
            // The plan already holds the full-source weight. Reset only the completed share.
            progress.reset_final_asr(0);
            return;
        }
        if sample
            == (local_asr::DecodeProgress {
                completed: 1,
                total: 1,
            })
        {
            progress.finish_final_asr();
            return;
        }
        if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total {
            return;
        }
        progress.observe_final_asr(sample.completed, sample.total, at);
    }

    pub(in crate::app) fn speech(&mut self, id: &str, event: SpeechPassEvent, at: Instant) {
        let Some(take) = self
            .0
            .as_mut()
            .filter(|take| take.id == id && take.speaker.is_none() && !take.fully_reused)
        else {
            return;
        };
        match event.update {
            SpeechPassUpdate::Started(pass)
                if event.attempt > take.speech.as_ref().map_or(0, |(attempt, _)| *attempt) =>
            {
                take.speech = Some((event.attempt, SpeechPassProgress::new(pass)));
            }
            SpeechPassUpdate::Decoder { completed, total } => {
                if let Some((attempt, pass)) = &mut take.speech
                    && *attempt == event.attempt
                {
                    pass.observe(completed, total, at);
                }
            }
            SpeechPassUpdate::Reused if event.attempt == 0 && take.speech.is_none() => {
                take.fully_reused = true;
            }
            _ => {}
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
        self.speaker_started(id);
        if let Some(take) = self.0.as_mut().filter(|take| take.id == id)
            && let Some(speaker) = &mut take.speaker
        {
            if total == 0 {
                if speaker.total == 0
                    && let Some(progress) = &mut take.progress
                {
                    take.speaker_uses_live = true;
                    progress.observe_live_speakers(Duration::from_secs_f64(
                        completed as f64 / 16_000.0,
                    ));
                }
            } else {
                take.speaker_uses_live = false;
                speaker.progress(local_asr::DecodeProgress { completed, total }, at);
            }
        }
    }

    pub(in crate::app) fn speaker_started(&mut self, id: &str) {
        if let Some(take) = self.0.as_mut().filter(|take| take.id == id) {
            take.speech = None;
            take.speaker.get_or_insert_with(Fallback::default);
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
            progress
                .observe_live_speakers(Duration::from_secs_f64(completed_frames as f64 / 16_000.0));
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
        if sample
            == (local_asr::DecodeProgress {
                completed: 1,
                total: 1,
            })
        {
            self.completed = 1;
            self.total = 1;
            self.remaining = Some(Duration::ZERO);
            return;
        }
        if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total {
            return;
        }
        if sample.completed <= self.completed || self.first.is_some_and(|(_, started)| at < started)
        {
            return;
        }
        let (first, started) = *self.first.get_or_insert((sample.completed, at));
        let elapsed = at.saturating_duration_since(started);
        let advanced = sample.completed - first;
        if advanced != 0 && elapsed >= Duration::from_millis(100) {
            let remaining =
                elapsed.as_secs_f64() * (sample.total - sample.completed) as f64 / advanced as f64;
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
    fn speaker_projection(&self) -> Option<utterlane_desktop::finalization::FinishingProjection> {
        self.progress
            .as_ref()
            .filter(|_| self.speaker_uses_live)?
            .live_speaker_projection()
    }

    fn kind(&self) -> Option<SpeechPassKind> {
        self.speech.as_ref().map(|(_, pass)| pass.projection().kind)
    }

    pub(in crate::app) fn title(&self) -> &'static str {
        if self.speaker.is_some() {
            "Labeling speakers"
        } else {
            self.kind().map_or("Transcribing", SpeechPassKind::title)
        }
    }

    pub(in crate::app) fn reason(&self) -> Option<&'static str> {
        self.kind().and_then(SpeechPassKind::reason)
    }

    pub(in crate::app) fn replay(&self) -> bool {
        self.kind().is_some_and(SpeechPassKind::is_replay)
    }

    pub(in crate::app) fn display(&self) -> FinishingDisplay {
        FinishingDisplay {
            fraction: self.fraction(),
            title: self.title(),
            reason: self.reason(),
            replay: self.replay(),
            measurement: self.measurement(false),
        }
    }

    fn remaining(&self) -> Option<Duration> {
        if let Some(speaker) = &self.speaker {
            self.speaker_projection()
                .map(|progress| progress.remaining)
                .or(speaker.remaining)
        } else if let Some((_, speech)) = &self.speech {
            speech.projection().remaining
        } else if self.fully_reused {
            Some(Duration::ZERO)
        } else {
            self.progress
                .as_ref()
                .map(|progress| progress.projection().remaining)
                .or(self.fallback.remaining)
        }
    }

    #[cfg(target_os = "linux")]
    pub(in crate::app) fn eta_seconds(&self) -> Option<u32> {
        self.remaining()
            .filter(|remaining| !remaining.is_zero())
            .map(|remaining| remaining.as_secs_f64().ceil().max(1.0) as u32)
    }

    pub(in crate::app) fn fraction(&self) -> Option<f64> {
        if let Some(speaker) = &self.speaker {
            self.speaker_projection()
                .map(|progress| progress.fraction)
                .or_else(|| speaker.fraction())
        } else if let Some((_, speech)) = &self.speech {
            Some(speech.projection().fraction)
        } else if self.fully_reused {
            Some(1.0)
        } else {
            self.progress
                .as_ref()
                .map(|progress| progress.projection().fraction)
                .or_else(|| self.fallback.fraction())
        }
    }

    pub(in crate::app) fn measurement(&self, compact: bool) -> String {
        let fraction = self.fraction().unwrap_or(0.0);
        match self.remaining() {
            _ if fraction >= 1.0 => "Finishing…".into(),
            Some(remaining) => eta_text(remaining, compact),
            None if fraction > 0.0 => if compact {
                "Estimating"
            } else {
                "Estimating…"
            }
            .into(),
            None => if compact {
                "No ETA"
            } else {
                "Time unavailable"
            }
            .into(),
        }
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
