use super::*;
use capture_store::{PcmFormat, Store};
use std::sync::atomic::Ordering;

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
            seam_repair: false,
            safe_seams: Vec::new(),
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
fn from_stop_compares_absolute_timed_proof_with_absolute_frame_bounds() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let format = PcmFormat { sample_rate: 100, channels: 1 };
    let mut recorder = store.start("sparse-proof", format).unwrap();
    recorder.append_pcm(&[900; 1_000]).unwrap();
    recorder.commit_segment(0, 200, "prefix").unwrap();
    recorder.commit_segment(700, 900, "suffix").unwrap();
    recorder.finish().unwrap();
    let take = store.recover("sparse-proof").unwrap();
    let selection = test_selection(root.path());
    let monitor = LiveMonitor::new(Some(&selection));
    monitor.0.timestamp_owned.store(true, Ordering::Relaxed);
    std::fs::write(&selection.model, b"GGUF sparse proof fixture").unwrap();
    *monitor.0.timed_inputs.lock().unwrap() =
        Some(SpeechInputs::read(vec![selection.model.clone()]).unwrap());
    {
        let mut state = monitor.state();
        state.phase = LivePhase::Stopped;
        state.sample_rate = format.sample_rate;
        state.captured_frames = 1_000;
        state.committed_frames = 400;
        state.skipped_frames = 600;
        state.committed_segments = 2;
    }
    monitor.0.quiet_prefix.store(700, Ordering::Relaxed);
    let proof = StoppedLiveCoverage::from_stop(
        root.path(),
        "sparse-proof",
        &selection,
        &monitor,
        take.summary(),
    )
    .expect("an absolute quiet boundary inside the journal is not bounded by covered-frame sums");
    assert!(proof.is_timed_prefix());
    assert_eq!(proof.decoded_end, 700);

    monitor.0.quiet_prefix.store(1_001, Ordering::Relaxed);
    assert!(
        StoppedLiveCoverage::from_stop(
            root.path(),
            "sparse-proof",
            &selection,
            &monitor,
            take.summary(),
        )
        .is_none(),
        "an absolute proof position beyond the sealed frame count is rejected"
    );
}

#[test]
fn proof_diagnostics_report_outcome_gap_count_size_and_rejection_reason() {
    let root = tempfile::tempdir().unwrap();
    let format = PcmFormat { sample_rate: 100, channels: 1 };
    let selection = test_selection(root.path());
    let source = test_source(1200, &[(300, 420)]);
    seal_take(
        root.path(),
        "diagnostic-repair",
        format,
        &source,
        &[(0, 360, "one two")],
    );
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("diagnostic-repair").unwrap();
    let proof = repair_proof(root.path(), "diagnostic-repair", &selection, 1200, 1, 360, vec![360]);
    let (verified, diagnostics) = proof.verify_live_detailed(&mut take);
    assert!(verified.unwrap().is_some());
    assert_eq!(diagnostics.rejection, ProofRejection::None);
    assert_eq!(diagnostics.gap_count, 1);
    assert_eq!(diagnostics.gap_frames, 840);
    assert_eq!(diagnostics.gap_samples, 840);

    let nonquiet = repair_proof(root.path(), "diagnostic-repair", &selection, 1200, 1, 360, vec![360]);
    let nonquiet_source = test_source(1200, &[]);
    seal_take(
        root.path(),
        "diagnostic-quiet",
        format,
        &nonquiet_source,
        &[(0, 360, "one two")],
    );
    let mut quiet_take = store.recover("diagnostic-quiet").unwrap();
    let (verified, diagnostics) = nonquiet.verify_live_detailed(&mut quiet_take);
    assert!(verified.unwrap().is_none());
    assert_eq!(diagnostics.rejection, ProofRejection::QuietGuard);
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
                SpeechPassUpdate::Active
                | SpeechPassUpdate::Reused
                | SpeechPassUpdate::Diagnostics(_) => {}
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
        suffix_text: String::new(),
        tail_frames: 1140,
        suffix_frames: 0,
        channels: 1,
        leading_guard: true,
        trailing_guard: false,
        windowed_repair: false,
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
        suffix_text: String::new(),
        tail_frames: 1140,
        suffix_frames: 0,
        channels: 1,
        leading_guard: true,
        trailing_guard: false,
        windowed_repair: false,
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

fn test_source(frames: usize, quiet: &[(usize, usize)]) -> Vec<i16> {
    let mut samples: Vec<i16> = (0..frames)
        .map(|index| (1000 + (index % 237)) as i16)
        .collect();
    for &(start, end) in quiet {
        for sample in &mut samples[start..end] {
            *sample = 0;
        }
    }
    samples
}

fn seal_take(root: &Path, id: &str, format: PcmFormat, source: &[i16], segments: &[(u64, u64, &str)]) {
    let store = Store::open(root).unwrap();
    let mut recorder = store.start(id, format).unwrap();
    for chunk in source.chunks(262_144) {
        recorder.append_pcm(chunk).unwrap();
    }
    for &(start, end, text) in segments {
        recorder.commit_segment(start, end, text).unwrap();
    }
    recorder.finish().unwrap();
}

fn repair_proof(
    root: &Path,
    id: &str,
    selection: &EngineSelection,
    frames: u64,
    segments: u64,
    decoded_end: u64,
    safe_seams: Vec<u64>,
) -> StoppedLiveCoverage {
    StoppedLiveCoverage {
        take_id: id.into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root, id).unwrap(),
        parts: part_stamps(root, id).unwrap(),
        frames,
        segments,
        decoded_end,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams,
        timed_inputs: None,
    }
}

