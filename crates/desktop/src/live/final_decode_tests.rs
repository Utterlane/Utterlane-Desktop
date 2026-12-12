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
