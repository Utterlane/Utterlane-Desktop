use super::*;
use capture_store::{PcmFormat, Store};

#[test]
fn final_decode_requires_ordered_commits_and_checks_the_real_stereo_tail() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    for (id, ranges, tail, finish, expected) in [
        (
            "complete",
            [(0, 2), (2, 4)],
            [0, 0],
            true,
            Some("first last"),
        ),
        (
            "quiet-tail",
            [(0, 2), (2, 3)],
            [0, 0],
            true,
            Some("first last"),
        ),
        ("right-channel", [(0, 2), (2, 3)], [0, 1], true, Some("first last")),
        ("mid-word-cut", [(0, 2), (2, 3)], [256, 512], true, None),
        ("gap", [(0, 1), (2, 4)], [0, 0], true, None),
        ("overlap", [(0, 3), (2, 4)], [0, 0], true, None),
        ("prefix", [(1, 2), (2, 4)], [0, 0], true, None),
        ("reordered", [(2, 4), (0, 2)], [0, 0], true, None),
        ("interrupted", [(0, 2), (2, 4)], [0, 0], false, None),
    ] {
        let mut recorder = store
            .start(
                id,
                PcmFormat {
                    sample_rate: 10,
                    channels: 2,
                },
            )
            .unwrap();
        let prefix = if id == "mid-word-cut" { [5, 5, 5, 5, 256, 512] } else { [5; 6] };
        recorder.append_pcm(&prefix).unwrap();
        recorder.append_pcm(&tail).unwrap();
        recorder
            .commit_segment(ranges[0].0, ranges[0].1, "first")
            .unwrap();
        recorder
            .commit_segment(ranges[1].0, ranges[1].1, "last")
            .unwrap();
        if finish {
            recorder.finish().unwrap();
        } else {
            drop(recorder);
        }
        let mut take = store.recover(id).unwrap();
        let proof = StoppedLiveCoverage {
            take_id: id.into(),
            selection: EngineSelection {
                executable: root.path().join("unused.exe"),
                model: root.path().join("unused.gguf"),
                language: None,
                resources: Default::default(),
            },
            version: ImportVersion::capture(root.path(), id).unwrap(),
            parts: part_stamps(root.path(), id).unwrap(),
            frames: 4,
            segments: 2,
            decoded_end: ranges[1].1,
            checked_joins: true,
            quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
            timestamp_owned: false,
            independent_timed_boundary: false,
            timed_inputs: None,
        };
        let verified = proof.verified_live(&mut take).unwrap();
        assert_eq!(verified.as_ref().map(|value| value.text.as_str()), expected, "{id}");
        if let Some(verified) = verified {
            let samples: &[i16] = if id == "right-channel" { &[0, 1] } else { &[] };
            assert_eq!(verified.tail, samples, "{id}");
        }
    }
}

#[test]
fn short_pause_proof_requires_the_original_quiet_frames() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let format = PcmFormat { sample_rate: 1_000, channels: 1 };
    let mut recorder = store.start("short-pause", format).unwrap();
    recorder.append_pcm(&[900; 350]).unwrap();
    recorder.append_pcm(&[0; 150]).unwrap();
    recorder.append_pcm(&[900; 10]).unwrap();
    recorder.commit_segment(0, 500, "first").unwrap();
    recorder.finish().unwrap();
    let mut take = store.recover("short-pause").unwrap();
    let selection = EngineSelection {
        executable: root.path().join("unused.exe"),
        model: root.path().join("unused.gguf"),
        language: None,
        resources: Default::default(),
    };
    let monitor = LiveMonitor::new(Some(&selection));
    {
        let mut state = monitor.state();
        state.phase = LivePhase::Stopped;
        state.captured_frames = 510;
        state.committed_frames = 500;
        state.committed_segments = 1;
        state.skipped_frames = 10;
    }
    monitor.0.quiet_prefix.store(500, std::sync::atomic::Ordering::Relaxed);
    let mut proof = StoppedLiveCoverage::from_stop(root.path(), "short-pause", &selection, &monitor, take.summary()).unwrap();
    let serialized = serde_json::to_value(&proof).unwrap();
    assert_eq!(serialized["checked_joins"], false, "older releases must reject the new proof");
    let verified = proof.verified_live(&mut take).unwrap().unwrap();
    assert_eq!(verified.text, "first");
    assert_eq!(verified.tail, [900; 10]);
    proof.quiet_join_ms = 0;
    assert!(proof.verified_live(&mut take).unwrap().is_none());
    let mut legacy = serialized;
    legacy["checked_joins"] = true.into();
    legacy.as_object_mut().unwrap().remove("quiet_join_ms");
    let legacy: StoppedLiveCoverage = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.quiet_join_ms, 250);
    assert!(legacy.verified_live(&mut take).unwrap().is_none(), "this recording does not have a legacy 250 ms quiet join");
}

