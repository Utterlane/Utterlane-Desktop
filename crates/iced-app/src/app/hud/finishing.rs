use std::time::{Duration, Instant};
use utterlane_desktop::finalization::{
    FinishingPlan, FinishingProgress, SpeechPassEvent, SpeechPassKind, SpeechPassProgress,
    SpeechPassUpdate, estimate_expired, estimate_expiry,
};

#[cfg(test)]
mod tests {
    use super::*;
    use utterlane_desktop::finalization::{
        SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
    };

    #[test]
    fn plan_based_final_estimate_becomes_unavailable_at_five_seconds_and_recovers_immediately() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, StagePlan};
        let start = Instant::now();
        let plan = FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
            .with_final_asr(Some(StagePlan::from_seconds(7.0, 0.0, 2.0)));
        let mut finishing = Finishing::default();
        finishing.begin_at("take-stale".into(), "caption".into(), Some(plan), start);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.measurement_at(start, false), "≈ 4s left");
        assert_eq!(
            take.stale_deadline(start),
            Some(start + ESTIMATE_STALE_AFTER)
        );
        for age in [
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::from_secs(4),
            ESTIMATE_STALE_AFTER - Duration::from_nanos(1),
        ] {
            let at = start + age;
            assert!(!take.estimate_unavailable_at(at));
            assert_eq!(take.measurement_at(at, false), "≈ 4s left");
            assert_eq!(take.stale_deadline(at), Some(start + ESTIMATE_STALE_AFTER));
        }
        let expired = start + ESTIMATE_STALE_AFTER;
        let stale = finishing.visible(false).unwrap();
        assert!(stale.estimate_unavailable_at(expired));
        assert_eq!(stale.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(stale.measurement_at(expired, true), "Estimate unavailable");
        assert!(stale.fraction_at(expired).is_some(), "the measured fill stays");
        assert_eq!(stale.stale_deadline(expired), None);
        #[cfg(target_os = "linux")]
        assert_eq!(stale.eta_seconds_at(expired), None);
        assert!(finishing.visible(false).unwrap().display_at(expired).estimate_unavailable);
        assert_eq!(
            finishing.visible(false).unwrap().display_at(expired).measurement,
            "Estimate unavailable"
        );

        // Out-of-range or zero-completed samples never refresh an expired estimate.
        finishing.progress(
            "take-stale",
            local_asr::DecodeProgress { completed: 0, total: 100 },
            expired + Duration::from_secs(1),
        );
        finishing.progress(
            "take-stale",
            local_asr::DecodeProgress { completed: 101, total: 100 },
            expired + Duration::from_secs(1),
        );
        assert!(finishing.visible(false).unwrap().estimate_unavailable_at(expired + Duration::from_secs(1)));

        // Any fresh usable observation restores the estimate immediately.
        let fresh = expired + Duration::from_secs(3);
        finishing.progress(
            "take-stale",
            local_asr::DecodeProgress { completed: 50, total: 100 },
            fresh,
        );
        let recovered = finishing.visible(false).unwrap();
        assert!(!recovered.estimate_unavailable_at(fresh));
        assert_eq!(recovered.measurement_at(fresh, false), "≈ 2s left");
        assert_eq!(recovered.display_at(fresh).measurement, "≈ 2s left");
        assert_eq!(
            recovered.stale_deadline(fresh),
            Some(fresh + ESTIMATE_STALE_AFTER)
        );
        assert_eq!(
            recovered.measurement_at(fresh + ESTIMATE_STALE_AFTER - Duration::from_nanos(1), false),
            "≈ 2s left"
        );
        assert_eq!(
            recovered.measurement_at(fresh + ESTIMATE_STALE_AFTER, false),
            "Estimate unavailable"
        );

        // A reset opens a fresh measurement origin; confirmed completion is never stale.
        let reset = fresh + ESTIMATE_STALE_AFTER + Duration::from_secs(1);
        finishing.progress("take-stale", local_asr::DecodeProgress::RESET, reset);
        let reset_take = finishing.visible(false).unwrap();
        assert!(!reset_take.estimate_unavailable_at(reset));
        assert_eq!(reset_take.measurement_at(reset, false), "≈ 4s left");
        finishing.progress(
            "take-stale",
            local_asr::DecodeProgress { completed: 1, total: 1 },
            reset + Duration::from_millis(10),
        );
        let complete = finishing.visible(false).unwrap();
        assert_eq!(
            complete.measurement_at(reset + Duration::from_secs(300), false),
            "Finishing…"
        );
        assert!(!complete.estimate_unavailable_at(reset + Duration::from_secs(300)));
        assert_eq!(complete.stale_deadline(reset + Duration::from_secs(300)), None);
    }

    #[test]
    fn speech_pass_estimate_becomes_unavailable_and_recovers_before_or_at_completion() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "take-speech".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
                    .with_final_asr(Some(StagePlan::from_seconds(7.0, 0.0, 2.0))),
            ),
            start,
        );
        let start_pass = |kind| SpeechPassEvent {
            attempt: 1,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind,
                frames: 1_000,
                sample_rate: 100,
                measured_audio_per_wall: Some(2.0),
                reused_suffix_frames: 0,
            }),
        };
        finishing.speech("take-speech", start_pass(SpeechPassKind::Remainder), start);
        finishing.speech(
            "take-speech",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Active,
            },
            start,
        );
        let fresh = finishing.visible(false).unwrap();
        assert_eq!(fresh.measurement_at(start, false), "≈ 5s left");
        assert_eq!(
            fresh.stale_deadline(start),
            Some(start + ESTIMATE_STALE_AFTER)
        );
        assert_eq!(
            fresh.measurement_at(start + ESTIMATE_STALE_AFTER - Duration::from_nanos(1), false),
            "≈ 5s left"
        );
        let expired = start + ESTIMATE_STALE_AFTER;
        assert_eq!(
            finishing.visible(false).unwrap().measurement_at(expired, false),
            "Estimate unavailable"
        );
        assert_eq!(finishing.visible(false).unwrap().fraction_at(expired), Some(0.0));
        assert_eq!(finishing.visible(false).unwrap().stale_deadline(expired), None);

        let advanced = start + Duration::from_secs(7);
        finishing.speech(
            "take-speech",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 1, total: 4 },
            },
            advanced,
        );
        let recovered = finishing.visible(false).unwrap();
        assert!(!recovered.estimate_unavailable_at(advanced));
        assert!(recovered.measurement_at(advanced, false).starts_with("≈ "));
        assert_eq!(recovered.fraction_at(advanced), Some(0.25));
        assert_eq!(
            recovered.stale_deadline(advanced),
            Some(advanced + ESTIMATE_STALE_AFTER)
        );
        // A duplicate/non-advancing observation, zero total and wrong attempt do not refresh.
        for at in [
            advanced + ESTIMATE_STALE_AFTER + Duration::from_secs(1),
            advanced + ESTIMATE_STALE_AFTER + Duration::from_secs(2),
        ] {
            finishing.speech(
                "take-speech",
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Decoder { completed: 1, total: 4 },
                },
                at,
            );
            finishing.speech(
                "take-speech",
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Decoder { completed: 0, total: 0 },
                },
                at,
            );
            finishing.speech(
                "take-speech",
                SpeechPassEvent {
                    attempt: 0,
                    update: SpeechPassUpdate::Decoder { completed: 2, total: 4 },
                },
                at,
            );
            assert!(finishing.visible(false).unwrap().estimate_unavailable_at(at));
            assert_eq!(
                finishing.visible(false).unwrap().measurement_at(at, false),
                "Estimate unavailable"
            );
        }
        let restored = advanced + ESTIMATE_STALE_AFTER + Duration::from_secs(3);
        finishing.speech(
            "take-speech",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 2, total: 4 },
            },
            restored,
        );
        let recovered = finishing.visible(false).unwrap();
        assert!(!recovered.estimate_unavailable_at(restored));
        assert_eq!(recovered.fraction_at(restored), Some(0.5));
        assert_eq!(
            recovered.stale_deadline(restored),
            Some(restored + ESTIMATE_STALE_AFTER)
        );
        finishing.speech(
            "take-speech",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 4, total: 4 },
            },
            restored + Duration::from_secs(1),
        );
        let complete = finishing.visible(false).unwrap();
        assert_eq!(
            complete.measurement_at(restored + Duration::from_secs(100), false),
            "Finishing…"
        );
        assert!(!complete.estimate_unavailable_at(restored + Duration::from_secs(100)));
        assert_eq!(complete.stale_deadline(restored + Duration::from_secs(100)), None);
    }

    #[test]
    fn fallback_stale_keeps_fill_ignores_nonadvancing_samples_and_recovers_after_advance_or_reset() {
        use utterlane_desktop::finalization::ESTIMATE_STALE_AFTER;
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at("take-fallback".into(), String::new(), None, start);
        let first = local_asr::DecodeProgress { completed: 1, total: 4 };
        let second = local_asr::DecodeProgress { completed: 2, total: 4 };
        finishing.progress("take-fallback", first, start);
        assert_eq!(finishing.visible(false).unwrap().measurement_at(start, false), "Estimating…");
        finishing.progress("take-fallback", second, start + Duration::from_secs(4));
        let fresh = finishing.visible(false).unwrap();
        assert_eq!(fresh.measurement_at(start + Duration::from_secs(4), false), "≈ 8s left");
        assert_eq!(
            fresh.stale_deadline(start + Duration::from_secs(4)),
            Some(start + Duration::from_secs(4) + ESTIMATE_STALE_AFTER)
        );
        let expired = start + Duration::from_secs(4) + ESTIMATE_STALE_AFTER;
        assert!(!fresh.estimate_unavailable_at(expired - Duration::from_nanos(1)));
        assert!(fresh.estimate_unavailable_at(expired));
        let stale = finishing.visible(false).unwrap();
        assert_eq!(stale.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(stale.fraction_at(expired), Some(0.5));
        assert_eq!(stale.stale_deadline(expired), None);

        // Duplicate, zero-completed, out-of-range and earlier-clock samples do not refresh the stale pass.
        for sample in [
            second,
            local_asr::DecodeProgress { completed: 0, total: 4 },
            local_asr::DecodeProgress { completed: 5, total: 4 },
        ] {
            finishing.progress("take-fallback", sample, expired + Duration::from_secs(1));
        }
        finishing.progress("take-fallback", local_asr::DecodeProgress { completed: 2, total: 4 }, expired - Duration::from_secs(1));
        assert!(finishing.visible(false).unwrap().estimate_unavailable_at(expired + Duration::from_secs(1)));
        assert_eq!(
            finishing.visible(false).unwrap().measurement_at(expired + Duration::from_secs(1), false),
            "Estimate unavailable"
        );

        // An advancing valid sample restores the estimate immediately.
        let restored_at = expired + Duration::from_secs(2);
        finishing.progress("take-fallback", local_asr::DecodeProgress { completed: 3, total: 4 }, restored_at);
        let restored = finishing.visible(false).unwrap();
        assert!(!restored.estimate_unavailable_at(restored_at));
        assert_eq!(restored.fraction_at(restored_at), Some(0.75));
        assert_eq!(restored.stale_deadline(restored_at), Some(restored_at + ESTIMATE_STALE_AFTER));
        assert!(restored.measurement_at(restored_at, false).starts_with("≈ "));

        // RESET clears the fallen-through pass to Time unavailable, then a new attempt estimates again.
        let reset_at = restored_at + Duration::from_secs(1);
        finishing.progress("take-fallback", local_asr::DecodeProgress::RESET, reset_at);
        let reset = finishing.visible(false).unwrap();
        assert_eq!(reset.measurement_at(reset_at, false), "Time unavailable");
        assert!(!reset.estimate_unavailable_at(reset_at + ESTIMATE_STALE_AFTER * 10));
        assert_eq!(reset.stale_deadline(reset_at), None);
        finishing.progress("take-fallback", first, reset_at + Duration::from_secs(1));
        finishing.progress("take-fallback", second, reset_at + Duration::from_secs(3));
        let next = finishing.visible(false).unwrap();
        assert_eq!(next.measurement_at(reset_at + Duration::from_secs(3), false), "≈ 4s left");
        assert_eq!(
            next.stale_deadline(reset_at + Duration::from_secs(3)),
            Some(reset_at + Duration::from_secs(3) + ESTIMATE_STALE_AFTER)
        );
    }

    #[test]
    fn saved_audio_drain_updates_live_stage_without_completing_final_asr() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        let plan = FinishingPlan::new(
            100,
            StagePlan::from_seconds(60.0, 50.0, 2.0),
        )
        .with_final_asr(Some(StagePlan::from_seconds(10.0, 0.0, 2.0)));
        finishing.begin_at("take-drain".into(), String::new(), Some(plan), start);
        let drain_at = start + Duration::from_secs(1);
        finishing.live_drain(
            "take-drain",
            local_asr::DecodeProgress {
                completed: 50 * 100,
                total: 60 * 100,
            },
            drain_at,
        );
        let take = finishing.visible(false).unwrap();
        let fraction = take.fraction_at(drain_at).unwrap();
        assert!(
            (fraction - 25.0 / 35.0).abs() < 1e-6,
            "drain must only move the live stage: {fraction}"
        );
        assert_eq!(
            take.stale_deadline(drain_at),
            Some(start + ESTIMATE_STALE_AFTER)
        );
        assert!(take.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER));
        assert!(take.fraction_at(start + ESTIMATE_STALE_AFTER).unwrap() < 1.0);

        // Even a full captured-frame drain leaves the final decoder stage pending.
        let later = start + Duration::from_secs(2);
        finishing.live_drain(
            "take-drain",
            local_asr::DecodeProgress {
                completed: 60 * 100,
                total: 60 * 100,
            },
            later,
        );
        let take = finishing.visible(false).unwrap();
        assert!(take.fraction_at(later).unwrap() < 1.0);
        assert_eq!(
            take.stale_deadline(later),
            Some(later + ESTIMATE_STALE_AFTER)
        );
        assert!(!take.estimate_unavailable_at(later));
        assert!(take.estimate_unavailable_at(later + ESTIMATE_STALE_AFTER));

        // The actual final replay pass owns the display again with a full-frame ETA.
        let replay_at = later + Duration::from_secs(6);
        finishing.speech(
            "take-drain",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::UnsafeJoin,
                    frames: 60 * 100,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            replay_at,
        );
        let replay = finishing.visible(false).unwrap();
        assert_eq!(replay.fraction_at(replay_at), Some(0.0));
        assert_eq!(replay.measurement_at(replay_at, false), "≈ 30s left");
        assert_eq!(
            replay.reason(),
            Some("Reprocessing audio: live segments could not be joined reliably.")
        );

        // A plan-less take keeps its existing fallback progress path.
        let mut planless = Finishing::default();
        planless.begin_at("take-planless".into(), String::new(), None, start);
        planless.live_drain(
            "take-planless",
            local_asr::DecodeProgress { completed: 1, total: 4 },
            start,
        );
        planless.live_drain(
            "take-planless",
            local_asr::DecodeProgress { completed: 2, total: 4 },
            start + Duration::from_secs(4),
        );
        let take = planless.visible(false).unwrap();
        assert_eq!(take.measurement_at(start + Duration::from_secs(4), false), "≈ 8s left");
    }

    #[test]
    fn preparation_does_not_expire_speech_estimate_until_decoder_entry() {
        use utterlane_desktop::finalization::ESTIMATE_STALE_AFTER;
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at("take-prep".into(), String::new(), None, start);
        let started = SpeechPassEvent {
            attempt: 1,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind: SpeechPassKind::UnsafeJoin,
                frames: 1_000,
                sample_rate: 100,
                measured_audio_per_wall: Some(2.0),
                reused_suffix_frames: 0,
            }),
        };
        finishing.speech("take-prep", started, start);
        let preparing = start + Duration::from_secs(6);
        let take = finishing.visible(false).unwrap();
        assert!(!take.estimate_unavailable_at(preparing));
        assert_eq!(take.measurement_at(preparing, false), "≈ 5s left");
        assert_eq!(take.stale_deadline(preparing), None);

        finishing.speech(
            "take-prep",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Active,
            },
            preparing,
        );
        let active = finishing.visible(false).unwrap();
        let expired = preparing + ESTIMATE_STALE_AFTER;
        assert_eq!(active.stale_deadline(preparing), Some(expired));
        assert!(!active.estimate_unavailable_at(expired - Duration::from_nanos(1)));
        assert!(active.estimate_unavailable_at(expired));
        assert_eq!(active.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(active.fraction_at(expired), Some(0.0));
        assert_eq!(active.stale_deadline(expired), None);
        // A wrong attempt cannot arm the current pass, and a new attempt starts preparing again.
        finishing.speech(
            "take-prep",
            SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Active,
            },
            expired,
        );
        assert!(finishing.visible(false).unwrap().estimate_unavailable_at(expired));
        finishing.speech(
            "take-prep",
            SpeechPassEvent {
                attempt: 2,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::UnsafeJoin,
                    frames: 1_000,
                    sample_rate: 100,
                    measured_audio_per_wall: Some(2.0),
                    reused_suffix_frames: 0,
                }),
            },
            expired + Duration::from_secs(1),
        );
        assert!(!finishing
            .visible(false)
            .unwrap()
            .estimate_unavailable_at(expired + Duration::from_secs(2)));
    }

    #[test]
    fn fallback_planless_total_zero_and_speaker_only_states_keep_their_existing_text() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, StagePlan};
        let start = Instant::now();
        let mut fallback = Finishing::default();
        fallback.begin_at("take-fallback".into(), String::new(), None, start);
        fallback.progress("take-fallback", local_asr::DecodeProgress { completed: 1, total: 4 }, start);
        assert_eq!(fallback.visible(false).unwrap().measurement_at(start, false), "Estimating…");
        let fresh = start + Duration::from_secs(4);
        fallback.progress(
            "take-fallback",
            local_asr::DecodeProgress { completed: 2, total: 4 },
            fresh,
        );
        let take = fallback.visible(false).unwrap();
        assert_eq!(take.measurement_at(fresh, false), "≈ 8s left");
        assert_eq!(take.fraction_at(fresh), Some(0.5));
        assert_eq!(take.stale_deadline(fresh), Some(fresh + ESTIMATE_STALE_AFTER));
        assert!(!take.estimate_unavailable_at(fresh + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)));
        let expired = fresh + ESTIMATE_STALE_AFTER;
        assert!(take.estimate_unavailable_at(start + Duration::from_secs(600)));
        assert_eq!(take.stale_deadline(start + Duration::from_secs(600)), None);
        assert!(take.estimate_unavailable_at(expired));
        assert_eq!(take.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(take.measurement_at(expired, true), "Estimate unavailable");
        assert_eq!(take.fraction_at(expired), Some(0.5), "measured fill survives");
        assert_eq!(take.stale_deadline(expired), None);

        let mut planless_speaker = Finishing::default();
        planless_speaker.begin_at("take-speaker-zero".into(), String::new(), None, start);
        planless_speaker.speaker_started("take-speaker-zero");
        planless_speaker.speaker_progress("take-speaker-zero", 16_000, 0, start);
        let take = planless_speaker.visible(false).unwrap();
        assert_eq!(take.fraction_at(start), None);
        assert_eq!(take.measurement_at(start, false), "Time unavailable");
        assert_eq!(take.measurement_at(start + Duration::from_secs(600), false), "Time unavailable");
        assert!(!take.estimate_unavailable_at(start + Duration::from_secs(600)));
        assert_eq!(take.stale_deadline(start + Duration::from_secs(600)), None);

        let mut speaker_only = Finishing::default();
        speaker_only.begin_at(
            "take-speaker-plan".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
                    .with_final_speakers(Some(StagePlan::from_seconds(20.0, 0.0, 1.0))),
            ),
            start,
        );
        let take = speaker_only.visible(false).unwrap();
        assert_eq!(take.measurement_at(start, false), "≈ 20s left");
        let expired = start + ESTIMATE_STALE_AFTER;
        assert_eq!(take.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(take.measurement_at(expired + Duration::from_secs(595), false), "Estimate unavailable");
        assert!(take.estimate_unavailable_at(expired + Duration::from_secs(595)));
        assert!(take.fraction_at(expired + Duration::from_secs(595)).is_some());
        assert_eq!(take.stale_deadline(expired + Duration::from_secs(595)), None);

        let mut reused = Finishing::default();
        reused.begin_at(
            "take-reused".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
                    .with_live_speakers(Some(StagePlan::from_seconds(10.0, 5.0, 2.0))),
            ),
            start,
        );
        reused.speech(
            "take-reused",
            SpeechPassEvent {
                attempt: 0,
                update: SpeechPassUpdate::Reused,
            },
            start,
        );
        reused.speaker_started_at("take-reused", start);
        reused.speaker_progress("take-reused", 16_000, 0, start);
        let take = reused.visible(false).unwrap();
        assert_eq!(take.title(), "Labeling speakers");
        assert!(take.measurement_at(start, false).starts_with("≈ "));
        let expired = start + ESTIMATE_STALE_AFTER;
        assert_eq!(take.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(take.measurement_at(start + Duration::from_secs(600), false), "Estimate unavailable");
        assert!(take.estimate_unavailable_at(start + Duration::from_secs(600)));
        assert_eq!(take.fraction_at(start + Duration::from_secs(600)), Some(0.5));
        assert_eq!(take.stale_deadline(start + Duration::from_secs(600)), None);
    }

    #[test]
    fn final_speakers_keep_the_reserved_stage_before_the_first_sample() {
        use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
        let start = Instant::now();
        let plan = FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
            .with_final_speakers(Some(StagePlan::from_seconds(20.0, 0.0, 1.0)));
        let mut finishing = Finishing::default();
        finishing.begin_at("meeting".into(), String::new(), Some(plan), start);
        finishing.speaker_started("meeting");
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.title(), "Labeling speakers");
        assert!((take.fraction_at(start).unwrap() - 0.2).abs() < 0.001);
        assert_eq!(take.measurement_at(start, false), "≈ 20s left");

        let half = start + Duration::from_secs(2);
        finishing.speaker_progress("meeting", 10 * 100, 20 * 100, half);
        let take = finishing.visible(false).unwrap();
        assert!((take.fraction_at(half).unwrap() - 0.6).abs() < 0.001);
        assert_eq!(take.measurement_at(half, false), "≈ 10s left");
        finishing.speaker_progress("meeting", 20 * 100, 20 * 100, start + Duration::from_secs(4));
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction_at(start + Duration::from_secs(4)), Some(1.0));
        assert_eq!(take.measurement_at(start + Duration::from_secs(4), false), "Finishing…");
    }

    #[test]
    fn live_speaker_snapshot_slower_rate_updates_the_projection() {
        use utterlane_desktop::finalization::StagePlan;
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "meeting".into(),
            String::new(),
            Some(
                FinishingPlan::new(16_000, StagePlan::from_seconds(20.0, 20.0, 4.0))
                    .with_live_speakers(Some(StagePlan::from_seconds(20.0, 5.0, 2.0))),
            ),
            start,
        );
        finishing.speech(
            "meeting",
            SpeechPassEvent { attempt: 0, update: SpeechPassUpdate::Reused },
            start,
        );
        finishing.speaker_started("meeting");
        finishing.speaker_progress("meeting", 160_000, 0, start);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction_at(start), Some(0.5));
        assert_eq!(take.measurement_at(start, false), "≈ 5s left");
        finishing.live_speaker("meeting", 160_000, 1.0, false, start + Duration::from_secs(1));
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction_at(start + Duration::from_secs(1)), Some(0.5));
        assert_eq!(take.measurement_at(start + Duration::from_secs(1), false), "≈ 10s left");
    }

    #[test]
    fn speaker_only_plan_becomes_stale_at_five_seconds_with_fill_and_restores() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "take-speaker".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
                    .with_final_speakers(Some(StagePlan::from_seconds(20.0, 0.0, 1.0))),
            ),
            start,
        );
        finishing.speaker_started_at("take-speaker", start);
        let take = finishing.visible(false).unwrap();
        let fill = take.fraction_at(start).unwrap();
        assert!((fill - 0.2).abs() < 0.001);
        assert_eq!(take.measurement_at(start, false), "≈ 20s left");
        assert_eq!(take.stale_deadline(start), Some(start + ESTIMATE_STALE_AFTER));
        let expired = start + ESTIMATE_STALE_AFTER;
        assert!(!take.estimate_unavailable_at(expired - Duration::from_nanos(1)));
        assert!(take.estimate_unavailable_at(expired));
        assert_eq!(take.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(take.fraction_at(expired), Some(fill));
        assert_eq!(take.stale_deadline(expired), None);

        let fresh = expired + Duration::from_secs(2);
        finishing.speaker_progress("take-speaker", 10 * 100, 20 * 100, fresh);
        let take = finishing.visible(false).unwrap();
        assert!(!take.estimate_unavailable_at(fresh));
        assert!(take.measurement_at(fresh, false).starts_with("≈ "));
        assert_eq!(take.stale_deadline(fresh), Some(fresh + ESTIMATE_STALE_AFTER));
        assert!(take.fraction_at(fresh).unwrap() > fill);
    }

    #[test]
    fn live_speaker_drain_expires_after_five_seconds_and_restores_on_new_snapshot() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "meeting".into(),
            String::new(),
            Some(
                FinishingPlan::new(16_000, StagePlan::from_seconds(20.0, 20.0, 4.0))
                    .with_live_speakers(Some(StagePlan::from_seconds(20.0, 5.0, 2.0))),
            ),
            start,
        );
        finishing.speech(
            "meeting",
            SpeechPassEvent { attempt: 0, update: SpeechPassUpdate::Reused },
            start,
        );
        finishing.speaker_started_at("meeting", start);
        finishing.speaker_progress("meeting", 160_000, 0, start);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction_at(start), Some(0.5));
        assert_eq!(take.measurement_at(start, false), "≈ 5s left");
        assert_eq!(take.stale_deadline(start), Some(start + ESTIMATE_STALE_AFTER));
        let expired = start + ESTIMATE_STALE_AFTER;
        assert!(!take.estimate_unavailable_at(expired - Duration::from_nanos(1)));
        assert!(take.estimate_unavailable_at(expired));
        let stale = finishing.visible(false).unwrap();
        assert_eq!(stale.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(stale.fraction_at(expired), Some(0.5));
        assert_eq!(stale.stale_deadline(expired), None);

        // Repeating the same completed count does not refresh the stale estimate.
        finishing.speaker_progress("meeting", 160_000, 0, expired + Duration::from_secs(1));
        assert!(finishing.visible(false).unwrap().estimate_unavailable_at(expired + Duration::from_secs(1)));

        // A changed current-rate snapshot restores the estimate with the slower projection.
        let restored_by_rate = expired + Duration::from_secs(2);
        finishing.live_speaker("meeting", 160_000, 1.0, false, restored_by_rate);
        let restored = finishing.visible(false).unwrap();
        assert!(!restored.estimate_unavailable_at(restored_by_rate));
        assert_eq!(restored.fraction_at(restored_by_rate), Some(0.5));
        assert_eq!(restored.measurement_at(restored_by_rate, false), "≈ 10s left");
        assert_eq!(
            restored.stale_deadline(restored_by_rate),
            Some(restored_by_rate + ESTIMATE_STALE_AFTER)
        );

        // Advancing live completion also refreshes the estimate.
        let next_expired = restored_by_rate + ESTIMATE_STALE_AFTER;
        assert!(finishing.visible(false).unwrap().estimate_unavailable_at(next_expired));
        let restored_by_progress = next_expired + Duration::from_secs(1);
        finishing.speaker_progress("meeting", 240_000, 0, restored_by_progress);
        let restored = finishing.visible(false).unwrap();
        assert!(!restored.estimate_unavailable_at(restored_by_progress));
        assert_eq!(restored.fraction_at(restored_by_progress), Some(0.75));
        assert_eq!(restored.measurement_at(restored_by_progress, false), "≈ 5s left");
    }

    #[test]
    fn finishing_phase_after_complete_speaker_progress_stays_finishing_without_eta() {
        use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "take-finish".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
                    .with_final_speakers(Some(StagePlan::from_seconds(10.0, 0.0, 1.0))),
            ),
            start,
        );
        finishing.speaker_started_at("take-finish", start);
        finishing.speaker_progress("take-finish", 1010, 1010, start + Duration::from_secs(1));
        let later = start + Duration::from_secs(10);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction_at(later), Some(1.0));
        assert_eq!(take.measurement_at(later, false), "Finishing…");
        assert!(!take.estimate_unavailable_at(later));
        assert_eq!(take.stale_deadline(later), None);
    }

    #[test]
    fn live_speaker_finishing_snapshot_shows_finishing_without_eta() {
        use utterlane_desktop::finalization::StagePlan;
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "meeting".into(),
            String::new(),
            Some(
                FinishingPlan::new(16_000, StagePlan::from_seconds(20.0, 20.0, 4.0))
                    .with_live_speakers(Some(StagePlan::from_seconds(20.0, 5.0, 2.0))),
            ),
            start,
        );
        finishing.speech(
            "meeting",
            SpeechPassEvent { attempt: 0, update: SpeechPassUpdate::Reused },
            start,
        );
        finishing.speaker_started_at("meeting", start);
        finishing.speaker_progress("meeting", 160_000, 0, start);
        finishing.live_speaker("meeting", 160_000, 2.0, true, start + Duration::from_secs(1));
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.title(), "Labeling speakers");
        assert_eq!(take.fraction_at(start + Duration::from_secs(1)), Some(1.0));
        assert_eq!(take.measurement_at(start + Duration::from_secs(1), false), "Finishing…");
        assert!(!take.estimate_unavailable_at(start + Duration::from_secs(10)));
        assert_eq!(take.stale_deadline(start + Duration::from_secs(1)), None);
    }

    #[test]
    fn speaker_stage_after_completed_speech_pass_ignores_old_decoder_plan_staleness() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "take-review".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(10.0, 10.0, 2.0))
                    .with_final_asr(Some(StagePlan::from_seconds(10.0, 0.0, 2.0)))
                    .with_final_speakers(Some(StagePlan::from_seconds(20.0, 0.0, 1.0))),
            ),
            start,
        );
        let pass = |attempt| SpeechPassEvent {
            attempt,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind: SpeechPassKind::Remainder,
                frames: 1_000,
                sample_rate: 100,
                measured_audio_per_wall: Some(2.0),
                reused_suffix_frames: 0,
            }),
        };
        finishing.speech("take-review", pass(1), start);
        finishing.speech(
            "take-review",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 5, total: 10 },
            },
            start + Duration::from_secs(1),
        );
        finishing.speech(
            "take-review",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder { completed: 10, total: 10 },
            },
            start + Duration::from_secs(2),
        );
        let speaker_at = start + Duration::from_secs(2);
        finishing.speaker_started_at("take-review", speaker_at);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.title(), "Labeling speakers");
        assert!((take.fraction_at(speaker_at).unwrap() - 1.0 / 3.0).abs() < 0.001);
        assert_eq!(take.measurement_at(speaker_at, false), "≈ 20s left");
        assert_eq!(
            take.stale_deadline(speaker_at),
            Some(speaker_at + ESTIMATE_STALE_AFTER)
        );

        let half = start + Duration::from_secs(4);
        finishing.speaker_progress("take-review", 10 * 100, 20 * 100, half);
        let take = finishing.visible(false).unwrap();
        assert!((take.fraction_at(half).unwrap() - 2.0 / 3.0).abs() < 0.001);
        assert_eq!(take.measurement_at(half, false), "≈ 10s left");
        assert_eq!(take.stale_deadline(half), Some(half + ESTIMATE_STALE_AFTER));
        // The old speech-plan origin was at +0 and expired at +5; fresh speaker progress
        // keeps the estimate healthy beyond that old decoder timestamp.
        let after_old_speech = start + Duration::from_secs(7);
        assert!(!take.estimate_unavailable_at(after_old_speech));
        assert_eq!(take.measurement_at(after_old_speech, false), "≈ 10s left");
        assert_eq!(
            take.stale_deadline(after_old_speech),
            Some(half + ESTIMATE_STALE_AFTER)
        );
        let stale = half + ESTIMATE_STALE_AFTER;
        let stale_take = finishing.visible(false).unwrap();
        assert!(stale_take.estimate_unavailable_at(stale));
        assert_eq!(stale_take.measurement_at(stale, false), "Estimate unavailable");
        let retained = stale_take.fraction_at(stale).unwrap();

        let fresh = start + Duration::from_secs(10);
        finishing.speaker_progress("take-review", 15 * 100, 20 * 100, fresh);
        let take = finishing.visible(false).unwrap();
        assert!(!take.estimate_unavailable_at(fresh));
        assert!(take.fraction_at(fresh).unwrap() > retained);
        assert!(take.measurement_at(fresh, false).starts_with("≈ "));
        assert!(take.measurement_at(fresh, false).ends_with(" left"));
        assert_eq!(take.stale_deadline(fresh), Some(fresh + ESTIMATE_STALE_AFTER));
        assert!(retained > 0.0);
    }

    #[test]
    fn finishing_live_speakers_arms_final_speaker_stale_clock_from_finishing_observation() {
        use utterlane_desktop::finalization::{ESTIMATE_STALE_AFTER, FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "meeting".into(),
            String::new(),
            Some(
                FinishingPlan::new(16_000, StagePlan::from_seconds(20.0, 20.0, 4.0))
                    .with_live_speakers(Some(StagePlan::from_seconds(20.0, 5.0, 2.0)))
                    .with_final_speakers(Some(StagePlan::from_seconds(20.0, 0.0, 1.0))),
            ),
            start,
        );
        let live_at = start + Duration::from_secs(4);
        finishing.live_speaker("meeting", 160_000, 2.0, false, live_at);
        let finish_at = start + Duration::from_secs(6);
        finishing.live_speaker("meeting", 160_000, 2.0, true, finish_at);
        let take = finishing.visible(false).unwrap();
        assert!(!take.estimate_unavailable_at(finish_at));
        assert!(take.measurement_at(finish_at, false).starts_with("≈ "));
        assert!(take.fraction_at(finish_at).is_some());
        assert_eq!(
            take.stale_deadline(finish_at),
            Some(finish_at + ESTIMATE_STALE_AFTER)
        );
        assert!(take.estimate_unavailable_at(finish_at + ESTIMATE_STALE_AFTER));
    }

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
        finishing.live_speaker("meeting", 80_000, 2.0, false, Instant::now());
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
                reused_suffix_frames: 0,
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

    #[test]
    fn streamed_fallback_preparation_is_untimed_until_real_decoder_entry() {
        use utterlane_desktop::finalization::ESTIMATE_STALE_AFTER;
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at("take-stream-fallback".into(), String::new(), None, start);
        let pass = |attempt, frames| SpeechPassEvent {
            attempt,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind: SpeechPassKind::UnsafeJoin,
                frames,
                sample_rate: 100,
                measured_audio_per_wall: Some(2.0),
                reused_suffix_frames: 0,
            }),
        };
        finishing.speech("take-stream-fallback", pass(1, 1_000), start);
        finishing.speech(
            "take-stream-fallback",
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Active,
            },
            start,
        );
        // The abandoned streamed attempt restarts as preparing work; its origin is untimed.
        finishing.speech(
            "take-stream-fallback",
            pass(2, 1_000),
            start + Duration::from_secs(1),
        );
        let preparing = start + Duration::from_secs(8);
        let take = finishing.visible(false).unwrap();
        assert!(!take.estimate_unavailable_at(preparing));
        assert_eq!(take.stale_deadline(preparing), None);
        assert_eq!(take.fraction_at(preparing), Some(0.0));
        assert_eq!(take.measurement_at(preparing, false), "≈ 5s left");

        // The real WAV fallback decoder entry arms the inclusive five-second expiry.
        finishing.speech(
            "take-stream-fallback",
            SpeechPassEvent {
                attempt: 2,
                update: SpeechPassUpdate::Active,
            },
            preparing,
        );
        let expired = preparing + ESTIMATE_STALE_AFTER;
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.stale_deadline(preparing), Some(expired));
        assert!(!take.estimate_unavailable_at(expired - Duration::from_nanos(1)));
        assert!(take.estimate_unavailable_at(expired));
        assert_eq!(take.measurement_at(expired, false), "Estimate unavailable");
        assert_eq!(take.fraction_at(expired), Some(0.0));
    }

    #[test]
    fn strategy_change_replaces_the_plan_tail_with_the_actual_speech_pass_span() {
        use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "take-strategy".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(60.0, 60.0, 2.0))
                    .with_final_asr(Some(StagePlan::from_seconds(10.0, 0.0, 2.0))),
            ),
            start,
        );
        let planned = finishing.visible(false).unwrap();
        assert_eq!(planned.measurement_at(start, false), "≈ 5s left");
        let pass = SpeechPassEvent {
            attempt: 1,
            update: SpeechPassUpdate::Started(SavedSpeechPass {
                kind: SpeechPassKind::UnsafeJoin,
                frames: 6_000,
                sample_rate: 100,
                measured_audio_per_wall: Some(2.0),
                reused_suffix_frames: 0,
            }),
        };
        finishing.speech("take-strategy", pass, start);
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction_at(start), Some(0.0));
        assert_eq!(take.measurement_at(start, false), "≈ 30s left");
        let plan = take.progress.as_ref().unwrap().projection();
        assert_eq!(plan.remaining, Duration::from_secs(30));
        assert!((plan.fraction - 0.5).abs() < 0.001, "{plan:?}");
    }

    #[test]
    fn empty_plan_shows_time_unavailable_without_pending_or_finishing() {
        use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
        let start = Instant::now();
        let mut finishing = Finishing::default();
        finishing.begin_at(
            "take-empty".into(),
            String::new(),
            Some(
                FinishingPlan::new(100, StagePlan::from_seconds(0.0, 0.0, 1.0))
                    .with_final_asr(Some(StagePlan::from_seconds(0.0, 0.0, 1.0))),
            ),
            start,
        );
        let take = finishing.visible(false).unwrap();
        assert_eq!(take.fraction_at(start), None);
        assert_eq!(take.measurement_at(start, false), "Time unavailable");
        assert_eq!(take.display_at(start).fraction, None);
        assert!(!take.estimate_unavailable_at(start + Duration::from_secs(600)));
        assert_eq!(take.stale_deadline(start + Duration::from_secs(600)), None);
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
    pub(crate) estimate_unavailable: bool,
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
    last_measurement: Option<Instant>,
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
        self.begin_at(id, caption, plan, Instant::now());
    }

    pub(in crate::app) fn begin_at(
        &mut self,
        id: String,
        caption: String,
        plan: Option<FinishingPlan>,
        at: Instant,
    ) {
        let at = at.min(Instant::now());
        self.0 = Some(Take {
            id,
            caption,
            progress: plan.map(|plan| FinishingProgress::new_at(plan, at)),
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
            // Preserve a same-total retry's planned span; a replacement total arrives with its own stage update.
            progress.reset_final_asr_at(0, at);
            return;
        }
        if sample
            == (local_asr::DecodeProgress {
                completed: 1,
                total: 1,
            })
        {
            progress.finish_final_asr_at(at);
            return;
        }
        if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total {
            return;
        }
        // Decoder progress can be native slices or mapped source frames; both describe a share.
        progress.observe_final_asr_fraction(sample.completed, sample.total, at);
    }

    pub(in crate::app) fn live_drain(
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
        if let Some(progress) = &mut take.progress {
            progress.observe_live_drain(sample.completed, sample.total, at);
        } else {
            take.fallback.progress(sample, at);
        }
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
                if let Some(progress) = &mut take.progress {
                    // The saved-audio pass is the actual remaining decoder stage: live work has
                    // ended and the new pass span replaces (never adds to) the planned tail.
                    progress.finish_live();
                    progress.replace_final_asr_with_rate(
                        pass.frames,
                        at,
                        pass.measured_audio_per_wall,
                    );
                }
                take.speech = Some((event.attempt, SpeechPassProgress::new(pass)));
            }
            SpeechPassUpdate::Active => {
                if let Some((attempt, pass)) = &mut take.speech
                    && *attempt == event.attempt
                {
                    pass.active_at(at);
                }
            }
            SpeechPassUpdate::Decoder { completed, total } => {
                let mut completed_now = false;
                if let Some((attempt, pass)) = &mut take.speech
                    && *attempt == event.attempt
                {
                    let was_complete = pass.projection().fraction >= 1.0;
                    pass.observe(completed, total, at);
                    completed_now = !was_complete && pass.projection().fraction >= 1.0;
                }
                if completed_now
                    && let Some(progress) = &mut take.progress
                {
                    // Keep the frozen plan's decoder stage synchronized with the accepted speech
                    // pass so entering speaker presentation cannot resurrect an unfinished tail.
                    progress.finish_final_asr_at(at);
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
        if self.0.as_ref().is_some_and(|take| take.id == id && take.speaker.is_none()) {
            self.speaker_started_at(id, at);
        }
        if let Some(take) = self.0.as_mut().filter(|take| take.id == id)
            && let Some(speaker) = &mut take.speaker
        {
            if total == 0 {
                if let Some(progress) = &mut take.progress {
                    take.speaker_uses_live = progress.has_live_speakers();
                    progress.observe_live_speakers_at(completed, at);
                }
            } else if let Some(progress) = &mut take.progress
                && progress.has_final_speakers()
            {
                take.speaker_uses_live = false;
                progress.observe_final_speakers(completed, total, at);
            } else {
                take.speaker_uses_live = false;
                speaker.progress(local_asr::DecodeProgress { completed, total }, at);
            }
        }
    }

    #[cfg(test)]
    pub(in crate::app) fn speaker_started(&mut self, id: &str) {
        self.speaker_started_at(id, Instant::now());
    }

    pub(in crate::app) fn speaker_started_at(&mut self, id: &str, at: Instant) {
        if let Some(take) = self.0.as_mut().filter(|take| take.id == id) {
            take.speech = None;
            take.speaker.get_or_insert_with(Fallback::default);
            let speaker_uses_live = take
                .progress
                .as_ref()
                .is_some_and(|progress| progress.has_live_speakers() && !progress.has_final_speakers());
            take.speaker_uses_live = speaker_uses_live;
            if let Some(progress) = &mut take.progress {
                if !speaker_uses_live {
                    // Entering planned/final speaker presentation retires the decoder and live
                    // stages from the plan so only the speaker stage can expire or supply ETA.
                    progress.finish_live();
                    progress.finish_final_asr_at(at);
                }
                progress.start_speakers(at);
            }
        }
    }

    /// The live speaker follower reports its 16 kHz clock and current throughput. It never waits for the worker.
    pub(in crate::app) fn live_speaker(
        &mut self,
        id: &str,
        completed_frames: u64,
        audio_per_wall: f64,
        finishing: bool,
        at: Instant,
    ) {
        if let Some(progress) = self
            .0
            .as_mut()
            .filter(|take| take.id == id)
            .and_then(|take| take.progress.as_mut())
        {
            progress.observe_live_speaker_snapshot(completed_frames, audio_per_wall, at);
            if finishing {
                progress.finish_live_speakers(at);
            }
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
            self.last_measurement = Some(at);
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
            self.last_measurement = Some(at);
            return;
        }
        if sample.completed == 0 || sample.total == 0 || sample.completed > sample.total {
            return;
        }
        if sample.completed <= self.completed
            || self.first.is_some_and(|(_, started)| at < started)
            || self.last_measurement.is_some_and(|previous| at < previous)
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
        self.last_measurement = Some(at);
    }

    fn fraction(&self) -> Option<f64> {
        (self.total > 0).then(|| self.completed as f64 / self.total as f64)
    }

    fn estimate_unavailable_at(&self, now: Instant) -> bool {
        self.fraction().is_some_and(|fraction| fraction < 1.0)
            && self.remaining.is_some()
            && self
                .last_measurement
                .is_some_and(|at| estimate_expired(at, now))
    }

    fn stale_at(&self) -> Option<Instant> {
        (self.fraction().is_some_and(|fraction| fraction < 1.0) && self.remaining.is_some())
            .then_some(self.last_measurement)
            .flatten()
            .and_then(estimate_expiry)
    }

    fn remaining_at(&self, now: Instant) -> Option<Duration> {
        (!self.estimate_unavailable_at(now))
            .then_some(self.remaining)
            .flatten()
    }
}

impl Take {
    fn speaker_projection(&self) -> Option<utterlane_desktop::finalization::FinishingProjection> {
        self.progress
            .as_ref()
            .filter(|_| self.speaker_uses_live)?
            .live_speaker_projection()
    }

    fn uses_planned_final_speakers(&self) -> bool {
        self.speaker.is_some()
            && !self.speaker_uses_live
            && self
                .progress
                .as_ref()
                .is_some_and(FinishingProgress::has_final_speakers)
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

    pub(in crate::app) fn display_at(&self, now: Instant) -> FinishingDisplay {
        FinishingDisplay {
            fraction: self.fraction_at(now),
            title: self.title(),
            reason: self.reason(),
            replay: self.replay(),
            measurement: self.measurement_at(now, false),
            estimate_unavailable: self.estimate_unavailable_at(now),
        }
    }

    /// True while the owning tracker, speaker stage or plan-less fallback has a stale estimate.
    /// A plan-less total=0 speaker drain has no denominator and remains Time unavailable.
    pub(in crate::app) fn estimate_unavailable_at(&self, now: Instant) -> bool {
        if self.speaker.is_some() {
            if self.speaker_uses_live
                && self.progress.as_ref().is_some_and(FinishingProgress::has_live_speakers)
            {
                return self.progress.as_ref().is_some_and(|progress| progress.estimate_unavailable_at(now));
            }
            if self.uses_planned_final_speakers() {
                return self.progress.as_ref().is_some_and(|progress| progress.estimate_unavailable_at(now));
            }
            return self.speaker.as_ref().is_some_and(|speaker| speaker.estimate_unavailable_at(now));
        }
        if self.fully_reused {
            return false;
        }
        if let Some((_, speech)) = &self.speech {
            speech.estimate_unavailable_at(now)
        } else if let Some(progress) = &self.progress {
            progress.estimate_unavailable_at(now)
        } else {
            self.fallback.estimate_unavailable_at(now)
        }
    }

    /// One-shot monotone wake for the healthy estimate boundary, before it enters unavailable.
    pub(in crate::app) fn stale_deadline(&self, now: Instant) -> Option<Instant> {
        if self.estimate_unavailable_at(now) {
            return None;
        }
        if self.fully_reused && self.speaker.is_none() {
            return None;
        }
        let deadline = if self.speaker.is_some() {
            if (self.speaker_uses_live
                && self.progress.as_ref().is_some_and(FinishingProgress::has_live_speakers))
                || self.uses_planned_final_speakers()
            {
                self.progress.as_ref().and_then(FinishingProgress::stale_at)
            } else {
                self.speaker.as_ref().and_then(Fallback::stale_at)
            }
        } else if let Some((_, speech)) = &self.speech {
            speech.stale_at()
        } else if let Some(progress) = &self.progress {
            progress.stale_at()
        } else {
            self.fallback.stale_at()
        }?;
        (deadline > now).then_some(deadline)
    }

    fn remaining_at(&self, now: Instant) -> Option<Duration> {
        if self.estimate_unavailable_at(now) {
            return None;
        }
        if let Some(speaker) = &self.speaker {
            if self.speaker_uses_live {
                self.speaker_projection()
                    .map(|progress| progress.remaining)
                    .or_else(|| speaker.remaining_at(now))
            } else if self.uses_planned_final_speakers() {
                self.progress.as_ref().and_then(|progress| progress.remaining_at(now))
            } else {
                speaker.remaining_at(now)
            }
        } else if let Some((_, speech)) = &self.speech {
            speech.projection_at(now).remaining
        } else if self.fully_reused {
            Some(Duration::ZERO)
        } else if let Some(progress) = &self.progress {
            progress.remaining_at(now)
        } else {
            self.fallback.remaining_at(now)
        }
    }

    #[cfg(target_os = "linux")]
    pub(in crate::app) fn eta_seconds(&self) -> Option<u32> {
        self.eta_seconds_at(Instant::now())
    }

    #[cfg(target_os = "linux")]
    pub(in crate::app) fn eta_seconds_at(&self, now: Instant) -> Option<u32> {
        self.remaining_at(now)
            .filter(|remaining| !remaining.is_zero())
            .map(|remaining| remaining.as_secs_f64().ceil().max(1.0) as u32)
    }

    pub(in crate::app) fn fraction(&self) -> Option<f64> {
        self.fraction_at(Instant::now())
    }

    pub(in crate::app) fn fraction_at(&self, now: Instant) -> Option<f64> {
        if let Some(speaker) = &self.speaker {
            if self.speaker_uses_live {
                self.speaker_projection()
                    .map(|progress| progress.fraction)
                    .or_else(|| speaker.fraction())
            } else if self.uses_planned_final_speakers() {
                self.progress.as_ref().map(|progress| progress.projection().fraction)
            } else {
                speaker.fraction()
            }
        } else if let Some((_, speech)) = &self.speech {
            Some(speech.projection_at(now).fraction)
        } else if self.fully_reused {
            Some(1.0)
        } else {
            self.progress
                .as_ref()
                .and_then(|progress| {
                    (!progress.is_empty()).then(|| progress.projection().fraction)
                })
                .or_else(|| self.fallback.fraction())
        }
    }

    pub(in crate::app) fn measurement(&self, compact: bool) -> String {
        self.measurement_at(Instant::now(), compact)
    }

    pub(in crate::app) fn measurement_at(&self, now: Instant, compact: bool) -> String {
        if self.estimate_unavailable_at(now) {
            return "Estimate unavailable".into();
        }
        let fraction = self.fraction_at(now).unwrap_or(0.0);
        if fraction >= 1.0 {
            return "Finishing…".into();
        }
        match self.remaining_at(now) {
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