fn test_selection(root: &Path) -> EngineSelection {
    EngineSelection {
        executable: root.join("unused-engine"),
        model: root.join("synthetic-model"),
        language: None,
        resources: Default::default(),
    }
}

#[test]
fn long_take_reuses_committed_prefix_and_suffix_and_repairs_only_the_local_gap() {
    const RATE: u32 = 100;
    const TOTAL: u64 = 6000;
    const GAP_START: u64 = 860;
    const GAP_END: u64 = 3360;
    let root = tempfile::tempdir().unwrap();
    let source = test_source(TOTAL as usize, &[(300, 420), (800, 920), (3300, 3420)]);
    let selection = test_selection(root.path());
    seal_take(
        root.path(),
        "long-repair",
        PcmFormat { sample_rate: RATE, channels: 1 },
        &source,
        &[
            (0, 360, "alpha go"),
            (360, 860, "repeat now"),
            (2860, 3360, "discarded draft words"),
            (3360, 4060, "repeat now"),
            (4060, 5000, "repeat last"),
            (5000, 6000, "goodbye final"),
        ],
    );
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("long-repair").unwrap();
    let proof = repair_proof(
        root.path(),
        "long-repair",
        &selection,
        TOTAL,
        6,
        860,
        vec![360, 860, 3360],
    );
    let verified = proof
        .verified_live(&mut take)
        .unwrap()
        .expect("prefix and suffix bounded by quiet live seams must be reusable");
    assert_eq!(verified.text, "alpha go repeat now");
    assert_eq!(verified.suffix_text, "repeat now repeat last goodbye final");
    assert_eq!(verified.tail_frames, GAP_END - GAP_START);
    assert_eq!(verified.suffix_frames, TOTAL - GAP_END);
    assert!(verified.windowed_repair, "the 25-second continuous gap exceeds one owned timed request");
    assert_eq!(verified.tail, source[GAP_START as usize..GAP_END as usize]);

    let hole_tokens = [
        "again", "repeat", "now", "again", "repeat", "now", "same", "repeat", "now",
        "still", "repeat", "now",
    ];
    let hole_words: Vec<(u64, u64, String)> = hole_tokens
        .iter()
        .enumerate()
        .map(|(index, token)| {
            let start = 1000 + index as u64 * 200;
            (start, start + 20, format!(" {token}"))
        })
        .collect();
    let mut requests = Vec::new();
    let mut published = Vec::new();
    let tail = verified
        .decode_repair(
            RATE,
            |pcm, window| {
                assert_eq!(pcm.len() as u64, window.input_frames);
                let source_start = GAP_START + window.first_frame;
                let source_end = source_start + window.input_frames;
                assert!(source_start >= GAP_START && source_end <= GAP_END);
                assert_eq!(
                    pcm,
                    &source[source_start as usize..source_end as usize],
                    "the repair decoder must receive the original saved PCM"
                );
                requests.push((
                    source_start,
                    source_end,
                    GAP_START + window.owned_start,
                    GAP_START + window.owned_end,
                ));
                let words = hole_words
                    .iter()
                    .filter(|(start, end, _)| *start >= source_start && *end <= source_end)
                    .map(|&(start, end, ref text)| TimedWord {
                        start_frame: (start - source_start) as u32,
                        end_frame: Some((end - source_start) as u32),
                        text: text.clone(),
                    })
                    .collect();
                Ok(Some(words))
            },
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|&(_, _, owned_start, owned_end)| (owned_start, owned_end))
            .collect::<Vec<_>>(),
        vec![(860, 1360), (1360, 2360), (2360, 3325), (3325, 3360)],
        "only the skipped gap is decoded, in bounded overlapping windows"
    );
    assert!(
        requests
            .iter()
            .all(|&(start, end, _, _)| start >= GAP_START && end <= GAP_END),
        "no prefix or suffix frame may be submitted again: {requests:?}"
    );
    assert_eq!(
        requests.iter().map(|&(_, _, start, end)| end - start).sum::<u64>(),
        GAP_END - GAP_START
    );
    let decoded = hole_tokens.join(" ");
    assert_eq!(tail, format!("{decoded} repeat now repeat last goodbye final"));
    let prefix = "alpha go repeat now";
    let expected = format!("{prefix} {decoded} repeat now repeat last goodbye final");
    let full = format!("{prefix} {tail}");
    assert_eq!(full, expected);
    assert_eq!(
        full.split_whitespace().collect::<Vec<_>>(),
        [
            "alpha", "go", "repeat", "now", "again", "repeat", "now", "again", "repeat",
            "now", "same", "repeat", "now", "still", "repeat", "now", "repeat", "now",
            "repeat", "last", "goodbye", "final",
        ],
        "repeated boundary words and the last words must stay in exact order"
    );
    assert!(published.len() >= 2, "verified final text should advance with committed repair windows");
    for text in &published {
        assert!(full.starts_with(text), "published unverified or non-prefix text: {text:?}");
    }
    assert_eq!(published.last().unwrap(), &full);
    drop(take);
    let mut permanently_saved = Vec::new();
    let mut again = store.recover("long-repair").unwrap();
    again
        .visit(|record| {
            if let Record::Pcm(bytes) = record {
                permanently_saved.extend_from_slice(bytes);
            }
            Ok(())
        })
        .unwrap();
    let expected_pcm: Vec<u8> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    assert_eq!(permanently_saved, expected_pcm, "the original journal PCM stays sample-exact");
}