#[test]
fn timestamp_ownership_requires_complete_eof_and_accepts_a_decoded_empty_window() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let format = PcmFormat { sample_rate: 10, channels: 1 };
    let mut recorder = store.start("owned", format).unwrap();
    recorder.append_pcm(&[900; 6]).unwrap();
    recorder.commit_segment(0, 3, " ").unwrap();
    recorder.commit_segment(3, 6, "last words").unwrap();
    recorder.finish().unwrap();
    let mut take = store.recover("owned").unwrap();
    let selection = EngineSelection {
        executable: root.path().join("unused.exe"),
        model: root.path().join("unused.gguf"),
        language: None,
        resources: Default::default(),
    };
    std::fs::write(&selection.model, b"GGUF fixture").unwrap();
    let monitor = LiveMonitor::new(Some(&selection));
    monitor.0.timestamp_owned.store(true, Ordering::Relaxed);
    *monitor.0.timed_inputs.lock().unwrap() = Some(SpeechInputs::read(vec![selection.model.clone()]).unwrap());
    {
        let mut state = monitor.state();
        state.phase = LivePhase::Stopped;
        state.captured_frames = 6;
        state.committed_frames = 6;
        state.committed_segments = 2;
    }
    let proof = || StoppedLiveCoverage::from_stop(root.path(), "owned", &selection, &monitor, store.recover("owned").unwrap().summary());
    assert!(proof().is_none());
    monitor.0.timestamp_eof.store(true, Ordering::Relaxed);
    let proof = proof().unwrap();
    assert!(!proof.checked_joins, "legacy readers must use full-source fallback");
    // The short-pause reader predates timestamp_owned and recognizes (false, 150) as its own proof.
    assert_ne!((proof.checked_joins, proof.quiet_join_ms), (false, SHORT_QUIET_JOIN_MS));
    let verified = proof.verified_live(&mut take).unwrap().unwrap();
    assert_eq!(verified.text, "last words");
    assert!(verified.tail.is_empty());
    assert!(proof.matches(root.path(), "owned", &selection));
    std::fs::write(&selection.model, b"GGUF replacement at the same path").unwrap();
    assert!(!proof.matches(root.path(), "owned", &selection), "a new model cannot inherit old timed text");
}

use crate::finalization::{
    LiveSpeechContext, SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassProgress,
    SpeechPassUpdate,
};
use local_asr::TimedWord;

struct TrackedSpeech {
    pass: Option<SpeechPassProgress>,
    events: Vec<SpeechPassEvent>,
}

fn tracked_live_progress(
    measured_audio_per_wall: Option<f64>,
) -> (
    crate::transcription::live_progress::LiveProgress,
    std::sync::Arc<std::sync::Mutex<TrackedSpeech>>,
) {
    let tracker = std::sync::Arc::new(std::sync::Mutex::new(TrackedSpeech {
        pass: None,
        events: Vec::new(),
    }));
    let state = tracker.clone();
    let reporter = crate::transcription::live_progress::LiveProgress::new(
        LiveSpeechContext {
            measured_audio_per_wall,
            ..Default::default()
        },
        move |event| {
            let mut tracked = state.lock().unwrap();
            match &event.update {
                SpeechPassUpdate::Started(pass) => {
                    tracked.pass = Some(SpeechPassProgress::new(*pass));
                }
                SpeechPassUpdate::Decoder { completed, total } => {
                    if let Some(pass) = &mut tracked.pass {
                        pass.observe(*completed, *total, std::time::Instant::now());
                    }
                }
                SpeechPassUpdate::Reused => {}
            }
            tracked.events.push(event);
        },
    );
    (reporter, tracker)
}

