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
            window_receipts: Vec::new(),
            mobile_timestamp_join: false,
            journal_sha256: None,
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
        plan: None,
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
        plan: None,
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
        window_receipts: Vec::new(),
        mobile_timestamp_join: false,
        journal_sha256: None,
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
    assert!(
        verified.tail.is_empty(),
        "gap PCM must stream from the recovered journal instead of a whole-gap copy"
    );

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
        .decode_repair_streaming(
            &mut take,
            RATE,
            &local_asr::Cancellation::default(),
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
        assert!(verified.has_repair_work(), "{case}");
        assert!(verified.tail.is_empty(), "{case}: tail PCM streams from the journal");
        assert_eq!(verified.tail_frames, 1200 - decoded_start, "{case}");
        assert_eq!(verified.suffix_frames, 0, "{case}");
        let mut calls = Vec::new();
        let mut published = Vec::new();
        let tail = verified
            .decode_repair_streaming(
                &mut take,
                RATE,
                &local_asr::Cancellation::default(),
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
        let result = verified.decode_repair_streaming(
            &mut take,
            RATE,
            &local_asr::Cancellation::default(),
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
        plan: None,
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
fn multiple_disjoint_gaps_plan_reuse_in_order() {
    let root = tempfile::tempdir().unwrap();
    let format = PcmFormat { sample_rate: 100, channels: 1 };
    let source = test_source(
        3_000,
        &[(475, 525), (1_475, 1_525), (1_975, 2_025), (2_475, 2_525)],
    );
    let selection = test_selection(root.path());
    seal_take(
        root.path(),
        "two-gaps",
        format,
        &source,
        &[
            (0, 500, "first"),
            (1_500, 2_000, "middle"),
            (2_500, 3_000, "tail"),
        ],
    );
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("two-gaps").unwrap();
    let proof = repair_proof(
        root.path(),
        "two-gaps",
        &selection,
        3_000,
        3,
        500,
        vec![500, 1_500, 2_000, 2_500],
    );
    let (verified, diagnostics) = proof.verify_live_detailed(&mut take);
    let verified = verified
        .unwrap()
        .expect("two disjoint gaps separated by quiet seams must be repairable");
    assert_eq!(verified.text, "first");
    assert_eq!(verified.tail_frames, 1_000 + 500);
    assert_eq!(diagnostics.rejection, ProofRejection::None);
    assert_eq!(diagnostics.gap_count, 2);
    assert_eq!(diagnostics.gap_frames, 1_500);
    assert!(verified.tail.is_empty(), "streaming plan does not copy gap PCM");
    let mut calls = Vec::new();
    let mut published = Vec::new();
    let tail = verified
        .decode_repair_streaming(
            &mut take,
            100,
            &local_asr::Cancellation::default(),
            |pcm, window| {
                calls.push((
                    window.owned_start,
                    window.owned_end,
                    window.first_frame,
                    window.input_frames,
                    pcm.len(),
                ));
                let words = if window.owned_start == 0 {
                    vec![TimedWord {
                        start_frame: 100,
                        end_frame: Some(120),
                        text: " gapA".into(),
                    }]
                } else {
                    vec![TimedWord {
                        start_frame: 120,
                        end_frame: Some(140),
                        text: " gapB".into(),
                    }]
                };
                Ok(Some(words))
            },
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    assert_eq!(
        calls,
        vec![
            (0, 1_000, 0, 1_000, 1_000),
            (1_000, 1_500, 0, 500, 500),
        ],
        "each disjoint gap streams only its own journal PCM on the global pass clock"
    );
    assert_eq!(tail, "gapA middle gapB tail");
    let full = "first gapA middle gapB tail";
    for text in &published {
        assert!(full.starts_with(text), "published unverified text: {text:?}");
    }
    assert_eq!(published.last().map(String::as_str), Some(full));
}

struct CountingJournal<'a> {
    inner: &'a mut Recovered,
    range_calls: Vec<Vec<Range<u64>>>,
    slices: usize,
    bytes: usize,
    max_slice: usize,
}

impl RepairPcmJournal for CountingJournal<'_> {
    fn visit_pcm_ranges(
        &mut self,
        ranges: &[Range<u64>],
        mut visit: impl FnMut(u64, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        self.range_calls.push(ranges.to_vec());
        let Self { inner, slices, bytes, max_slice, .. } = self;
        inner.visit_pcm_ranges(ranges, |start, slice| {
            *slices += 1;
            *bytes += slice.len();
            *max_slice = (*max_slice).max(slice.len());
            visit(start, slice)
        })
    }
}

#[test]
fn realistic_long_multi_gap_receipt_repair_streams_one_bounded_pass() {
    const RATE: u32 = 16_000;
    const SECONDS: u64 = 360; // six minutes at a realistic speech sample rate
    let s = |seconds: u64| seconds * u64::from(RATE);
    let total = s(SECONDS);
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source: Vec<i16> = (0..total)
        .map(|frame| (1_000 + (frame % 20_000)) as i16)
        .collect();
    let texts = [
        "alpha opening anchorL1 boundaryL",
        "boundaryR anchorR middle one anchorL2 boundaryL2",
        "boundaryR2 anchorR2 middle two anchorL3 boundaryL3",
        "boundaryR3 anchorR3 omega closing",
    ];
    let segments = [
        (0, s(4), texts[0]),
        (s(21), s(40), texts[1]),
        (s(57), s(100), texts[2]),
        (s(117), total, texts[3]),
    ];
    seal_take(root.path(), "realistic-long", format, &source, &segments);
    let word = |frame: u64, text: &str| BoundaryWord {
        start_frame: frame,
        end_frame: Some(frame + 1_600),
        text: text.into(),
    };
    let receipts = vec![
        WindowCommitReceipt {
            start_frame: 0,
            end_frame: s(4),
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: Vec::new(),
            last_words: vec![word(s(3), "anchorL1"), word(s(3) + 8_000, "boundaryL")],
            content_sha256: None,
        }
        .seal_with_segment_text(texts[0]),
        WindowCommitReceipt {
            start_frame: s(21),
            end_frame: s(40),
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: vec![word(s(21) + 4_000, "boundaryR"), word(s(21) + 12_000, "anchorR")],
            last_words: vec![word(s(39), "anchorL2"), word(s(39) + 8_000, "boundaryL2")],
            content_sha256: None,
        }
        .seal_with_segment_text(texts[1]),
        WindowCommitReceipt {
            start_frame: s(57),
            end_frame: s(100),
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: vec![word(s(57) + 4_000, "boundaryR2"), word(s(57) + 12_000, "anchorR2")],
            last_words: vec![word(s(99), "anchorL3"), word(s(99) + 8_000, "boundaryL3")],
            content_sha256: None,
        }
        .seal_with_segment_text(texts[2]),
        WindowCommitReceipt {
            start_frame: s(117),
            end_frame: total,
            validation: WindowCommitValidation::FinalTail,
            first_words: vec![word(s(117) + 4_000, "boundaryR3"), word(s(117) + 12_000, "anchorR3")],
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text(texts[3]),
    ];
    let proof = StoppedLiveCoverage {
        take_id: "realistic-long".into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root.path(), "realistic-long").unwrap(),
        parts: part_stamps(root.path(), "realistic-long").unwrap(),
        frames: total,
        segments: 4,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: None,
        window_receipts: receipts,
        mobile_timestamp_join: false,
        journal_sha256: Some(journal_content_sha256(root.path(), "realistic-long").unwrap()),
    };
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("realistic-long").unwrap();
    let verified = proof
        .verified_live(&mut take)
        .unwrap()
        .expect("sealed receipts authorize reuse across three long gaps");
    assert_eq!(verified.text, texts[0]);
    assert_eq!(verified.suffix_text, format!("{} {} {}", texts[1], texts[2], texts[3]));
    assert_eq!(verified.tail_frames, 3 * s(17));
    assert!(verified.windowed_repair);

    let gaps = [(s(4), s(21)), (s(40), s(57)), (s(100), s(117))];
    let mut words = Vec::<(u64, u64, String)>::new();
    for (frame, text) in [
        (s(3), "anchorL1"),
        (s(3) + 8_000, "boundaryL"),
        (s(21) + 4_000, "boundaryR"),
        (s(21) + 12_000, "anchorR"),
        (s(39), "anchorL2"),
        (s(39) + 8_000, "boundaryL2"),
        (s(57) + 4_000, "boundaryR2"),
        (s(57) + 12_000, "anchorR2"),
        (s(99), "anchorL3"),
        (s(99) + 8_000, "boundaryL3"),
        (s(117) + 4_000, "boundaryR3"),
        (s(117) + 12_000, "anchorR3"),
    ] {
        words.push((frame, frame + 1_600, text.to_owned()));
    }
    for (gap_index, &(start, end)) in gaps.iter().enumerate() {
        for (word_index, second) in [2u64, 7, 12, 16].into_iter().enumerate() {
            let frame = start + second * u64::from(RATE);
            assert!(frame + 5_000 < end);
            words.push((frame, frame + 1_600, format!("g{}w{word_index}", gap_index + 1)));
        }
    }
    words.sort_by_key(|(start, _, _)| *start);
    let expected_gap_text: Vec<String> = (0..3)
        .map(|gap| {
            (0..4)
                .map(|word| format!("g{}w{word}", gap + 1))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    let expected_tail = format!(
        "{} {} {} {} {} {}",
        expected_gap_text[0],
        texts[1],
        expected_gap_text[1],
        texts[2],
        expected_gap_text[2],
        texts[3]
    );
    let expected_full = format!("{} {expected_tail}", texts[0]);

    let gap_offsets = [0u64, s(17), 2 * s(17)];
    let range_starts = [s(2), s(38), s(98)];
    let mut published = Vec::new();
    let mut word_seen = vec![false; words.len()];
    let mut windows = Vec::new();
    let mut owned_frames = 0u64;
    let mut max_window_samples = 0usize;
    let mut counter = CountingJournal {
        inner: &mut take,
        range_calls: Vec::new(),
        slices: 0,
        bytes: 0,
        max_slice: 0,
    };
    let tail = verified
        .decode_repair_streaming(
            &mut counter,
            RATE,
            &local_asr::Cancellation::default(),
            |pcm, window| {
                assert_eq!(pcm.len() as u64, window.input_frames);
                max_window_samples = max_window_samples.max(pcm.len());
                let gap = gap_offsets
                    .iter()
                    .rposition(|&offset| offset <= window.owned_start)
                    .expect("window progress belongs to a planned gap");
                let first = range_starts[gap] + window.first_frame;
                let end = first + window.input_frames;
                assert!(first >= range_starts[gap] && end <= range_starts[gap] + s(21));
                assert_eq!(pcm, &source[first as usize..end as usize], "window {gap}");
                assert!(window.owned_start <= window.owned_end);
                assert!(window.owned_end <= verified.tail_frames);
                owned_frames += window.owned_end - window.owned_start;
                windows.push((gap, first, end));
                let mut decoded = Vec::new();
                for (index, (start, word_end, text)) in words.iter().enumerate() {
                    if *start >= first && *word_end <= end {
                        word_seen[index] = true;
                        decoded.push(TimedWord {
                            start_frame: (*start - first) as u32,
                            end_frame: Some((*word_end - first) as u32),
                            text: format!(" {text}"),
                        });
                    }
                }
                Ok(Some(decoded))
            },
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    assert_eq!(tail, expected_tail);
    assert_eq!(published.last().map(String::as_str), Some(expected_full.as_str()));
    assert!(
        published.iter().all(|text| expected_full.starts_with(text)),
        "every published repair prefix must remain verified: {published:?}"
    );
    assert!(word_seen.into_iter().all(|seen| seen), "every context and gap word was decoded");
    assert_eq!(owned_frames, 3 * s(17), "each gap frame is owned exactly once");
    assert!(max_window_samples <= 1_048_576);
    assert!(windows.iter().all(|&(gap, _, _)| gap < 3));
    assert_eq!(
        counter.range_calls,
        vec![vec![s(2)..s(23), s(38)..s(59), s(98)..s(119)]],
        "all gaps stream through one ordered range-visitor call"
    );
    let requested = 3 * s(21) * 2;
    assert_eq!(counter.bytes as u64, requested, "only local context and gap bytes are visited");
    assert!(counter.slices >= 3, "ranges are delivered in bounded slices");
    assert!(
        counter.max_slice <= 262_144 * 2,
        "one visited slice is bounded by its capture block, got {}",
        counter.max_slice
    );
    assert!(
        (counter.bytes as u64) * 5 < total * 2,
        "visited bytes must remain a small fraction of the six-minute journal"
    );
}

#[test]
fn receipt_proof_runs_end_to_end_through_pcm_sink_job_store_and_hud_fallback_progress() {
    use crate::finalization::{
        LiveFinalizationDiagnostics, LiveProofOutcome, LiveSpeechContext, ProofRejection,
        SpeechPassKind, SpeechPassUpdate,
    };
    use crate::recording::{InputFormat, PcmSink};
    use crate::settings::Settings;
    use crate::transcription::JobStore;
    use crate::vocabulary::Vocabulary;
    use std::path::Path;
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    std::fs::write(&selection.model, b"GGUF").unwrap();
    let format = InputFormat {
        sample_rate: 10,
        channels: 1,
    };
    let mut sink = PcmSink::new(root.path(), "receipt-e2e").unwrap();
    sink.accept(format, &[10, 20]).unwrap();
    sink.accept(format, &[30, 40]).unwrap();
    sink.commit_segment(0, 2, "one").unwrap();
    sink.commit_segment(2, 4, "two").unwrap();
    sink.finish().unwrap();
    let receipts = vec![
        WindowCommitReceipt {
            start_frame: 0,
            end_frame: 2,
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: Vec::new(),
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text("one"),
        WindowCommitReceipt {
            start_frame: 2,
            end_frame: 4,
            validation: WindowCommitValidation::FinalTail,
            first_words: Vec::new(),
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text("two"),
    ];
    let proof = StoppedLiveCoverage {
        take_id: "receipt-e2e".into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root.path(), "receipt-e2e").unwrap(),
        parts: part_stamps(root.path(), "receipt-e2e").unwrap(),
        frames: 4,
        segments: 2,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: Some(SpeechInputs::read(vec![selection.model.clone()]).unwrap()),
        window_receipts: receipts,
        mobile_timestamp_join: false,
        journal_sha256: Some(journal_content_sha256(root.path(), "receipt-e2e").unwrap()),
    };
    assert!(proof.matches(root.path(), "receipt-e2e", &selection));
    let jobs = JobStore::open(root.path()).unwrap();
    let policy = Settings::default().retention_policy();
    let job = jobs
        .enqueue_stopped_take("receipt-e2e", &selection, policy, Some(proof))
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let handle = jobs
        .spawn_with_live_progress(
            &job.id,
            Vocabulary::new(&[]).unwrap(),
            None,
            LiveSpeechContext {
                had_live_result: true,
                ..Default::default()
            },
            move |event| seen.lock().unwrap().push(event),
            |_| {},
        )
        .unwrap();
    let result = handle.join().unwrap().unwrap();
    assert_eq!(result.raw, "one two");
    let events = events.lock().unwrap().clone();
    assert!(
        events.iter().any(|event| matches!(event.update, SpeechPassUpdate::Reused)),
        "complete receipt reuse reports HUD reuse instead of replay: {events:?}"
    );
    assert!(events.iter().any(|event| matches!(
        event.update,
        SpeechPassUpdate::Diagnostics(LiveFinalizationDiagnostics {
            proof: LiveProofOutcome::Accepted,
            rejection: ProofRejection::None,
            gap_count: 0,
            ..
        })
    )));

    let cli = root
        .path()
        .join(format!("synthetic{}", std::env::consts::EXE_SUFFIX));
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "-o"])
            .arg(&cli)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recording/volatile_cli.rs"))
            .status()
            .unwrap()
            .success()
    );
    let model = root.path().join("count-frames.gguf");
    std::fs::write(&model, b"GGUF").unwrap();
    let fallback_selection = EngineSelection {
        executable: cli,
        model: model.clone(),
        language: None,
        resources: Default::default(),
    };
    let mut sink = PcmSink::new(root.path(), "receipt-fallback").unwrap();
    sink.accept(format, &[1, 2, 3, 4]).unwrap();
    sink.commit_segment(0, 4, "stale live").unwrap();
    sink.finish().unwrap();
    let mut receipt = WindowCommitReceipt {
        start_frame: 0,
        end_frame: 4,
        validation: WindowCommitValidation::FinalTail,
        first_words: Vec::new(),
        last_words: Vec::new(),
        content_sha256: None,
    }
    .seal_with_segment_text("stale live");
    receipt.content_sha256 = Some([0; 32]);
    let proof = StoppedLiveCoverage {
        take_id: "receipt-fallback".into(),
        selection: fallback_selection.clone(),
        version: ImportVersion::capture(root.path(), "receipt-fallback").unwrap(),
        parts: part_stamps(root.path(), "receipt-fallback").unwrap(),
        frames: 4,
        segments: 1,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: Some(SpeechInputs::read(vec![fallback_selection.model.clone()]).unwrap()),
        window_receipts: vec![receipt],
        mobile_timestamp_join: false,
        journal_sha256: Some(journal_content_sha256(root.path(), "receipt-fallback").unwrap()),
    };
    assert!(proof.matches(root.path(), "receipt-fallback", &fallback_selection));
    let job = jobs
        .enqueue_stopped_take("receipt-fallback", &fallback_selection, policy, Some(proof))
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let captions = Arc::new(Mutex::new(Vec::new()));
    let observed_caption = Arc::clone(&captions);
    let handle = jobs
        .spawn_with_live_progress(
            &job.id,
            Vocabulary::new(&[]).unwrap(),
            None,
            LiveSpeechContext {
                had_live_result: true,
                ..Default::default()
            },
            move |event| seen.lock().unwrap().push(event),
            move |caption| observed_caption.lock().unwrap().push(caption),
        )
        .unwrap();
    let result = handle.join().unwrap().unwrap();
    assert_eq!(result.raw, "4 frames ending in 4");
    let events = events.lock().unwrap().clone();
    let started = events
        .iter()
        .find_map(|event| match event.update {
            SpeechPassUpdate::Started(pass) => Some(pass),
            _ => None,
        })
        .expect("fallback starts a HUD speech pass");
    assert_eq!(started.kind, SpeechPassKind::MissingProof);
    assert_eq!(started.frames, 4);
    assert_eq!(started.sample_rate, 10);
    assert_eq!(
        started.kind.reason(),
        Some("Reprocessing audio: live coverage could not be verified.")
    );
    assert!(events.iter().any(|event| matches!(
        event.update,
        SpeechPassUpdate::Diagnostics(LiveFinalizationDiagnostics {
            proof: LiveProofOutcome::RejectedValidation,
            rejection: ProofRejection::JournalMismatch,
            full_pass: Some(SpeechPassKind::MissingProof),
            ..
        })
    )), "{events:?}");
    assert!(
        events.iter().any(|event| matches!(
            event.update,
            SpeechPassUpdate::Decoder { completed: 1, total: 1 }
        )),
        "fallback completion advances HUD progress: {events:?}"
    );
}

#[test]
fn long_multi_gap_recording_decodes_only_local_spans_and_rejects_mismatched_receipts() {
    const RATE: u32 = 100;
    const TOTAL: u64 = 310_000; // 3100 s > 5 min
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source: Vec<i16> = (0..TOTAL)
        .map(|frame| i16::try_from(1000 + frame / 100).unwrap())
        .collect();
    let segments = [
        (0, 20_000, "prefix"),
        (30_000, 60_000, "middle"),
        (80_000, 250_000, "later"),
        (270_000, TOTAL, "suffix"),
    ];
    seal_take(
        root.path(),
        "long-receipts",
        format,
        &source,
        &segments,
    );
    let mut words: Vec<(u64, String)> = vec![
        (19_880, "l1a".into()),
        (19_940, "l1b".into()),
        (30_060, "r1a".into()),
        (30_120, "r1b".into()),
        (59_880, "l2a".into()),
        (59_940, "l2b".into()),
        (80_060, "r2a".into()),
        (80_120, "r2b".into()),
        (249_880, "l3a".into()),
        (249_940, "l3b".into()),
        (270_060, "r3a".into()),
        (270_120, "r3b".into()),
    ];
    for (gap_start, gap_end, label) in [
        (20_000u64, 30_000u64, "g1"),
        (60_000, 80_000, "g2"),
        (250_000, 270_000, "g3"),
    ] {
        let mut index = 0;
        let mut at = gap_start + 500;
        while at + 10 < gap_end {
            words.push((at, format!("{label}w{index}")));
            index += 1;
            at += 1_000;
        }
    }
    words.sort_by_key(|(frame, _)| *frame);
    let gap_text = |start: u64, end: u64| {
        words
            .iter()
            .filter(|(frame, _)| *frame >= start && *frame < end)
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let expected_gap1 = gap_text(20_000, 30_000);
    let expected_gap2 = gap_text(60_000, 80_000);
    let expected_gap3 = gap_text(250_000, 270_000);
    assert!(!expected_gap1.is_empty() && !expected_gap2.is_empty() && !expected_gap3.is_empty());
    let bw = |frame: u64, text: &str| BoundaryWord {
        start_frame: frame,
        end_frame: Some(frame + 10),
        text: text.into(),
    };
    let receipts = vec![
        WindowCommitReceipt {
            start_frame: 0,
            end_frame: 20_000,
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: Vec::new(),
            last_words: vec![bw(19_880, "l1a"), bw(19_940, "l1b")],
            content_sha256: None,
        }
        .seal_with_segment_text("prefix"),
        WindowCommitReceipt {
            start_frame: 30_000,
            end_frame: 60_000,
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: vec![bw(30_060, "r1a"), bw(30_120, "r1b")],
            last_words: vec![bw(59_880, "l2a"), bw(59_940, "l2b")],
            content_sha256: None,
        }
        .seal_with_segment_text("middle"),
        WindowCommitReceipt {
            start_frame: 80_000,
            end_frame: 250_000,
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: vec![bw(80_060, "r2a"), bw(80_120, "r2b")],
            last_words: vec![bw(249_880, "l3a"), bw(249_940, "l3b")],
            content_sha256: None,
        }
        .seal_with_segment_text("later"),
        WindowCommitReceipt {
            start_frame: 270_000,
            end_frame: TOTAL,
            validation: WindowCommitValidation::FinalTail,
            first_words: vec![bw(270_060, "r3a"), bw(270_120, "r3b")],
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text("suffix"),
    ];
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("long-receipts").unwrap();
    let proof = StoppedLiveCoverage {
        take_id: "long-receipts".into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root.path(), "long-receipts").unwrap(),
        parts: part_stamps(root.path(), "long-receipts").unwrap(),
        frames: TOTAL,
        segments: 4,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: None,
        window_receipts: receipts.clone(),
        mobile_timestamp_join: false,
        journal_sha256: Some(journal_content_sha256(root.path(), "long-receipts").unwrap()),
    };
    let (verified, diagnostics) = proof.verify_live_detailed(&mut take);
    let verified = verified.unwrap().expect("receipts cover the long take outside three gaps");
    assert_eq!(diagnostics.gap_count, 3);
    assert_eq!(diagnostics.gap_frames, 10_000 + 20_000 + 20_000);
    assert!(verified.tail.is_empty());
    let mut min_source_first = u64::MAX;
    let mut max_input_frames = 0u64;
    let mut decoded_owned_frames = 0u64;
    let mut decoded_words = 0usize;
    let mut published = Vec::new();
    let tail = verified
        .decode_repair_streaming(
            &mut take,
            RATE,
            &local_asr::Cancellation::default(),
            |pcm, window| {
                assert_eq!(pcm.len() as u64, window.input_frames);
                let first = u64::from((pcm[0] - 1000) as u16) * 100;
                assert_eq!(first % 100, 0);
                min_source_first = min_source_first.min(first);
                max_input_frames = max_input_frames.max(window.input_frames);
                decoded_owned_frames = decoded_owned_frames
                    .saturating_add(window.owned_end - window.owned_start);
                let end = first + window.input_frames;
                let decoded: Vec<TimedWord> = words
                    .iter()
                    .filter(|(frame, _)| *frame >= first && *frame + 10 <= end)
                    .map(|(frame, text)| TimedWord {
                        start_frame: (*frame - first) as u32,
                        end_frame: Some((*frame + 10 - first) as u32),
                        text: format!(" {text}"),
                    })
                    .collect();
                decoded_words += decoded.len();
                Ok(Some(decoded))
            },
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    let expected_tail = format!(
        "{expected_gap1} middle {expected_gap2} later {expected_gap3} suffix"
    );
    assert_eq!(tail, expected_tail);
    assert!(decoded_words > 0, "the decoder must return actual words on both sides of long gaps");
    assert_eq!(
        decoded_owned_frames,
        10_000 + 20_000 + 20_000,
        "only local gap spans are decoded"
    );
    assert_eq!(
        min_source_first, 19_800,
        "long multi-gap repair starts at the first local contextual span, never frame 0"
    );
    assert!(max_input_frames <= 1_048_576);
    let full = format!("prefix {expected_tail}");
    assert_eq!(published.last().map(String::as_str), Some(full.as_str()));
    for text in &published {
        assert!(full.starts_with(text), "published unverified text: {text:?}");
    }

    let mut mismatched = proof;
    mismatched.window_receipts[1].start_frame += 1;
    let mut take = store.recover("long-receipts").unwrap();
    let (verified, diagnostics) = mismatched.verify_live_detailed(&mut take);
    assert!(verified.unwrap().is_none());
    assert_eq!(diagnostics.rejection, ProofRejection::JournalMismatch);
}

fn joined_left_crossing_receipt_fixture(root: &Path, id: &str) -> StoppedLiveCoverage {
    const RATE: u32 = 100;
    const OWNED_END: u64 = 400;
    const TOTAL: u64 = 1_000;
    let format = PcmFormat {
        sample_rate: RATE,
        channels: 1,
    };
    // A real boundary-safe join selects the shared "bar" after owned.end and
    // commits the preceding left-window words, including "foo" starting at 410
    // which is already beyond the segment's owned end 400.
    let left = WindowText::new(
        0,
        0..OWNED_END,
        vec![
            TimedWord {
                start_frame: 300,
                end_frame: Some(320),
                text: " before".into(),
            },
            TimedWord {
                start_frame: 410,
                end_frame: Some(420),
                text: " foo".into(),
            },
            TimedWord {
                start_frame: 430,
                end_frame: Some(440),
                text: " bar".into(),
            },
        ],
    );
    let mut next = WindowText::new(
        300,
        OWNED_END..800,
        vec![
            TimedWord {
                start_frame: 120,
                end_frame: Some(130),
                text: " other".into(),
            },
            TimedWord {
                start_frame: 130,
                end_frame: Some(140),
                text: " bar".into(),
            },
        ],
    );
    let (segment, receipt) = left
        .join_sealed(&mut next, RATE, None)
        .expect("the shared after-seam word commits the joined left window");
    assert_eq!((segment.start_frame, segment.end_frame), (0, OWNED_END));
    assert_eq!(segment.text, "before foo");
    assert_eq!(receipt.validation, WindowCommitValidation::SharedWordJoin);
    assert!(
        receipt
            .last_words
            .iter()
            .any(|word| word.text == "foo" && word.start_frame >= OWNED_END),
        "fixture must have an actual joined-left receipt word crossing the segment end: {:?}",
        receipt.last_words
    );
    let source = vec![1_000i16; TOTAL as usize];
    seal_take(
        root,
        id,
        format,
        &source,
        &[(0, OWNED_END, segment.text.as_str())],
    );
    let selection = test_selection(root);
    std::fs::write(&selection.model, b"crossing-boundary model").unwrap();
    StoppedLiveCoverage {
        take_id: id.into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root, id).unwrap(),
        parts: part_stamps(root, id).unwrap(),
        frames: TOTAL,
        segments: 1,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: Some(SpeechInputs::read(vec![selection.model]).unwrap()),
        window_receipts: vec![receipt.seal_with_segment_text(&segment.text)],
        mobile_timestamp_join: false,
        journal_sha256: Some(journal_content_sha256(root, id).unwrap()),
    }
}

#[test]
fn joined_left_receipt_word_crossing_trailing_gap_start_forces_full_replay() {
    use crate::finalization::{LiveProofOutcome, LiveSpeechContext, SpeechPassKind};
    const RATE: u32 = 100;
    let root = tempfile::tempdir().unwrap();
    let proof = joined_left_crossing_receipt_fixture(root.path(), "crossing-join");
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("crossing-join").unwrap();
    let (verified, diagnostics) = proof.verify_live_detailed(&mut take);
    match verified.unwrap() {
        None => {
            assert_eq!(
                diagnostics.rejection,
                ProofRejection::BoundaryOwnership,
                "a joined-left receipt word starting in the trailing repair hole must reject reuse with a typed reason"
            );
            let context = LiveSpeechContext {
                had_live_result: true,
                worker_or_timing_failure: true,
                ..Default::default()
            };
            let outcome = context.proof_outcome(true, true, false);
            assert_eq!(outcome, LiveProofOutcome::RejectedValidation);
            assert_eq!(
                context.full_pass_kind(outcome, false),
                SpeechPassKind::MissingProof,
                "rejected receipt ownership must classify as a full-replay verification fallback"
            );
            assert_eq!(
                SpeechPassKind::MissingProof.reason(),
                Some("Reprocessing audio: live coverage could not be verified.")
            );
        }
        Some(verified) => {
            let mut published = Vec::new();
            let tail = verified
                .decode_repair_streaming(
                    &mut take,
                    RATE,
                    &Cancellation::default(),
                    |_pcm, _window| {
                        Ok(Some(vec![
                            TimedWord {
                                start_frame: 100,
                                end_frame: Some(120),
                                text: " before".into(),
                            },
                            TimedWord {
                                start_frame: 210,
                                end_frame: Some(220),
                                text: " foo".into(),
                            },
                            TimedWord {
                                start_frame: 400,
                                end_frame: Some(420),
                                text: " tail".into(),
                            },
                        ]))
                    },
                    |text| published.push(text.to_owned()),
                )
                .expect("direct reconciled repair decodes the trailing hole");
            let combined = format!("{} {}", verified.text, tail);
            assert_eq!(
                combined
                    .split_whitespace()
                    .filter(|word| *word == "foo")
                    .count(),
                1,
                "a left-owned word crossing into the repair gap must not be duplicated: {combined:?} (published {published:?})"
            );
        }
    }
}

#[test]
fn joined_left_receipt_word_crossing_gap_start_fails_closed_when_local_decoder_omits_it() {
    const RATE: u32 = 100;
    let root = tempfile::tempdir().unwrap();
    let proof = joined_left_crossing_receipt_fixture(root.path(), "crossing-disagree");
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("crossing-disagree").unwrap();
    let (verified, diagnostics) = proof.verify_live_detailed(&mut take);
    match verified.unwrap() {
        None => assert_eq!(
            diagnostics.rejection,
            ProofRejection::BoundaryOwnership,
            "crossing left-owned receipt words must fail closed even when the local decoder omits them"
        ),
        Some(verified) => {
            let mut published = Vec::new();
            let result = verified.decode_repair_streaming(
                &mut take,
                RATE,
                &Cancellation::default(),
                |_pcm, _window| {
                    Ok(Some(vec![TimedWord {
                        start_frame: 100,
                        end_frame: Some(120),
                        text: " before".into(),
                    }]))
                },
                |text| published.push(text.to_owned()),
            );
            assert!(
                result.is_err(),
                "omitting the crossing left-owned boundary word must not silently authorize reuse: {result:?}, published {published:?}"
            );
        }
    }
}

#[test]
fn receipt_proof_rejects_identity_timing_and_journal_mismatches_before_full_replay() {
    const RATE: u32 = 100;
    const TOTAL: u64 = 1_000;
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source: Vec<i16> = (0..TOTAL)
        .map(|frame| i16::try_from(1000 + frame / 32).unwrap())
        .collect();
    std::fs::write(&selection.model, b"model A").unwrap();
    let timed_inputs = SpeechInputs::read(vec![selection.model.clone()]).unwrap();
    seal_take(
        root.path(),
        "receipt-proof",
        format,
        &source,
        &[(0, 500, "one"), (500, TOTAL, "two")],
    );
    let receipt = |start_frame, end_frame, text| {
        WindowCommitReceipt {
            start_frame,
            end_frame,
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: Vec::new(),
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text(text)
    };
    let proof = StoppedLiveCoverage {
        take_id: "receipt-proof".into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root.path(), "receipt-proof").unwrap(),
        parts: part_stamps(root.path(), "receipt-proof").unwrap(),
        frames: TOTAL,
        segments: 2,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: Some(timed_inputs),
        window_receipts: vec![receipt(0, 500, "one"), receipt(500, TOTAL, "two")],
        mobile_timestamp_join: false,
        journal_sha256: Some(journal_content_sha256(root.path(), "receipt-proof").unwrap()),
    };
    assert!(proof.matches(root.path(), "receipt-proof", &selection));
    let mut other_route = selection.clone();
    other_route.language = Some("fr".into());
    assert!(
        !proof.matches(root.path(), "receipt-proof", &other_route),
        "a changed recognition route must fall back to full replay"
    );
    let mut other_engine = selection.clone();
    other_engine.executable = root.path().join("other-engine");
    assert!(!proof.matches(root.path(), "receipt-proof", &other_engine));
    std::fs::write(&selection.model, b"model B").unwrap();
    assert!(
        !proof.matches(root.path(), "receipt-proof", &selection),
        "changed model inputs must fall back to full replay"
    );
    // Replacing the model with a new file identity must reject the old claim even
    // when its name and bytes are unchanged; this does not depend on timestamp
    // granularity.
    let replacement = root.path().join("replacement-model");
    std::fs::write(&replacement, b"model B").unwrap();
    std::fs::remove_file(&selection.model).unwrap();
    std::fs::rename(&replacement, &selection.model).unwrap();
    assert!(
        !proof.matches(root.path(), "receipt-proof", &selection),
        "a replaced model file identity must fall back to full replay"
    );
    std::fs::write(&selection.model, b"model C").unwrap();
    let refreshed = StoppedLiveCoverage {
        timed_inputs: Some(SpeechInputs::read(vec![selection.model.clone()]).unwrap()),
        ..proof.clone()
    };
    assert!(refreshed.matches(root.path(), "receipt-proof", &selection));

    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("receipt-proof").unwrap();
    let (verified, diagnostics) = proof.verify_live_detailed(&mut take);
    assert!(verified.unwrap().is_some());
    assert_eq!(diagnostics.rejection, ProofRejection::None);

    let mut untimed = proof.clone();
    untimed.timestamp_owned = false;
    let mut take = store.recover("receipt-proof").unwrap();
    let (verified, diagnostics) = untimed.verify_live_detailed(&mut take);
    assert!(verified.unwrap().is_none());
    assert_eq!(diagnostics.rejection, ProofRejection::UnsupportedTiming);

    // A dropped writer leaves the journal interrupted with the same frame and
    // segment count, so only the completed-state check rejects its receipts.
    {
        let mut recorder = store.start("receipt-interrupted", format).unwrap();
        recorder.append_pcm(&source).unwrap();
        recorder.commit_segment(0, 500, "one").unwrap();
        recorder.commit_segment(500, TOTAL, "two").unwrap();
    }
    let interrupted = StoppedLiveCoverage {
        take_id: "receipt-interrupted".into(),
        version: ImportVersion::capture(root.path(), "receipt-interrupted").unwrap(),
        parts: part_stamps(root.path(), "receipt-interrupted").unwrap(),
        ..proof.clone()
    };
    let mut take = store.recover("receipt-interrupted").unwrap();
    let (verified, diagnostics) = interrupted.verify_live_detailed(&mut take);
    assert!(verified.unwrap().is_none());
    assert_eq!(diagnostics.rejection, ProofRejection::JournalMismatch);

    // Without a matching live result or timed monitor proof, Stop cannot nominate reuse.
    let monitor = LiveMonitor::new(None);
    assert!(
        StoppedLiveCoverage::from_stop(
            root.path(),
            "receipt-proof",
            &selection,
            &monitor,
            store.recover("receipt-proof").unwrap().summary(),
        )
        .is_none()
    );
}

#[test]
fn receipt_binding_rejects_unsealed_content_and_inconsistent_validation_modes() {
    const RATE: u32 = 100;
    const TOTAL: u64 = 1_000;
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source: Vec<i16> = (0..TOTAL)
        .map(|frame| i16::try_from(1000 + frame / 32).unwrap())
        .collect();
    seal_take(
        root.path(),
        "receipt-binding",
        format,
        &source,
        &[(0, 500, "one"), (500, TOTAL, "two")],
    );
    let store = Store::open(root.path()).unwrap();
    let receipt = |start_frame, end_frame, validation, digest| WindowCommitReceipt {
        start_frame,
        end_frame,
        validation,
        first_words: Vec::new(),
        last_words: Vec::new(),
        content_sha256: digest,
    };
    let sealed = |start_frame, end_frame, validation, text| {
        WindowCommitReceipt {
            start_frame,
            end_frame,
            validation,
            first_words: Vec::new(),
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text(text)
    };
    let proof_with = |receipts, mobile_timestamp_join| StoppedLiveCoverage {
        take_id: "receipt-binding".into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root.path(), "receipt-binding").unwrap(),
        parts: part_stamps(root.path(), "receipt-binding").unwrap(),
        frames: TOTAL,
        segments: 2,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: None,
        window_receipts: receipts,
        mobile_timestamp_join,
        journal_sha256: Some(journal_content_sha256(root.path(), "receipt-binding").unwrap()),
    };
    for (label, receipts, mobile) in [
        (
            "unsealed legacy receipt digest",
            vec![
                receipt(0, 500, WindowCommitValidation::SharedWordJoin, Some([0; 32])),
                receipt(500, TOTAL, WindowCommitValidation::SharedWordJoin, Some([0; 32])),
            ],
            false,
        ),
        (
            "timestamp-owned receipt in boundary-safe mode",
            vec![
                sealed(0, 500, WindowCommitValidation::TimestampOwned, "one"),
                sealed(500, TOTAL, WindowCommitValidation::SharedWordJoin, "two"),
            ],
            false,
        ),
        (
            "shared-word receipt in mobile timestamp mode",
            vec![
                sealed(0, 500, WindowCommitValidation::SharedWordJoin, "one"),
                sealed(500, TOTAL, WindowCommitValidation::TimestampOwned, "two"),
            ],
            true,
        ),
    ] {
        let proof = proof_with(receipts, mobile);
        let mut take = store.recover("receipt-binding").unwrap();
        let (verified, diagnostics) = proof.verify_live_detailed(&mut take);
        assert!(
            verified.unwrap().is_none(),
            "{label} must not authorize reuse"
        );
        assert_eq!(
            diagnostics.rejection,
            ProofRejection::JournalMismatch,
            "{label}"
        );
        let rendered = format!("{diagnostics:?}");
        assert!(!rendered.contains("one") && !rendered.contains("two"));
    }
}

#[test]
fn journal_content_digest_rejects_changed_index_content_independent_of_metadata() {
    use sha2::{Digest, Sha256};
    const RATE: u32 = 100;
    const TOTAL: u64 = 1_000;
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    std::fs::write(&selection.model, b"model A").unwrap();
    let timed_inputs = SpeechInputs::read(vec![selection.model.clone()]).unwrap();
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source: Vec<i16> = (0..TOTAL)
        .map(|frame| i16::try_from(1000 + frame / 32).unwrap())
        .collect();
    seal_take(
        root.path(),
        "digest-proof",
        format,
        &source,
        &[(0, 500, "one"), (500, TOTAL, "two")],
    );
    let journal = crate::recording::tracks::release::journal_path(root.path(), "digest-proof");
    let digest: [u8; 32] = Sha256::digest(std::fs::read(&journal).unwrap()).into();
    let proof = StoppedLiveCoverage {
        take_id: "digest-proof".into(),
        selection: selection.clone(),
        version: ImportVersion::capture(root.path(), "digest-proof").unwrap(),
        parts: part_stamps(root.path(), "digest-proof").unwrap(),
        frames: TOTAL,
        segments: 2,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: Some(timed_inputs),
        window_receipts: Vec::new(),
        mobile_timestamp_join: false,
        journal_sha256: Some(digest),
    };
    assert!(proof.matches(root.path(), "digest-proof", &selection));
    let mut changed = std::fs::read(&journal).unwrap();
    *changed.last_mut().unwrap() ^= 0x01;
    std::fs::write(&journal, changed).unwrap();
    let mut candidate = proof;
    // Refresh metadata-bound fields so only the content digest can detect the
    // changed journal content; this replaces an mtime-granularity witness.
    candidate.version = ImportVersion::capture(root.path(), "digest-proof").unwrap();
    candidate.parts = part_stamps(root.path(), "digest-proof").unwrap();
    assert!(
        !candidate.matches(root.path(), "digest-proof", &selection),
        "changed journal content must invalidate the persisted proof even when metadata matches"
    );
}

struct AnchorFixture {
    root: tempfile::TempDir,
    proof: StoppedLiveCoverage,
}

fn boundary_word(start_frame: u64, text: &str) -> BoundaryWord {
    BoundaryWord {
        start_frame,
        end_frame: Some(start_frame + 10),
        text: text.into(),
    }
}

fn anchor_fixture(
    id: &str,
    left_last_words: Vec<BoundaryWord>,
    right_first_words: Vec<BoundaryWord>,
) -> AnchorFixture {
    const RATE: u32 = 100;
    const TOTAL: u64 = 2_000;
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source: Vec<i16> = (0..TOTAL)
        .map(|frame| i16::try_from(1000 + frame).unwrap())
        .collect();
    seal_take(
        root.path(),
        id,
        format,
        &source,
        &[
            (0, 800, "anchorL1 boundaryL"),
            (1_400, TOTAL, "boundaryR anchorR anchorR2 tailR"),
        ],
    );
    let receipts = vec![
        WindowCommitReceipt {
            start_frame: 0,
            end_frame: 800,
            validation: WindowCommitValidation::SharedWordJoin,
            first_words: Vec::new(),
            last_words: left_last_words,
            content_sha256: None,
        }
        .seal_with_segment_text("anchorL1 boundaryL"),
        WindowCommitReceipt {
            start_frame: 1_400,
            end_frame: TOTAL,
            validation: WindowCommitValidation::FinalTail,
            first_words: right_first_words,
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text("boundaryR anchorR anchorR2 tailR"),
    ];
    let proof = StoppedLiveCoverage {
        take_id: id.into(),
        selection,
        version: ImportVersion::capture(root.path(), id).unwrap(),
        parts: part_stamps(root.path(), id).unwrap(),
        frames: TOTAL,
        segments: 2,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: None,
        window_receipts: receipts,
        mobile_timestamp_join: false,
        journal_sha256: Some(journal_content_sha256(root.path(), id).unwrap()),
    };
    AnchorFixture { root, proof }
}

fn context_dependent_words(
    first: u64,
    input_frames: u64,
    edge_guard: u64,
    replace: impl Fn(&'static str) -> Option<&'static str>,
) -> Vec<TimedWord> {
    const WORDS: &[(u64, &str)] = &[
        (610, "edgeLeft"),
        (700, "anchorL1"),
        (780, "boundaryL"),
        (900, "middleA"),
        (1_100, "middleB"),
        (1_410, "boundaryR"),
        (1_480, "anchorR"),
        (1_520, "anchorR2"),
        (1_590, "edgeRight"),
    ];
    let end = first + input_frames;
    WORDS
        .iter()
        .filter_map(|&(absolute, token)| {
            let relative_end = absolute + 10;
            if absolute < first || relative_end > end {
                return None;
            }
            // Context-dependent decoders can change or drop words close to the
            // local input edges where the new context no longer matches the
            // adjacent live window context. Stable interior words remain.
            if absolute < first + edge_guard || absolute >= end.saturating_sub(edge_guard) {
                return None;
            }
            let text = replace(token).unwrap_or(token);
            Some(TimedWord {
                start_frame: (absolute - first) as u32,
                end_frame: Some((relative_end - first) as u32),
                text: format!(" {text}"),
            })
        })
        .collect()
}

#[test]
fn anchored_context_reconciles_edge_word_drift_and_reuses_only_local_span() {
    let fixture = anchor_fixture(
        "anchor-drift",
        vec![
            boundary_word(700, "anchorL1"),
            boundary_word(780, "boundaryL"),
        ],
        vec![
            boundary_word(1_410, "boundaryR"),
            boundary_word(1_480, "anchorR"),
            boundary_word(1_520, "anchorR2"),
        ],
    );
    let store = Store::open(fixture.root.path()).unwrap();
    let mut take = store.recover("anchor-drift").unwrap();
    let verified = fixture
        .proof
        .verified_live(&mut take)
        .unwrap()
        .expect("receipt proof must be accepted before local repair");
    let mut requests = Vec::new();
    let mut published = Vec::new();
    let tail = verified
        .decode_repair_streaming(
            &mut take,
            100,
            &Cancellation::default(),
            |pcm, window| {
                assert_eq!(pcm.len() as u64, window.input_frames);
                let first = u64::from((pcm[0] - 1000) as u16);
                requests.push((first, first + window.input_frames));
                Ok(Some(context_dependent_words(
                    first,
                    window.input_frames,
                    30,
                    |_| None,
                )))
            },
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    assert_eq!(requests, vec![(600, 1_600)], "only the local contextual span is decoded");
    let full = "anchorL1 boundaryL middleA middleB boundaryR anchorR anchorR2 tailR";
    assert_eq!(tail, "middleA middleB boundaryR anchorR anchorR2 tailR");
    assert_eq!(
        format!("{} {tail}", verified.text),
        full,
        "edge drift must not duplicate or drop an interior anchored boundary word"
    );
    assert_eq!(published.last().map(String::as_str), Some(full));
}

#[test]
fn anchored_interior_disagreement_fails_closed_without_publication() {
    let fixture = anchor_fixture(
        "anchor-disagree",
        vec![
            boundary_word(700, "anchorL1"),
            boundary_word(780, "boundaryL"),
        ],
        vec![
            boundary_word(1_410, "boundaryR"),
            boundary_word(1_480, "anchorR"),
            boundary_word(1_520, "anchorR2"),
        ],
    );
    let store = Store::open(fixture.root.path()).unwrap();
    let mut take = store.recover("anchor-disagree").unwrap();
    let verified = fixture.proof.verified_live(&mut take).unwrap().unwrap();
    let mut published = Vec::new();
    let result = verified.decode_repair_streaming(
        &mut take,
        100,
        &Cancellation::default(),
        |pcm, window| {
            let first = u64::from((pcm[0] - 1000) as u16);
            Ok(Some(context_dependent_words(
                first,
                window.input_frames,
                30,
                |token| match token {
                    "anchorL1" => Some("wrongAnchor"),
                    _ => None,
                },
            )))
        },
        |text| published.push(text.to_owned()),
    );
    assert!(
        result.is_err(),
        "a changed stable interior anchor must not authorize reuse"
    );
    assert!(published.is_empty(), "failed reconciliation must not publish text");
}

#[test]
fn unmatched_right_owned_boundary_word_fails_closed() {
    let fixture = anchor_fixture(
        "unmatched-right-word",
        vec![
            boundary_word(700, "anchorL1"),
            boundary_word(780, "boundaryL"),
        ],
        vec![
            boundary_word(1_390, "nearBoundary"),
            boundary_word(1_410, "boundaryR"),
            boundary_word(1_480, "anchorR"),
        ],
    );
    let store = Store::open(fixture.root.path()).unwrap();
    let mut take = store.recover("unmatched-right-word").unwrap();
    let verified = fixture.proof.verified_live(&mut take).unwrap().unwrap();
    let result = verified.decode_repair_streaming(
        &mut take,
        100,
        &Cancellation::default(),
        |pcm, window| {
            let first = u64::from((pcm[0] - 1000) as u16);
            Ok(Some(context_dependent_words(
                first,
                window.input_frames,
                0,
                |_| None,
            )))
        },
        |_| {},
    );
    assert!(
        result.is_err(),
        "every right-owned word before the gap boundary must be matched or rejected"
    );
}

#[test]
fn punctuation_only_boundary_tokens_do_not_compare_equal() {
    let fixture = anchor_fixture(
        "punctuation-boundary",
        vec![
            boundary_word(700, "anchorL1"),
            boundary_word(780, "..."),
        ],
        vec![
            boundary_word(1_410, "boundaryR"),
            boundary_word(1_480, "anchorR"),
        ],
    );
    let store = Store::open(fixture.root.path()).unwrap();
    let mut take = store.recover("punctuation-boundary").unwrap();
    let verified = fixture.proof.verified_live(&mut take).unwrap().unwrap();
    let result = verified.decode_repair_streaming(
        &mut take,
        100,
        &Cancellation::default(),
        |pcm, window| {
            let first = u64::from((pcm[0] - 1000) as u16);
            Ok(Some(context_dependent_words(
                first,
                window.input_frames,
                0,
                |token| match token {
                    "boundaryL" => Some("!"),
                    _ => None,
                },
            )))
        },
        |_| {},
    );
    assert!(
        result.is_err(),
        "punctuation-only or changed boundary tokens must fail closed instead of matching empty identities"
    );
}

#[test]
fn mobile_timestamp_repair_owns_gap_words_by_start_while_boundary_safe_repair_fails_closed() {
    const RATE: u32 = 16_000;
    const TOTAL: u64 = 64_000;
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source: Vec<i16> = (0..TOTAL)
        .map(|frame| i16::try_from(1000 + frame / 32).unwrap())
        .collect();
    seal_take(
        root.path(),
        "mobile-repair",
        format,
        &source,
        &[(0, 16_000, "alpha"), (48_000, TOTAL, "omega")],
    );
    let bw = |frame: u64, text: &str| BoundaryWord {
        start_frame: frame,
        end_frame: Some(frame + 120),
        text: text.into(),
    };
    let receipts = vec![
        WindowCommitReceipt {
            start_frame: 0,
            end_frame: 16_000,
            validation: WindowCommitValidation::TimestampOwned,
            first_words: Vec::new(),
            last_words: vec![bw(10_000, "left1"), bw(13_000, "left2")],
            content_sha256: None,
        }
        .seal_with_segment_text("alpha"),
        WindowCommitReceipt {
            start_frame: 48_000,
            end_frame: TOTAL,
            validation: WindowCommitValidation::TimestampOwned,
            first_words: vec![bw(50_000, "right1"), bw(55_000, "right2")],
            last_words: Vec::new(),
            content_sha256: None,
        }
        .seal_with_segment_text("omega"),
    ];
    let proof = StoppedLiveCoverage {
        take_id: "mobile-repair".into(),
        selection,
        version: ImportVersion::capture(root.path(), "mobile-repair").unwrap(),
        parts: part_stamps(root.path(), "mobile-repair").unwrap(),
        frames: TOTAL,
        segments: 2,
        decoded_end: 0,
        checked_joins: false,
        quiet_join_ms: DEFAULT_QUIET_JOIN_MS,
        timestamp_owned: true,
        independent_timed_boundary: true,
        seam_repair: true,
        safe_seams: Vec::new(),
        timed_inputs: None,
        window_receipts: receipts,
        mobile_timestamp_join: true,
        journal_sha256: Some(journal_content_sha256(root.path(), "mobile-repair").unwrap()),
    };
    let store = Store::open(root.path()).unwrap();
    let decode = |pcm: &[i16]| {
        assert_eq!(u64::from((pcm[0] - 1000) as u16) * 32, 0);
        let words = vec![
            TimedWord { start_frame: 10_000, end_frame: Some(10_120), text: " left1".into() },
            TimedWord { start_frame: 13_000, end_frame: Some(13_120), text: " left2".into() },
            TimedWord { start_frame: 20_000, end_frame: Some(20_120), text: " middle".into() },
            TimedWord { start_frame: 30_000, end_frame: Some(30_120), text: " after".into() },
            TimedWord { start_frame: 50_000, end_frame: Some(50_120), text: " right1".into() },
            TimedWord { start_frame: 55_000, end_frame: Some(55_120), text: " right2".into() },
        ];
        Ok(Some(words))
    };
    let mut take = store.recover("mobile-repair").unwrap();
    let verified = proof.verified_live(&mut take).unwrap().unwrap();
    assert_eq!(verified.text, "alpha");
    assert_eq!(verified.suffix_text, "omega");
    assert_eq!(verified.tail_frames, 32_000);
    let mut published = Vec::new();
    let tail = verified
        .decode_repair_streaming(
            &mut take,
            RATE,
            &Cancellation::default(),
            |pcm, _window| decode(pcm),
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    assert_eq!(tail, "middle after omega");
    assert_eq!(
        published.last().map(String::as_str),
        Some("alpha middle after omega")
    );

    let mut strict = proof;
    strict.mobile_timestamp_join = false;
    for (index, (receipt, text)) in strict
        .window_receipts
        .iter_mut()
        .zip(["alpha", "omega"])
        .enumerate()
    {
        receipt.validation = WindowCommitValidation::SharedWordJoin;
        if index == 0
            && let Some(word) = receipt.last_words.first_mut()
        {
            word.text = "differentAnchor".into();
        }
        receipt.content_sha256 = Some(receipt.computed_content_sha256(text));
    }
    let mut take = store.recover("mobile-repair").unwrap();
    let strict_verified = strict.verified_live(&mut take).unwrap().unwrap();
    let error = strict_verified
        .decode_repair_streaming(
            &mut take,
            RATE,
            &Cancellation::default(),
            |pcm, _window| decode(pcm),
            |_| {},
        )
        .expect_err("the default boundary-safe repair compares interior receipt words and fails closed");
    assert!(
        error.to_string().contains("boundary disagrees"),
        "unexpected strict error: {error}"
    );
}

#[test]
fn oversized_gap_streams_from_the_journal_without_the_8_mib_replay_limit() {
    const RATE: u32 = 8_000;
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let quiet = (u64::from(RATE) * DEFAULT_QUIET_JOIN_MS as u64).div_ceil(1000) as usize;
    let prefix = 8_000usize;
    let suffix = 8_000usize;
    let total = 4_250_000usize; // gap > 4,194,304 samples (> 8 MiB of PCM)
    let suffix_start = (total - suffix) as u64;
    let source = vec![0i16; total];
    seal_take(
        root.path(),
        "large-gap",
        format,
        &source,
        &[(0, prefix as u64, "prefix"), (suffix_start, total as u64, "suffix")],
    );
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("large-gap").unwrap();
    let proof = repair_proof(
        root.path(),
        "large-gap",
        &selection,
        total as u64,
        2,
        prefix as u64,
        vec![prefix as u64, suffix_start],
    );
    let verified = proof
        .verified_live(&mut take)
        .unwrap()
        .expect("gap over 8 MiB streams in bounded windows instead of falling back");
    assert!(verified.windowed_repair);
    assert!(verified.tail.is_empty());
    let mut windows = 0usize;
    let mut max_window_samples = 0usize;
    let mut published = Vec::new();
    let tail = verified
        .decode_repair_streaming(
            &mut take,
            RATE,
            &local_asr::Cancellation::default(),
            |pcm, window| {
                windows += 1;
                max_window_samples = max_window_samples.max(pcm.len());
                assert_eq!(pcm.len() as u64, window.input_frames);
                assert!(window.owned_end <= verified.tail_frames);
                Ok(Some(Vec::new()))
            },
            |text| published.push(text.to_owned()),
        )
        .unwrap();
    assert_eq!(tail, "suffix");
    assert!(windows > 10, "large gap must be decoded in bounded windows, got {windows}");
    assert!(
        max_window_samples <= 1_048_576,
        "one repair window must stay bounded, got {max_window_samples} samples"
    );
    assert_eq!(published.last().map(String::as_str), Some("prefix suffix"));
    let _ = quiet;
}

#[test]
fn windowed_repair_cancellation_after_first_window_publishes_no_text() {
    const RATE: u32 = 100;
    let root = tempfile::tempdir().unwrap();
    let format = PcmFormat { sample_rate: RATE, channels: 1 };
    let source = test_source(6000, &[(300, 420), (3300, 3420)]);
    let selection = test_selection(root.path());
    seal_take(
        root.path(),
        "cancel-windowed",
        format,
        &source,
        &[(0, 360, "prefix"), (3360, 6000, "suffix")],
    );
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("cancel-windowed").unwrap();
    let proof = repair_proof(
        root.path(),
        "cancel-windowed",
        &selection,
        6000,
        2,
        360,
        vec![360, 3360],
    );
    let verified = proof.verified_live(&mut take).unwrap().unwrap();
    assert!(verified.windowed_repair, "the 30-second gap must be decoded in bounded windows");
    let cancellation = local_asr::Cancellation::default();
    let cancel_decode = cancellation.clone();
    let mut calls = 0usize;
    let mut published = Vec::new();
    let result = verified.decode_repair_streaming(
        &mut take,
        RATE,
        &cancellation,
        |pcm, window| {
            assert_eq!(pcm.len() as u64, window.input_frames);
            calls += 1;
            cancel_decode.cancel();
            Ok(Some(Vec::new()))
        },
        |text| published.push(text.to_owned()),
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(calls, 1, "cancellation stops after the first window request");
    assert!(published.is_empty(), "cancelled windowed repair must not publish unverified text");
}

#[test]
fn repair_streaming_cancels_between_windows_and_publishes_no_unverified_text() {
    let root = tempfile::tempdir().unwrap();
    let format = PcmFormat { sample_rate: 100, channels: 1 };
    let source = test_source(
        3_000,
        &[(475, 525), (1_475, 1_525), (1_975, 2_025), (2_475, 2_525)],
    );
    let selection = test_selection(root.path());
    seal_take(
        root.path(),
        "cancel-gaps",
        format,
        &source,
        &[
            (0, 500, "first"),
            (1_500, 2_000, "middle"),
            (2_500, 3_000, "tail"),
        ],
    );
    let store = Store::open(root.path()).unwrap();
    let mut take = store.recover("cancel-gaps").unwrap();
    let proof = repair_proof(root.path(), "cancel-gaps", &selection, 3_000, 3, 500, vec![500, 1_500, 2_000, 2_500]);
    let verified = proof.verified_live(&mut take).unwrap().unwrap();
    let cancellation = local_asr::Cancellation::default();
    let cancel_decode = cancellation.clone();
    let mut calls = 0usize;
    let mut published = Vec::new();
    let result = verified.decode_repair_streaming(
        &mut take,
        100,
        &cancellation,
        |_, _| {
            calls += 1;
            cancel_decode.cancel();
            Ok(Some(vec![TimedWord {
                start_frame: 100,
                end_frame: Some(120),
                text: " gap".into(),
            }]))
        },
        |text| published.push(text.to_owned()),
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
    assert_eq!(calls, 1, "cancellation must stop before decoding later gaps");
    assert!(published.is_empty(), "cancelled repair must not publish unverified text");
}

#[test]
fn repair_window_thresholds_follow_48khz_stereo_and_16khz_mono_normalization() {
    let root = tempfile::tempdir().unwrap();
    let selection = test_selection(root.path());
    for (id, rate, channels, gap_frames, expect_windowed) in [
        ("mono-under", 16_000u32, 1u16, 176_000u64, false),
        ("mono-over", 16_000, 1, 208_000, true),
        ("stereo-under", 48_000, 2, 528_000, false),
        ("stereo-over", 48_000, 2, 580_800, true),
    ] {
        let quiet = (u64::from(rate) * DEFAULT_QUIET_JOIN_MS as u64).div_ceil(1000);
        let prefix = quiet * 4;
        let suffix = quiet * 4;
        let total = prefix + gap_frames + suffix;
        let format = PcmFormat { sample_rate: rate, channels };
        let mut source = vec![0i16; usize::try_from(total * u64::from(channels)).unwrap()];
        // Non-zero preserved audio is not needed for quiet proof; the journal
        // holds a real contiguous frame range for both formats.
        let _ = &mut source;
        seal_take(
            root.path(),
            id,
            format,
            &source,
            &[
                (0, prefix, "prefix"),
                (prefix + gap_frames, total, "suffix"),
            ],
        );
        let store = Store::open(root.path()).unwrap();
        let mut take = store.recover(id).unwrap();
        let proof = repair_proof(
            root.path(),
            id,
            &selection,
            total,
            2,
            prefix,
            vec![prefix, prefix + gap_frames],
        );
        let verified = proof
            .verified_live(&mut take)
            .unwrap()
            .unwrap_or_else(|| panic!("{id}: quiet seam proof should validate"));
        assert_eq!(verified.windowed_repair, expect_windowed, "{id}");
        let mut calls = 0usize;
        verified
            .decode_repair_streaming(
                &mut take,
                rate,
                &local_asr::Cancellation::default(),
                |_, _| {
                    calls += 1;
                    Ok(Some(Vec::new()))
                },
                |_| {},
            )
            .unwrap();
        assert_eq!(calls == 1, !expect_windowed, "{id}: request count {calls}");
    }
}
