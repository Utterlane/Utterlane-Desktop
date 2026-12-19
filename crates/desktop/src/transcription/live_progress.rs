use crate::finalization::{
    LiveFinalizationDiagnostics, LiveSpeechContext, SavedSpeechPass, SpeechPassEvent,
    SpeechPassKind, SpeechPassUpdate,
};
use local_asr::DecodeProgress;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Sole writer: the saved-audio finalizer and the ordered decoder callbacks it is waiting on.
pub(crate) struct LiveProgress {
    pub(super) context: LiveSpeechContext,
    observe: Box<dyn Fn(SpeechPassEvent) + Send + Sync>,
    attempt: AtomicU32,
    active: AtomicBool,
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
            active: AtomicBool::new(false),
            measured: AtomicBool::new(false),
        }
    }

    pub(crate) fn start(&self, kind: SpeechPassKind, frames: u64, sample_rate: u32) {
        self.start_with_reused_suffix(kind, frames, sample_rate, 0);
    }

    pub(crate) fn start_with_reused_suffix(
        &self,
        kind: SpeechPassKind,
        frames: u64,
        sample_rate: u32,
        reused_suffix_frames: u64,
    ) {
        let attempt = self.attempt.fetch_add(1, Ordering::Relaxed) + 1;
        self.active.store(false, Ordering::Relaxed);
        self.measured.store(false, Ordering::Relaxed);
        (self.observe)(SpeechPassEvent {
            attempt,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind,
                frames,
                sample_rate,
                measured_audio_per_wall: self.context.measured_audio_per_wall,
                reused_suffix_frames,
            }),
        });
    }

    pub(crate) fn restart_if_measured(&self, kind: SpeechPassKind, frames: u64, sample_rate: u32) {
        self.restart_if_measured_with_reused_suffix(kind, frames, sample_rate, 0);
    }

    pub(crate) fn restart_if_measured_with_reused_suffix(
        &self,
        kind: SpeechPassKind,
        frames: u64,
        sample_rate: u32,
        reused_suffix_frames: u64,
    ) {
        if self.measured.load(Ordering::Relaxed) {
            self.start_with_reused_suffix(kind, frames, sample_rate, reused_suffix_frames);
        }
    }

    /// A streamed attempt that armed `Active` before failing must enter a fresh preparing attempt.
    /// `Started` leaves the new speech pass without a measurement origin, so WAV fallback
    /// preparation is untimed until the real decoder entry announces `Active` again. A measured
    /// failure already restarted through `RESET`; a stream that never armed `Active` needs no
    /// transition.
    pub(crate) fn restart_stream_fallback(&self, kind: SpeechPassKind, frames: u64, sample_rate: u32) {
        if self.active.load(Ordering::Relaxed) {
            self.start_with_reused_suffix(kind, frames, sample_rate, 0);
        }
    }

    /// Announced once per attempt when the decoder is entered, after preparation has finished.
    pub(crate) fn entered_decoder(&self) {
        let attempt = self.attempt.load(Ordering::Relaxed);
        if attempt != 0 && !self.active.swap(true, Ordering::Relaxed) {
            (self.observe)(SpeechPassEvent {
                attempt,
                update: SpeechPassUpdate::Active,
            });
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

    /// Publish bounded numeric diagnostics through the same ordered event stream as speech progress.
    pub(crate) fn diagnostics(&self, diagnostics: LiveFinalizationDiagnostics) {
        (self.observe)(SpeechPassEvent {
            attempt: self.attempt.load(Ordering::Relaxed),
            update: SpeechPassUpdate::Diagnostics(diagnostics),
        });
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

/// Forward events from one bounded repair window. Native slice counts become monotone owned
/// source frames across the whole repair pass. Decoder caption events are ignored: the repairer
/// publishes only already joined, boundary-validated text through its own verified callback.
pub(crate) fn forward_repair_event(
    event: local_asr::DecodeEvent,
    live_progress: Option<&LiveProgress>,
    progress: Option<&(dyn Fn(super::JobProgress) + Send + Sync)>,
    window: crate::live::RepairWindow,
    pass_frames: u64,
    sample_rate: u32,
    reused_suffix_frames: u64,
) {
    match event {
        local_asr::DecodeEvent::Progress(sample) => {
            if sample == DecodeProgress::RESET {
                if let Some(live) = live_progress {
                    live.restart_if_measured_with_reused_suffix(
                        SpeechPassKind::Remainder,
                        pass_frames,
                        sample_rate,
                        reused_suffix_frames,
                    );
                }
                if let Some(observe) = progress {
                    observe(super::JobProgress::Decoder(sample));
                }
            } else if sample.total > 0 && sample.completed <= sample.total {
                let span = window.owned_end.saturating_sub(window.owned_start);
                let mapped = window.owned_start.saturating_add(
                    (u128::from(sample.completed) * u128::from(span) / u128::from(sample.total)) as u64,
                );
                let mapped = DecodeProgress { completed: mapped.min(pass_frames), total: pass_frames };
                if let Some(live) = live_progress {
                    live.advance(mapped);
                }
                if let Some(observe) = progress {
                    observe(super::JobProgress::Decoder(mapped));
                }
            }
        }
        local_asr::DecodeEvent::Caption(_) => {}
    }
}

/// Project one window's native decoder share onto the global source frame clock.
pub(crate) fn map_stream_progress(
    sample: DecodeProgress,
    window: std::ops::Range<u64>,
    total_frames: u64,
) -> Option<DecodeProgress> {
    if sample.completed == 0
        || sample.total == 0
        || sample.completed > sample.total
        || window.start >= window.end
        || total_frames == 0
    {
        return None;
    }
    let window_frames = window.end.saturating_sub(window.start);
    let offset = (u128::from(sample.completed) * u128::from(window_frames)
        / u128::from(sample.total)) as u64;
    let completed = window
        .start
        .saturating_add(offset)
        .min(window.end)
        .min(total_frames);
    (completed > 0).then_some(DecodeProgress {
        completed,
        total: total_frames,
    })
}

/// Forward events from a timed suffix decode without changing its word ownership or PCM coverage.
#[cfg(test)]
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
                        reused_suffix_frames: 0,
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
                        reused_suffix_frames: 0,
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
    fn decoder_entry_is_announced_once_per_attempt_before_progress() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(
            LiveSpeechContext {
                measured_audio_per_wall: Some(2.0),
                ..Default::default()
            },
            move |event| feed.lock().unwrap().push(event),
        );
        reporter.entered_decoder();
        reporter.start(SpeechPassKind::UnsafeJoin, 1_000, 100);
        reporter.entered_decoder();
        reporter.entered_decoder();
        reporter.advance(DecodeProgress {
            completed: 1,
            total: 4,
        });
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[1].attempt, 1);
        assert_eq!(events[1].update, SpeechPassUpdate::Active);
        assert_eq!(
            events[2].update,
            SpeechPassUpdate::Decoder {
                completed: 1,
                total: 4
            }
        );
    }

    #[test]
    fn failed_stream_without_progress_restarts_preparing_attempt_until_decoder_entry() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(
            LiveSpeechContext {
                measured_audio_per_wall: Some(2.0),
                ..Default::default()
            },
            move |event| feed.lock().unwrap().push(event),
        );
        reporter.start(SpeechPassKind::UnsafeJoin, 1_000, 100);
        reporter.entered_decoder();
        reporter.restart_stream_fallback(SpeechPassKind::UnsafeJoin, 1_000, 100);
        {
            let events = events.lock().unwrap();
            assert_eq!(events.len(), 3, "fallback preparation announces no Active entry");
            assert!(matches!(events[0].update, SpeechPassUpdate::Started(_)));
            assert_eq!(events[1].attempt, 1);
            assert_eq!(events[1].update, SpeechPassUpdate::Active);
            assert_eq!(events[2].attempt, 2);
            assert!(matches!(events[2].update, SpeechPassUpdate::Started(_)));
        }
        reporter.entered_decoder();
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[3].attempt, 2);
        assert_eq!(events[3].update, SpeechPassUpdate::Active);
    }

    #[test]
    fn plan_unsuitable_stream_without_active_keeps_preparing_until_decoder_entry() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(
            LiveSpeechContext {
                measured_audio_per_wall: Some(2.0),
                ..Default::default()
            },
            move |event| feed.lock().unwrap().push(event),
        );
        reporter.start(SpeechPassKind::UnsafeJoin, 1_000, 100);
        reporter.restart_stream_fallback(SpeechPassKind::UnsafeJoin, 1_000, 100);
        assert_eq!(events.lock().unwrap().len(), 1, "no extra attempt before any Active");
        reporter.entered_decoder();
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].attempt, 1);
        assert_eq!(events[1].update, SpeechPassUpdate::Active);
    }

    #[test]
    fn reset_during_seam_repair_keeps_the_preserved_suffix_in_the_restarted_attempt() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(
            LiveSpeechContext {
                measured_audio_per_wall: Some(2.0),
                ..Default::default()
            },
            move |event| feed.lock().unwrap().push(event),
        );
        reporter.start_with_reused_suffix(SpeechPassKind::Remainder, 500, 100, 700);
        let window = crate::live::RepairWindow {
            first_frame: 0,
            owned_start: 0,
            owned_end: 500,
            input_frames: 500,
        };
        forward_repair_event(
            local_asr::DecodeEvent::Progress(DecodeProgress { completed: 1, total: 4 }),
            Some(&reporter),
            None,
            window,
            500,
            100,
            700,
        );
        forward_repair_event(
            local_asr::DecodeEvent::Progress(DecodeProgress::RESET),
            Some(&reporter),
            None,
            window,
            500,
            100,
            700,
        );
        assert_eq!(
            events.lock().unwrap().as_slice(),
            [
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Started(SavedSpeechPass {
                        kind: SpeechPassKind::Remainder,
                        frames: 500,
                        sample_rate: 100,
                        measured_audio_per_wall: Some(2.0),
                        reused_suffix_frames: 700,
                    }),
                },
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Decoder { completed: 125, total: 500 },
                },
                SpeechPassEvent {
                    attempt: 2,
                    update: SpeechPassUpdate::Started(SavedSpeechPass {
                        kind: SpeechPassKind::Remainder,
                        frames: 500,
                        sample_rate: 100,
                        measured_audio_per_wall: Some(2.0),
                        reused_suffix_frames: 700,
                    }),
                },
            ]
        );
    }

    #[test]
    fn multi_gap_repair_progress_maps_later_gap_windows_on_the_global_pass_clock() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(
            LiveSpeechContext {
                measured_audio_per_wall: Some(2.0),
                ..Default::default()
            },
            move |event| feed.lock().unwrap().push(event),
        );
        reporter.start_with_reused_suffix(SpeechPassKind::Remainder, 1_500, 100, 700);
        let window = crate::live::RepairWindow {
            first_frame: 0,
            owned_start: 1_000,
            owned_end: 1_500,
            input_frames: 500,
        };
        forward_repair_event(
            local_asr::DecodeEvent::Progress(DecodeProgress {
                completed: 1,
                total: 2,
            }),
            Some(&reporter),
            None,
            window,
            1_500,
            100,
            700,
        );
        forward_repair_event(
            local_asr::DecodeEvent::Progress(DecodeProgress::RESET),
            Some(&reporter),
            None,
            window,
            1_500,
            100,
            700,
        );
        let events = events.lock().unwrap();
        assert_eq!(
            events[1].update,
            SpeechPassUpdate::Decoder {
                completed: 1_250,
                total: 1_500
            },
            "a later disjoint gap must map onto its own global share of the repair pass"
        );
        assert!(matches!(
            events.last(),
            Some(SpeechPassEvent {
                attempt: 2,
                update: SpeechPassUpdate::Started(crate::finalization::SavedSpeechPass {
                    frames: 1_500,
                    reused_suffix_frames: 700,
                    ..
                })
            })
        ));
    }

    #[test]
    fn window_progress_maps_to_global_frames_and_rejects_invalid_samples() {
        assert_eq!(
            map_stream_progress(
                DecodeProgress { completed: 1, total: 4 },
                360..450,
                450,
            ),
            Some(DecodeProgress { completed: 382, total: 450 })
        );
        assert_eq!(
            map_stream_progress(
                DecodeProgress { completed: 4, total: 4 },
                360..450,
                450,
            ),
            Some(DecodeProgress { completed: 450, total: 450 })
        );
        for sample in [
            DecodeProgress::RESET,
            DecodeProgress { completed: 0, total: 4 },
            DecodeProgress { completed: 5, total: 4 },
            DecodeProgress { completed: 1, total: 0 },
        ] {
            assert_eq!(map_stream_progress(sample, 0..180, 450), None);
        }
        assert_eq!(
            map_stream_progress(DecodeProgress { completed: 1, total: 4 }, 10..10, 450),
            None
        );
    }

    #[test]
    fn diagnostics_event_uses_the_current_attempt_and_keeps_only_local_counters() {
        use crate::finalization::{
            LiveFinalizationDiagnostics, LiveJoinDiagnostics, LiveProofOutcome, ProofRejection,
            SpeechPassKind,
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let feed = events.clone();
        let reporter = LiveProgress::new(LiveSpeechContext::default(), move |event| {
            feed.lock().unwrap().push(event)
        });
        reporter.start(SpeechPassKind::Remainder, 500, 100);
        let diagnostic = LiveFinalizationDiagnostics {
            joins: LiveJoinDiagnostics {
                join_attempts: 3,
                join_conflicts: 1,
                join_conflict_no_shared: 1,
                safe_seam_candidates: 2,
                safe_seams_recorded: 1,
                safe_seam_rejected_words: 1,
                ..Default::default()
            },
            proof: LiveProofOutcome::UnsafeJoin,
            rejection: ProofRejection::QuietGuard,
            gap_count: 1,
            gap_frames: 250,
            gap_samples: 500,
            full_pass: Some(SpeechPassKind::UnsafeJoin),
        };
        reporter.diagnostics(diagnostic);
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].attempt, 1);
        assert_eq!(events[1].update, SpeechPassUpdate::Diagnostics(diagnostic));
        assert!(!format!("{diagnostic:?}").contains('/') && !format!("{diagnostic:?}").contains('\\'));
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