#[test]
fn held_open_timed_suffix_reports_measured_progress_and_eta_before_exact_words() {
    use crate::transcription::live_progress::forward_timed_event;
    use local_asr::{DecodeEvent, DecodeProgress};

    let prefix = VerifiedLive {
        text: "alpha before".into(),
        tail: (0..1140).map(|frame| frame as i16).collect(),
    };
    let (reporter, tracker) = tracked_live_progress(Some(2.0));
    let job_progress = std::sync::Mutex::new(Vec::new());
    let observe_job = |event: crate::transcription::JobProgress| {
        job_progress.lock().unwrap().push(event);
    };
    reporter.start(SpeechPassKind::Remainder, 1140, 100);
    let frames = prefix.tail.len() as u64;
    let tail = prefix
        .decode_timed_tail(100, |pcm| {
            assert_eq!(pcm, (0..1140).map(|frame| frame as i16).collect::<Vec<_>>().as_slice());
            forward_timed_event(
                DecodeEvent::Progress(DecodeProgress {
                    completed: 1,
                    total: 4,
                }),
                Some(&reporter),
                Some(&observe_job),
                frames,
                100,
            );
            // The decoder is still inside its held-open suffix call; the visible pass must already
            // show measured work and the corresponding remaining time.
            let tracked = tracker.lock().unwrap();
            let projection = tracked.pass.as_ref().unwrap().projection();
            assert_eq!(projection.kind, SpeechPassKind::Remainder);
            assert!((projection.fraction - 0.25).abs() < f64::EPSILON);
            let remaining = projection.remaining.expect("measured rate seeds the suffix ETA");
            assert!((remaining.as_secs_f64() - 4.275).abs() < 0.000_001);
            assert_eq!(
                job_progress.lock().unwrap().as_slice(),
                [crate::transcription::JobProgress::Decoder(DecodeProgress {
                    completed: 1,
                    total: 4,
                })]
            );
            Ok(Some(vec![
                TimedWord {
                    start_frame: 30,
                    end_frame: Some(40),
                    text: "after".into(),
                },
                TimedWord {
                    start_frame: 60,
                    end_frame: Some(70),
                    text: " last".into(),
                },
            ]))
        })
        .unwrap();
    assert_eq!(
        format!("{} {}", prefix.text, tail.trim()),
        "alpha before after last"
    );
    reporter.finish_reuse();
    observe_job(crate::transcription::JobProgress::Decoder(DecodeProgress {
        completed: 1,
        total: 1,
    }));
    let tracked = tracker.lock().unwrap();
    let finished = tracked.pass.as_ref().unwrap().projection();
    assert_eq!(finished.fraction, 1.0);
    assert_eq!(finished.remaining, Some(std::time::Duration::ZERO));
    assert_eq!(
        job_progress.lock().unwrap().as_slice(),
        [
            crate::transcription::JobProgress::Decoder(DecodeProgress {
                completed: 1,
                total: 4,
            }),
            crate::transcription::JobProgress::Decoder(DecodeProgress {
                completed: 1,
                total: 1,
            }),
        ]
    );
}

#[test]
fn failed_timed_suffix_resets_the_measured_attempt_before_the_full_fallback() {
    use crate::transcription::live_progress::forward_timed_event;
    use local_asr::{DecodeEvent, DecodeProgress};

    let prefix = VerifiedLive {
        text: "alpha before".into(),
        tail: vec![900; 1140],
    };
    let (reporter, tracker) = tracked_live_progress(Some(2.0));
    let job_progress = std::sync::Mutex::new(Vec::new());
    let observe_job = |event: crate::transcription::JobProgress| {
        job_progress.lock().unwrap().push(event);
    };
    reporter.start(SpeechPassKind::Remainder, 1140, 100);
    let failed = prefix.decode_timed_tail(100, |pcm| {
        assert_eq!(pcm.len(), 1140);
        forward_timed_event(
            DecodeEvent::Progress(DecodeProgress {
                completed: 1,
                total: 4,
            }),
            Some(&reporter),
            Some(&observe_job),
            1140,
            100,
        );
        assert!((tracker.lock().unwrap().pass.as_ref().unwrap().projection().fraction - 0.25).abs() < f64::EPSILON);
        forward_timed_event(
            DecodeEvent::Progress(DecodeProgress::RESET),
            Some(&reporter),
            Some(&observe_job),
            1140,
            100,
        );
        Ok(None)
    });
    assert!(failed.is_err());
    assert_eq!(
        job_progress.lock().unwrap().as_slice(),
        [
            crate::transcription::JobProgress::Decoder(DecodeProgress {
                completed: 1,
                total: 4,
            }),
            crate::transcription::JobProgress::Decoder(DecodeProgress::RESET),
        ]
    );
    let tracked = tracker.lock().unwrap();
    let events = tracked.events.clone();
    assert!(matches!(
        events.as_slice(),
        [
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 1140,
                    ..
                }),
            },
            SpeechPassEvent {
                attempt: 1,
                update: SpeechPassUpdate::Decoder {
                    completed: 1,
                    total: 4
                },
            },
            SpeechPassEvent {
                attempt: 2,
                update: SpeechPassUpdate::Started(SavedSpeechPass {
                    kind: SpeechPassKind::Remainder,
                    frames: 1140,
                    ..
                }),
            },
        ]
    ));
    assert_eq!(tracked.pass.as_ref().unwrap().projection().fraction, 0.0);
    drop(tracked);

    // The complete fallback owns a fresh attempt and measurement origin.
    reporter.start(SpeechPassKind::RemainderFailed, 4000, 100);
    observe_job(crate::transcription::JobProgress::Decoder(DecodeProgress::RESET));
    reporter.advance(DecodeProgress {
        completed: 1,
        total: 4,
    });
    let tracked = tracker.lock().unwrap();
    let projection = tracked.pass.as_ref().unwrap().projection();
    assert_eq!(projection.kind, SpeechPassKind::RemainderFailed);
    assert!((projection.fraction - 0.25).abs() < f64::EPSILON);
    assert!(projection.remaining.is_some());
    assert!(matches!(
        tracked.events.last(),
        Some(SpeechPassEvent {
            attempt: 3,
            update: SpeechPassUpdate::Decoder {
                completed: 1,
                total: 4
            },
        })
    ));
}
