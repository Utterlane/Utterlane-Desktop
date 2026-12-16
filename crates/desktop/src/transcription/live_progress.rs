use crate::finalization::{
    LiveSpeechContext, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
};
use local_asr::DecodeProgress;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Sole writer: the saved-audio finalizer and the ordered decoder callbacks it is waiting on.
pub(crate) struct LiveProgress {
    pub(super) context: LiveSpeechContext,
    observe: Box<dyn Fn(SpeechPassEvent) + Send + Sync>,
    attempt: AtomicU32,
    measured: AtomicBool,
}

impl LiveProgress {
    pub(crate) fn new(
        context: LiveSpeechContext,
        observe: impl Fn(SpeechPassEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            context,
            observe: Box::new(observe),
            attempt: AtomicU32::new(0),
            measured: AtomicBool::new(false),
        }
    }

    pub(crate) fn start(&self, kind: SpeechPassKind, frames: u64, sample_rate: u32) {
        let attempt = self.attempt.fetch_add(1, Ordering::Relaxed) + 1;
        self.measured.store(false, Ordering::Relaxed);
        (self.observe)(SpeechPassEvent {
            attempt,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind,
                frames,
                sample_rate,
                measured_audio_per_wall: self.context.measured_audio_per_wall,
            }),
        });
    }

    pub(crate) fn restart_if_measured(&self, kind: SpeechPassKind, frames: u64, sample_rate: u32) {
        if self.measured.load(Ordering::Relaxed) {
            self.start(kind, frames, sample_rate);
        }
    }

    pub(crate) fn advance(&self, sample: DecodeProgress) {
        let attempt = self.attempt.load(Ordering::Relaxed);
        if attempt != 0 && sample.completed > 0 && sample.completed <= sample.total {
            self.measured.store(true, Ordering::Relaxed);
            (self.observe)(SpeechPassEvent {
                attempt,
                update: SpeechPassUpdate::Decoder {
                    completed: sample.completed,
                    total: sample.total,
                },
            });
        }
    }

    pub(crate) fn finish_reuse(&self) {
        if self.attempt.load(Ordering::Relaxed) == 0 {
            (self.observe)(SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Reused,
            });
        } else {
            self.advance(DecodeProgress {
                completed: 1,
                total: 1,
            });
        }
    }
}

/// Forward events from a timed suffix decode without changing its word ownership or PCM coverage.
pub(crate) fn forward_timed_event(
    event: local_asr::DecodeEvent,
    live_progress: Option<&LiveProgress>,
    progress: Option<&(dyn Fn(super::JobProgress) + Send + Sync)>,
    frames: u64,
    sample_rate: u32,
) {
    match event {
        local_asr::DecodeEvent::Progress(sample) => {
            if let Some(live) = live_progress {
                if sample == DecodeProgress::RESET {
                    live.restart_if_measured(SpeechPassKind::Remainder, frames, sample_rate);
                } else {
                    live.advance(sample);
                }
            }
            if let Some(observe) = progress {
                observe(super::JobProgress::Decoder(sample));
            }
        }
        local_asr::DecodeEvent::Caption(caption) => {
            if let Some(observe) = progress {
                observe(super::JobProgress::Caption(caption));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_live_observer_starts_the_next_pass_before_its_first_sample() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(
            LiveSpeechContext {
                measured_audio_per_wall: Some(2.0),
                ..Default::default()
            },
            move |event| feed.lock().unwrap().push(event),
        );
        reporter.start(SpeechPassKind::Remainder, 200, 100);
        reporter.advance(DecodeProgress {
            completed: 3,
            total: 4,
        });
        reporter.start(SpeechPassKind::RemainderFailed, 2000, 100);
        reporter.restart_if_measured(SpeechPassKind::RemainderFailed, 2000, 100);
        reporter.advance(DecodeProgress {
            completed: 1,
            total: 4,
        });
        let events = events.lock().unwrap();
        assert_eq!(
            events.as_slice(),
            [
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Started(SavedSpeechPass {
                        kind: SpeechPassKind::Remainder,
                        frames: 200,
                        sample_rate: 100,
                        measured_audio_per_wall: Some(2.0),
                    })
                },
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Decoder {
                        completed: 3,
                        total: 4
                    }
                },
                SpeechPassEvent {
                    attempt: 2,
                    update: SpeechPassUpdate::Started(SavedSpeechPass {
                        kind: SpeechPassKind::RemainderFailed,
                        frames: 2000,
                        sample_rate: 100,
                        measured_audio_per_wall: Some(2.0),
                    })
                },
                SpeechPassEvent {
                    attempt: 2,
                    update: SpeechPassUpdate::Decoder {
                        completed: 1,
                        total: 4
                    }
                },
            ]
        );
    }

    #[test]
    fn complete_reuse_does_not_start_a_decode() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(LiveSpeechContext::default(), move |event| {
            feed.lock().unwrap().push(event)
        });
        reporter.finish_reuse();
        assert_eq!(
            events.lock().unwrap().as_slice(),
            [SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Reused,
            }]
        );
    }
}
