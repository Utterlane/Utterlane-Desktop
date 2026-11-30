use super::*;
use std::{process::Command, time::Instant};
use utterlane_desktop::recording::{InputFormat, PcmSink};

fn synthetic_selection(root: &Path) -> EngineSelection {
    let executable = root.join(format!("engine{}", std::env::consts::EXE_SUFFIX));
    let fixture = root.join("delayed_engine.rs");
    fs::write(
        &fixture,
        include_str!("../../../local-asr/src/test_delayed_engine.rs"),
    )
    .unwrap();
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "-o"])
            .arg(&executable)
            .arg(fixture)
            .status()
            .unwrap()
            .success()
    );
    let model = root.join("synthetic.gguf");
    fs::write(&model, b"GGUF").unwrap();
    EngineSelection {
        executable,
        model,
        language: None,
        resources: Default::default(),
    }
}

fn started_child(model: &Path) -> fs::File {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !model.with_extension("ready").exists() {
        assert!(Instant::now() < deadline, "engine did not start");
        thread::sleep(Duration::from_millis(5));
    }
    let witness = fs::File::open(model.with_extension("lock")).unwrap();
    assert!(witness.try_lock().is_err(), "child must still own the lock");
    witness
}

fn assert_child_terminated(witness: &fs::File, model: &Path) {
    witness.try_lock().expect("child handle remained open");
    assert!(
        !model.with_extension("finished").exists(),
        "child exited naturally instead of being cancelled"
    );
}

#[test]
fn manual_labels_cancel_on_quit_preserve_plain_and_can_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = JobStore::open(root).unwrap();
    let selection = EngineSelection {
        executable: root.join("unused.exe"),
        model: root.join("speech.gguf"),
        language: None,
        resources: Default::default(),
    };
    let plain = br#"{"raw":"hello","corrected":"Hello","recovery_warning":null}"#;
    let job_dir = |id: &str| root.join("transcription-jobs").join(id);
    for take in ["one", "two"] {
        let job = store.enqueue_take(take, &selection).unwrap();
        fs::write(job_dir(&job.id).join("result.json"), plain).unwrap();
    }
    let launch = || {
        let (tx, rx) = mpsc::channel();
        let (ui, events) = mpsc::channel();
        let workspace = AppData::open(root).unwrap();
        let sender = tx.clone();
        let controller = thread::spawn(move || {
            run_with_platform(
                workspace,
                rx,
                sender,
                ui,
                || Ok(vec![]),
                || Ok(vec![]),
                |_| panic!("clipboard"),
            )
        });
        tx.send(Request::SpeakerModel(Some(root.join("missing.gguf"))))
            .unwrap();
        (tx, events, controller)
    };
    let (tx, events, controller) = launch();
    let (entered, entry) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    tx.send(Request::FixtureLabelGate(entered, gate)).unwrap();
    tx.send(Request::LabelSpeakers("take-one".into())).unwrap();
    entry
        .recv_timeout(Duration::from_secs(3))
        .expect("manual action must reach the owned worker");
    tx.send(Request::LabelSpeakers("take-two".into())).unwrap();
    tx.send(Request::Quit).unwrap();
    while !matches!(events.recv_timeout(Duration::from_secs(3)).unwrap(), Update::Notice(reason) if reason.starts_with("Closing:"))
    {
    }
    release.send(()).unwrap();
    let mut cancelled = false;
    loop {
        match events.recv_timeout(Duration::from_secs(3)).unwrap() {
            Update::SpeakerLabelingFinished {
                id,
                error: Some(reason),
            } => {
                assert_eq!(id, "take-one");
                cancelled = reason.contains("cancelled");
            }
            Update::Quit => break,
            _ => (),
        }
    }
    controller.join().unwrap();
    assert!(cancelled);
    for id in ["take-one", "take-two"] {
        assert_eq!(fs::read(job_dir(id).join("result.json")).unwrap(), plain);
        assert!(!job_dir(id).join("speaker.lock").exists());
    }
    let (tx, events, controller) = launch();
    tx.send(Request::LabelSpeakers("take-one".into())).unwrap();
    while !matches!(events.recv_timeout(Duration::from_secs(3)).unwrap(), Update::SpeakerLabelingFinished { id, error: Some(_) } if id == "take-one")
    {
    }
    // A verified existing receipt is a successful real storage path without needing the production model.
    fs::write(job_dir("take-one").join("speaker-labels.json"), br#"{"job_id":"take-one","spans":[{"start_ms":0,"end_ms":100,"speaker":1,"text_bytes":5}]}"#).unwrap();
    tx.send(Request::LabelSpeakers("take-one".into())).unwrap();
    let mut refreshed = false;
    loop {
        match events.recv_timeout(Duration::from_secs(3)).unwrap() {
            Update::SpeakerLabels { id, segments } if id == "take-one" => {
                refreshed = segments == [(0, 100, Some(1), "hello".into())];
            }
            Update::SpeakerLabelingFinished { id, error: None } if id == "take-one" => break,
            _ => (),
        }
    }
    assert!(refreshed);
    tx.send(Request::Quit).unwrap();
    controller.join().unwrap();
    assert_eq!(
        fs::read(job_dir("take-one").join("result.json")).unwrap(),
        plain
    );
}