#[test]
fn progressively_committed_prefix_reuses_more_chunks_and_decodes_only_the_tail() {
    const RATE: u32 = 100;
    let root = tempfile::tempdir().unwrap();
    let source = test_source(1200, &[(300, 420), (720, 840)]);
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    for (case, segments, seams, expected_prefix, tail_words, expected_final, decoded_start) in [
        (
            "prefix-one",
            vec![(0, 360, "one two")],
            vec![360],
            "one two",
            vec![(" three", 560), (" four", 760), (" last", 1160)],
            "one two three four last",
            360u64,
        ),
        (
            "prefix-two",
            vec![(0, 360, "one two"), (360, 780, "three four")],
            vec![360, 780],
            "one two three four",
            vec![(" five", 860), (" six", 980)],
            "one two three four five six",
            780u64,
        ),
    ] {
        seal_take(root.path(), case, format, &source, &segments);
        let store = Store::open(root.path()).unwrap();
        let mut take = store.recover(case).unwrap();
        let proof = repair_proof(
            root.path(),
            case,
            &selection,
            1200,
            segments.len() as u64,
            decoded_start,
            seams,
        );
        let verified = proof.verified_live(&mut take).unwrap().unwrap();
        assert_eq!(verified.text, expected_prefix, "{case}");
        assert!(!verified.tail.is_empty(), "{case}");
        assert_eq!(verified.tail_frames, 1200 - decoded_start, "{case}");
        assert_eq!(verified.suffix_frames, 0, "{case}");
        let mut calls = Vec::new();
        let mut published = Vec::new();
        let tail = verified
            .decode_repair(
                RATE,
                |pcm, window| {
                    assert_eq!(pcm.len() as u64, window.input_frames);
                    let start = decoded_start + window.first_frame;
                    let end = start + window.input_frames;
                    assert_eq!(start, decoded_start, "{case}: only the unreused tail is decoded");
                    assert_eq!(end, 1200, "{case}");
                    assert_eq!(pcm, &source[start as usize..end as usize], "{case}");
                    calls.push(start..end);
                    Ok(Some(
                        tail_words
                            .iter()
                            .map(|&(text, absolute)| TimedWord {
                                start_frame: (absolute - decoded_start) as u32,
                                end_frame: Some((absolute - decoded_start + 15) as u32),
                                text: text.into(),
                            })
                            .collect(),
                    ))
                },
                |text| published.push(text.to_owned()),
            )
            .unwrap();
        assert_eq!(calls, [decoded_start..1200], "{case}");
        assert_eq!(format!("{} {}", verified.text, tail), expected_final, "{case}");
        assert_eq!(published, [expected_final], "{case}");
        assert!(1200 - decoded_start < 1200, "{case}: committed chunks are not re-decoded");
    }
}

