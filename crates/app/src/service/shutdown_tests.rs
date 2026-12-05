use super::*;
use std::{process::Command, time::Instant};
use utterlane_desktop::recording::{InputFormat, PcmSink};

// A watchdog for a stuck test, independent of the application's 15-second engine compatibility probe.
const FIXTURE_WATCHDOG: Duration = Duration::from_secs(30);

pub(crate) fn synthetic_selection(root: &Path) -> (EngineSelection, fs::File) {
    let owner = fs::File::create(root.join("fixture-owner.lock")).unwrap();
    owner.lock().unwrap();
    let executable = root.join(format!("engine{}", std::env::consts::EXE_SUFFIX));
    let fixture = root.join("delayed_engine.rs");
    fs::write(&fixture, include_str!("shutdown_engine_fixture.rs")).unwrap();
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
    (
        EngineSelection {
            executable,
            model,
            language: None,
            resources: Default::default(),
        },
        owner,
    )
}

pub(crate) fn started_child(model: &Path, events: Option<&Receiver<Update>>) -> Result<fs::File, String> {
    let deadline = Instant::now() + FIXTURE_WATCHDOG;
    let ready = model.with_extension("ready");
    let mut last_notice = None;
    while !ready.try_exists().map_err(|error| error.to_string())? {
        if Instant::now() >= deadline {
            return Err(format!(
                "engine did not signal readiness; last workspace notice: {last_notice:?}"
            ));
        }
        let interval = Duration::from_millis(10);
        if let Some(events) = events {
            match events.recv_timeout(interval) {
                Ok(Update::Notice(notice)) => last_notice = Some(notice),
                Ok(Update::HudFinished(id)) => {
                    return Err(format!(
                        "{id} finished before the engine signalled readiness: {last_notice:?}"
                    ));
                }
                Ok(Update::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    return Err("workspace closed before the engine signalled readiness".into());
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => (),
            }
        } else {
            thread::sleep(interval);
        }
    }
    let witness =
        fs::File::open(model.with_extension("lock")).map_err(|error| error.to_string())?;
    match witness.try_lock() {
        Err(fs::TryLockError::WouldBlock) => Ok(witness),
        Err(error) => Err(format!("could not check the engine lock: {error}")),
        Ok(()) => Err("engine signalled readiness but no longer owns its lock".into()),
    }
}

fn wait_for_workspace(
    events: &Receiver<Update>,
    stage: &str,
    mut reached: impl FnMut(&Update) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + FIXTURE_WATCHDOG;
    let mut last_notice = None;
    loop {
        if Instant::now() >= deadline {
            return Err(format!(
                "{stage}: timed out; last workspace notice: {last_notice:?}"
            ));
        }
        let event = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| format!("{stage}: {error}; last workspace notice: {last_notice:?}"))?;
        if reached(&event) {
            return Ok(());
        }
        match event {
            Update::Notice(notice) => last_notice = Some(notice),
            Update::Quit => return Err(format!("workspace closed before {stage}")),
            _ => (),
        }
    }
}