#[test]
fn quit_reaps_delayed_engine_and_leaves_current_and_queued_journals_pending() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let selection = synthetic_selection(root);
    Settings {
        engine: Some(selection.executable.clone()),
        model: Some(selection.model.clone()),
        ..Settings::default()
    }
    .save(root)
    .unwrap();
    let format = InputFormat {
        channels: 1,
        sample_rate: 16000,
    };
    let store = JobStore::open(root).unwrap();
    let mut originals = vec![];
    for id in ["first", "second"] {
        let mut sink = PcmSink::new(root, id).unwrap();
        sink.accept(format, &[1, 2, 3]).unwrap();
        sink.commit_segment(0, 3, "saved words").unwrap();
        sink.finish().unwrap();
        let path = root.join(format!("capture-{id}.ulc"));
        originals.push((path.clone(), fs::read(path).unwrap()));
        store.enqueue_take(id, &selection).unwrap();
    }
    let (tx, rx) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    let sender = tx.clone();
    let workspace = AppData::open(root).unwrap();
    let controller = thread::spawn(move || {
        run_with_platform(
            workspace,
            rx,
            sender,
            ui,
            || Ok(vec![]),
            || Ok(vec![]),
            |_| panic!("clipboard"),
        )
    });
    tx.send(Request::RetryJob("take-first".into())).unwrap();
    tx.send(Request::RetryJob("take-second".into())).unwrap();
    let witness = started_child(&selection.model);
    let start = Instant::now();
    tx.send(Request::Quit).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let quit = loop {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Update::Quit) => break true,
            Ok(_) => (),
            Err(_) => break false,
        }
    };
    controller.join().unwrap();
    assert!(quit, "Quit must not wait for natural engine exit");
    assert_child_terminated(&witness, &selection.model);
    eprintln!(
        "Delayed final child reaped and controller joined in {:?}",
        start.elapsed()
    );
    for (path, bytes) in originals {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    for id in ["take-first", "take-second"] {
        assert_eq!(store.get(id).unwrap().status, JobStatus::Pending);
    }
    assert!(
        !root
            .join("transcription-jobs/take-second/worker.lock")
            .exists(),
        "queued job was started"
    );
    assert!(
        !root
            .join("transcription-jobs/take-first/working.wav")
            .exists()
    );
    fs::write(selection.model.with_extension("allow"), b"resume").unwrap();
    let reopened = JobStore::open(root).unwrap();
    let result = reopened
        .run("take-first", &Vocabulary::new(&[]).unwrap())
        .unwrap();
    assert_eq!(result.raw, "synthetic recovery");
    assert_eq!(
        reopened.get("take-first").unwrap().status,
        JobStatus::Completed
    );
    assert_eq!(
        reopened.get("take-second").unwrap().status,
        JobStatus::Pending
    );
}

#[test]
fn stopping_live_reaps_blocked_pcm_writer_without_cancelling_independent_speaker_child() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let selection = synthetic_selection(root);
    let speaker_input = root.join("independent.gguf");
    fs::write(&speaker_input, b"GGUF").unwrap();
    let labels = local_asr::Cancellation::default();
    let engine = local_asr::CrispAsr::new_with_cancellation(
        &selection.executable,
        &speaker_input,
        labels.clone(),
    )
    .unwrap();
    let format = InputFormat {
        sample_rate: 16000,
        channels: 1,
    };
    let mut synthetic = PcmSink::new(root, "source").unwrap();
    synthetic.accept(format, &[1, 2, 3]).unwrap();
    synthetic.finish().unwrap();
    let wav = root.join("fixture.wav");
    recording::export_wav(root, "source", &wav).unwrap();
    let model = selection.model.clone();
    let label_worker = thread::spawn(move || engine.label_wav(&wav, model, "retained text"));
    let label_witness = started_child(&speaker_input);

    let mut sink = PcmSink::new_with_live(root, "live", selection.clone()).unwrap();
    let monitor = sink.live_monitor().unwrap();
    // One full hard-cap window, much larger than the unread child's stdin pipe.
    sink.accept(format, &vec![1000; 192000]).unwrap();
    let witness = started_child(&selection.model);
    let start = Instant::now();
    let summary = sink.finish().unwrap().summary.unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_child_terminated(&witness, &selection.model);
    assert!(!monitor.snapshot().worker_running);
    assert_eq!(
        recording::inspect(root, "live").unwrap().summary,
        Some(summary)
    );
    assert_eq!(summary.frames, 192000);
    assert_eq!(summary.segments, 0);
    assert!(
        label_witness.try_lock().is_err(),
        "stopping live must not terminate a sibling process of the same executable"
    );
    eprintln!(
        "Blocked live PCM child reaped and worker joined in {:?}",
        start.elapsed()
    );
    labels.cancel();
    assert!(label_worker.join().unwrap().is_err());
    assert_child_terminated(&label_witness, &speaker_input);
}

#[test]
fn ending_capture_during_probe_reaps_child_before_sink_returns() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut selection = synthetic_selection(root);
    let model = root.join("probe.gguf");
    fs::rename(&selection.model, &model).unwrap();
    selection.model = model.clone();
    let mut sink = PcmSink::new_with_live(root, "probe", selection).unwrap();
    sink.accept(
        InputFormat {
            sample_rate: 16000,
            channels: 1,
        },
        &[1, 2, 3],
    )
    .unwrap();
    let witness = started_child(&model);
    let start = Instant::now();
    drop(sink);
    assert_child_terminated(&witness, &model);
    assert!(start.elapsed() < Duration::from_secs(3));
    let take = recording::inspect(root, "probe").unwrap();
    assert_eq!(take.evidence, Evidence::Interrupted);
    assert_eq!(take.summary.unwrap().frames, 3);
}