#[test]
fn seam_repair_falls_back_when_original_quiet_proof_or_timing_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let format = PcmFormat { sample_rate: 100, channels: 1 };
    let source = test_source(1200, &[(720, 840)]);
    let selection = test_selection(root.path());
    seal_take(root.path(), "nonquiet-seam", format, &source, &[(0, 360, "one two")]);
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("nonquiet-seam").unwrap();
    let proof = repair_proof(root.path(), "nonquiet-seam", &selection, 1200, 1, 360, vec![360]);
    assert!(
        proof.verified_live(&mut take).unwrap().is_none(),
        "a live seam without original quiet frames must keep the full replay"
    );

    let mut untimed = repair_proof(root.path(), "nonquiet-seam", &selection, 1200, 1, 360, vec![360]);
    untimed.timestamp_owned = false;
    assert!(
        untimed.verified_live(&mut take).unwrap().is_none(),
        "unsupported timing cannot authorize seam reuse"
    );
}

#[test]
fn windowed_repair_rejects_ambiguous_repeated_or_disagreeing_hard_joins_for_full_fallback() {
    const RATE: u32 = 100;
    for (left, right) in [("repeat", "repeat"), ("before", "after")] {
        let root = tempfile::tempdir().unwrap();
        let source = test_source(6000, &[(300, 420), (800, 920), (3300, 3420)]);
        let format = PcmFormat { sample_rate: RATE, channels: 1 };
        let selection = test_selection(root.path());
        seal_take(
            root.path(),
            "repair-fallback",
            format,
            &source,
            &[
                (0, 360, "alpha"),
                (360, 860, "before"),
                (2860, 3360, "discard"),
                (3360, 4060, "after"),
                (4060, 5000, "after"),
                (5000, 6000, "last"),
            ],
        );
        let store = Store::open(root.path()).unwrap();
        let mut take = store.recover("repair-fallback").unwrap();
        let proof = repair_proof(
            root.path(),
            "repair-fallback",
            &selection,
            6000,
            6,
            860,
            vec![360, 860, 3360],
        );
        let verified = proof.verified_live(&mut take).unwrap().unwrap();
        assert!(verified.windowed_repair);
        let mut published = 0;
        let result = verified.decode_repair(
            RATE,
            |_, window| {
                let words = if window.owned_start == 0 {
                    vec![TimedWord {
                        start_frame: 480,
                        end_frame: Some(490),
                        text: format!(" {left}"),
                    }]
                } else if window.owned_start == 500 {
                    vec![TimedWord {
                        start_frame: 120,
                        end_frame: Some(130),
                        text: format!(" {right}"),
                    }]
                } else {
                    Vec::new()
                };
                Ok(Some(words))
            },
            |_| published += 1,
        );
        assert!(result.is_err(), "{left}/{right} must not produce a guessed join");
        assert_eq!(published, 0, "a failed join must not publish unverified words");
    }
}