fn assert_child_terminated(witness: &fs::File, model: &Path) {
    witness.try_lock().expect("child handle remained open");
    assert!(
        !model.with_extension("finished").exists(),
        "child exited on parent-lock release instead of being cancelled"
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
fn fresh_import_label_request_survives_quit_before_recognition_finishes() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _owner) = synthetic_selection(&root);
    let settings = Settings {
        engine: Some(selection.executable.clone()),
        model: Some(selection.model.clone()),
        ..Settings::default()
    };
    settings.save(&root).unwrap();
    let policy = settings.retention_policy();
    let source = root.join("original.wav");
    let audio = include_bytes!("../../../desktop/tests/fixtures/jfk-inaugural-1961-ask-what.wav");
    fs::write(&source, audio).unwrap();
    let store = JobStore::open(&root).unwrap();
    let old = store.enqueue_file_with_retention(&source, &selection, policy).unwrap();
    let previous = transcription::JobResult { raw: "Earlier words".into(), corrected: "Earlier words".into(), recovery_warning: None };
    retention::publish_result(&root, &old.id, policy, history::now(), &previous).unwrap();

    let (tx, rx) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    let sender = tx.clone();
    let workspace = AppData::open(&root).unwrap();
    let controller = thread::spawn(move || {
        run_with_platform(workspace, rx, sender, ui, || Ok(vec![]), || Ok(vec![]), |_| panic!("clipboard"))
    });
    let speaker = root.join("speaker.gguf");
    tx.send(Request::SpeakerModel(Some(speaker.clone()))).unwrap();
    tx.send(Request::LabelSpeakers(old.id.clone())).unwrap();
    wait_for_workspace(&events, "fresh import queued", |event| {
        matches!(event, Update::SpeakerLabelingFinished { id, error: None } if id == &old.id)
    }).unwrap();
    let child = started_child(&selection.model, Some(&events)).unwrap();
    tx.send(Request::Quit).unwrap();
    controller.join().unwrap();
    assert_child_terminated(&child, &selection.model);

    let reopened = JobStore::open(&root).unwrap();
    let fresh = reopened.list().unwrap().into_iter().find(|job| job.id != old.id).unwrap();
    assert_eq!(fresh.source, old.source);
    assert_eq!(reopened.import_relabel_model(&fresh.id).unwrap(), Some(speaker));
    assert!(reopened.result(&fresh.id).unwrap().is_none());
    assert_eq!(reopened.result(&old.id).unwrap(), Some(previous));
    assert_eq!(fs::read(source).unwrap(), audio);
}

#[test]
fn quit_reaps_delayed_engine_and_leaves_current_and_queued_journals_pending() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (selection, owner) = synthetic_selection(root);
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
    let setup = (|| {
        wait_for_workspace(&events, "startup ready", |event| {
            matches!(event, Update::Ready)
        })?;
        tx.send(Request::RetryJob("take-first".into()))
            .map_err(|error| error.to_string())?;
        let witness = started_child(&selection.model, Some(&events))?;
        tx.send(Request::RetryJob("take-second".into()))
            .map_err(|error| error.to_string())?;
        wait_for_workspace(&events, "first job active and second job queued", |event| {
            matches!(event, Update::Catalog { queue, .. } if
                queue.iter().any(|(id, _, status)| id == "take-first" && status == "Transcribing locally")
                && queue.iter().any(|(id, _, status)| id == "take-second" && status == "Queued"))
        })?;
        Ok::<_, String>(witness)
    })();
    let start = Instant::now();
    // Even an unsuccessful setup must shut down its controller before the temporary workspace is removed.
    let _ = tx.send(Request::Quit);
    let quit = wait_for_workspace(&events, "Quit acknowledgment", |event| {
        matches!(event, Update::Quit)
    });
    if quit.is_err() {
        drop(owner);
    }
    controller.join().unwrap();
    let witness = setup.expect("delayed engine and queued job must reach their setup barriers");
    quit.expect("Quit must reap the engine while the test still holds the owner lock");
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
    let (selection, _owner) = synthetic_selection(root);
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
    let label_witness = started_child(&speaker_input, None).unwrap();

    let mut sink = PcmSink::new_with_live(root, "live", selection.clone()).unwrap();
    let monitor = sink.live_monitor().unwrap();
    // One full hard-cap window, much larger than the unread child's stdin pipe.
    sink.accept(format, &vec![1000; 192000]).unwrap();
    let witness = started_child(&selection.model, None).unwrap();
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
    let (mut selection, _owner) = synthetic_selection(root);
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
    let witness = started_child(&model, None).unwrap();
    let start = Instant::now();
    drop(sink);
    assert_child_terminated(&witness, &model);
    assert!(start.elapsed() < Duration::from_secs(3));
    let take = recording::inspect(root, "probe").unwrap();
    assert_eq!(take.evidence, Evidence::Interrupted);
    assert_eq!(take.summary.unwrap().frames, 3);
}
