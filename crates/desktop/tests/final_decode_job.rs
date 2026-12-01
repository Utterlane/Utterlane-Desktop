//! Exercise the ordinary live PCM, journal and job publication paths. Only the native inference executable is replaced with a fixture reporting the frames actually received on stdin.
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use utterlane_desktop::{
    live::StoppedLiveCoverage,
    recording::{InputFormat, PcmSink},
    settings::Settings,
    transcription::{EngineSelection, JobStatus, JobStore},
    vocabulary::Vocabulary,
};

#[test]
fn deleting_a_legacy_result_keeps_its_job_completed_across_reopen() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let jobs = JobStore::open(root).unwrap();
    let selection = EngineSelection {
        executable: root.join("unused.exe"),
        model: root.join("unused.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = jobs.enqueue_take("old-result", &selection).unwrap();
    let payload = root.join("transcription-jobs").join(&job.id).join("result.json");
    fs::write(&payload, br#"{"raw":"Legacy speech","corrected":"Legacy speech","recovery_warning":null}"#).unwrap();
    assert!(jobs.result(&job.id).unwrap().is_some());

    jobs.delete_transcript(&job.id).unwrap();
    let reopened = JobStore::open(root).unwrap();
    assert!(!payload.exists());
    assert!(reopened.result(&job.id).unwrap().is_none());
    assert_eq!(reopened.get(&job.id).unwrap().status, JobStatus::Completed);
    assert_eq!(reopened.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    reopened.delete_transcript(&job.id).unwrap();
}

#[test]
fn stopped_jobs_decode_only_an_eligible_tail_and_keep_the_complete_fallback() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let cli = root.join(format!("synthetic{}", std::env::consts::EXE_SUFFIX));
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "-o"])
            .arg(&cli)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recording/volatile_cli.rs"))
            .status()
            .unwrap()
            .success()
    );
    let model = root.join("count-frames.gguf");
    let selection = EngineSelection {
        executable: cli,
        model: model.clone(),
        language: None,
        resources: Default::default(),
    };
    let jobs = JobStore::open(root).unwrap();
    let vocabulary = Vocabulary::new(&[("frames".into(), "samples".into())]).unwrap();
    let mut first_proof = None;
    for (id, tail, reuse, reselect, expect) in [
        ("verified", 0, true, false, "20"),
        ("uncovered", 1, true, false, "21"),
        ("tail-needs-context", -1, true, false, "21"),
        ("tail-overflow", -2, true, false, "21"),
        ("forced", 0, false, false, "21"),
        ("reselected", 0, true, true, "21"),
        ("other-model", 0, true, false, "21"),
        ("other-language", 0, true, false, "21"),
        ("other-journal", 0, true, false, "21"),
        ("replaced-journal", 0, true, false, "21"),
        ("failed-pass", 1, true, false, "21"),
    ] {
        fs::write(&model, b"GGUF").unwrap();
        let mut sink = PcmSink::new_with_live(root, id, selection.clone()).unwrap();
        let monitor = sink.live_monitor().unwrap();
        let format = InputFormat {
            sample_rate: 10,
            channels: 1,
        };
        let mut pcm = [0; 20];
        pcm[0] = 1000;
        sink.accept(format, &pcm).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            sink.poll_live();
            let status = monitor.snapshot();
            assert!(status.error.is_none(), "{:?}", status.error);
            if status.committed_segments == 1 {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        sink.accept(format, &[tail]).unwrap();
        let (progress, remaining) = monitor.stop_estimate().expect("live decode already measured");
        assert_eq!((progress.completed, progress.total), (20, 21));
        assert!(!remaining.is_zero());
        let summary = sink.finish().unwrap().summary.unwrap();
        let mut candidate = StoppedLiveCoverage::from_stop(root, id, &selection, &monitor, summary);
        assert!(candidate.is_some(), "{id}: contiguous live prefix should be eligible");
        let mut requested = selection.clone();
        match id {
            "verified" => first_proof = candidate.clone(),
            "other-language" => requested.language = Some("fr".into()),
            "other-journal" => candidate = first_proof.clone(),
            "other-model" => {
                let folder = root.join("replacement");
                fs::create_dir(&folder).unwrap();
                requested.model = folder.join("count-frames.gguf");
                fs::write(&requested.model, b"GGUF replacement").unwrap();
            }
            _ => {}
        }
        let job = jobs
            .enqueue_stopped_take(
                id,
                &requested,
                Settings::default().retention_policy(),
                if reuse { candidate } else { None },
            )
            .unwrap();
        if reselect {
            jobs.reselect(&job.id, &selection).unwrap();
        }
        if id == "replaced-journal" {
            // Keep the same ID, frame count, segment count and boundaries; the candidate belongs to the old file.
            let store = capture_store::Store::open(root).unwrap();
            store.discard(id).unwrap();
            let mut replacement = store.start(id, summary.format).unwrap();
            replacement.append_pcm(&[42; 20]).unwrap();
            replacement.append_pcm(&[0]).unwrap();
            replacement
                .commit_segment(0, 20, "different journal")
                .unwrap();
            replacement.finish().unwrap();
        }
        if id == "verified" || id == "failed-pass" {
            // Even a fresh model probe now fails: only the completely covered recording can still deliver.
            fs::remove_file(&model).unwrap();
        }
        let reopened = JobStore::open(root).unwrap();
        if id == "failed-pass" {
            assert!(reopened.run(&job.id, &vocabulary).is_err());
            assert_eq!(reopened.get(&job.id).unwrap().status, JobStatus::Pending);
            assert_eq!(
                capture_store::Store::open(root)
                    .unwrap()
                    .recover(id)
                    .unwrap()
                    .summary(),
                summary
            );
            continue;
        }
        let result = reopened.run(&job.id, &vocabulary).unwrap();
        let expected = if id == "uncovered" {
            "20 frames ending in 0 1 frames ending in 1".to_owned()
        } else {
            format!("{expect} frames ending in {tail}")
        };
        assert_eq!(result.raw, expected, "{id}");
        assert_eq!(result.corrected, expected.replace("frames", "samples"));
        assert_eq!(reopened.get(&job.id).unwrap().status, JobStatus::Completed);
        assert_eq!(reopened.result(&job.id).unwrap(), Some(result));
        assert_eq!(
            capture_store::Store::open(root)
                .unwrap()
                .recover(id)
                .unwrap()
                .summary(),
            summary
        );
    }
}