#[test]
fn repair_words_inside_or_crossing_verified_quiet_guards_are_rejected() {
    let make = |leading_guard, trailing_guard| VerifiedLive {
        text: "prefix".into(),
        tail: vec![0; 100],
        suffix_text: "suffix".into(),
        tail_frames: 100,
        suffix_frames: 30,
        channels: 1,
        leading_guard,
        trailing_guard,
        windowed_repair: false,
    };
    let word = |start, end, text: &str| TimedWord {
        start_frame: start,
        end_frame: end,
        text: text.into(),
    };
    assert!(
        make(true, false)
            .decode_repair(100, |_, _| Ok(None), |_| panic!("no publication on unsupported timing"))
            .is_err()
    );
    assert!(
        make(true, false)
            .decode_repair(
                100,
                |_, _| Ok(Some(vec![word(10, Some(20), " bad")])),
                |_| panic!("a leading-guard word must not be published")
            )
            .is_err()
    );
    assert!(
        make(false, true)
            .decode_repair(
                100,
                |_, _| Ok(Some(vec![word(60, Some(80), " bad")])),
                |_| panic!("a trailing-crossing word must not be published")
            )
            .is_err()
    );
    assert!(
        make(false, true)
            .decode_repair(
                100,
                |_, _| Ok(Some(vec![word(60, None, " bad")])),
                |_| panic!("an unbounded trailing word must not be published")
            )
            .is_err()
    );
    let mut published = Vec::new();
    let tail = make(false, true)
        .decode_repair(
            100,
            |_, _| Ok(Some(vec![word(40, Some(60), " good")])),
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    assert_eq!(tail, "good suffix");
    assert_eq!(published, ["prefix good suffix"]);
}

#[test]
fn old_timed_proof_without_seam_fields_keeps_legacy_prefix_behavior() {
    let root = tempfile::tempdir().unwrap();
    let format = PcmFormat { sample_rate: 100, channels: 1 };
    let source = test_source(1200, &[(300, 420)]);
    let selection = test_selection(root.path());
    seal_take(root.path(), "old-proof", format, &source, &[(0, 360, "legacy prefix")]);
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("old-proof").unwrap();
    let legacy = serde_json::json!({
        "take_id": "old-proof",
        "selection": selection,
        "version": ImportVersion::capture(root.path(), "old-proof").unwrap(),
        "parts": part_stamps(root.path(), "old-proof").unwrap(),
        "frames": 1200,
        "segments": 1,
        "decoded_end": 360,
        "checked_joins": false,
        "quiet_join_ms": DEFAULT_QUIET_JOIN_MS,
        "timestamp_owned": true,
        "independent_timed_boundary": true,
    });
    let proof: StoppedLiveCoverage = serde_json::from_value(legacy).unwrap();
    assert!(!proof.seam_repair, "old proofs default to the legacy path");
    assert!(proof.safe_seams.is_empty());
    let verified = proof.verified_live(&mut take).unwrap()
        .expect("the legacy timed prefix proof remains usable");
    assert_eq!(verified.text, "legacy prefix");
    assert_eq!(verified.tail, source[360..]);
    assert_eq!(verified.tail_frames, 840);
    assert_eq!(verified.suffix_frames, 0);
}

#[test]
fn oversized_or_multiple_disjoint_gaps_fall_back_to_full_replay() {
    let root = tempfile::tempdir().unwrap();
    let format = PcmFormat { sample_rate: 100, channels: 1 };
    let selection = test_selection(root.path());
    let store = Store::open(root.path()).unwrap();

    let total = MAX_REPAIR_SAMPLES + 2_000 + 2;
    let source = vec![0i16; usize::try_from(total).unwrap()];
    let suffix_start = total - 1_000;
    seal_take(
        root.path(),
        "oversized-gap",
        format,
        &source,
        &[(0, 1_000, "prefix"), (suffix_start, total, "suffix")],
    );
    let mut take = store.recover("oversized-gap").unwrap();
    let proof = repair_proof(
        root.path(),
        "oversized-gap",
        &selection,
        total,
        2,
        1_000,
        vec![1_000, suffix_start],
    );
    assert!(
        proof.verified_live(&mut take).unwrap().is_none(),
        "a repair gap exceeding the 8 MiB PCM copy bound must keep the full replay"
    );

    let source = vec![0i16; 3_000];
    seal_take(
        root.path(),
        "two-gaps",
        format,
        &source,
        &[(0, 500, "first"), (1_500, 2_000, "middle")],
    );
    let mut take = store.recover("two-gaps").unwrap();
    let proof = repair_proof(
        root.path(),
        "two-gaps",
        &selection,
        3_000,
        2,
        500,
        vec![500, 1_500, 2_000],
    );
    assert!(
        proof.verified_live(&mut take).unwrap().is_none(),
        "two disjoint gaps must keep the full replay"
    );
}
