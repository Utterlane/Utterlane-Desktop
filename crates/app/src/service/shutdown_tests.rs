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
fn completed_fresh_import_label_intent_is_requeued_after_quit() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _owner) = synthetic_selection(&root);
    let store = JobStore::open(&root).unwrap();
    let policy = Settings::default().retention_policy();
    let source = root.join("original.wav");
    let audio = include_bytes!("../../../desktop/tests/fixtures/jfk-inaugural-1961-ask-what.wav");
    fs::write(&source, audio).unwrap();
    let old = store.enqueue_file_with_retention(&source, &selection, policy).unwrap();
    let plain = transcription::JobResult { raw: "Recognized words".into(), corrected: "Recognized words".into(), recovery_warning: None };
    retention::publish_result(&root, &old.id, policy, history::now(), &plain).unwrap();
    let fresh = run_label_fixture(&root, |tx, events| {
        wait_for_workspace(events, "workspace ready", |event| matches!(event, Update::Ready)).unwrap();
        let fresh = store.enqueue_import_relabel(&old.id, Some(&selection), policy, &root.join("speaker.gguf")).unwrap().unwrap();
        retention::publish_result(&root, &fresh.id, policy, history::now(), &plain).unwrap();
        let (entered, entry) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        tx.send(Request::FixtureLabelGate(entered, gate)).unwrap();
        tx.send(Request::FixtureCompleted(fresh.id.clone(), plain.clone())).unwrap();
        entry.recv_timeout(Duration::from_secs(3)).unwrap();
        tx.send(Request::Quit).unwrap();
        wait_for_workspace(events, "Quit with completed fresh recognition", |event| {
            matches!(event, Update::Notice(reason) if reason.starts_with("Closing:"))
        }).unwrap();
        release.send(()).unwrap();
        fresh
    });

    // At reopen the plain result is already committed and no ASR completion callback will run.
    let result = run_label_fixture(&root, |_, events| {
        wait_for_workspace(events, "completed fresh job label attempt", |event| {
            matches!(event, Update::SpeakerLabelingFinished { id, error: Some(reason) }
                if id == &fresh.id && reason.contains("verified word timing"))
        })
    });
    result.unwrap();
    assert_eq!(store.result(&old.id).unwrap(), Some(plain.clone()));
    assert_eq!(store.result(&fresh.id).unwrap(), Some(plain));
    assert_eq!(fs::read(source).unwrap(), audio);
}

fn run_label_fixture<T>(root: &Path, run: impl FnOnce(&Sender<Request>, &Receiver<Update>) -> T) -> T {
    let (tx, rx) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    let sender = tx.clone();
    let workspace = AppData::open(root).unwrap();
    let controller = thread::spawn(move || {
        run_with_platform(workspace, rx, sender, ui, || Ok(vec!["Fixture mic".into()]), || Ok(vec![]), |_| panic!("clipboard"))
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&tx, &events)));
    let _ = tx.send(Request::Quit);
    controller.join().unwrap();
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[test]
fn quit_does_not_wait_indefinitely_for_a_stalled_final_label_worker() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let (selection, _owner) = synthetic_selection(root);
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_take("stalled-label", &selection).unwrap();
    let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(root, &job.id, Settings::default().retention_policy(), history::now(), &plain).unwrap();
    let finished = run_label_fixture(root, |tx, events| {
        let (entered, entry) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        tx.send(Request::SpeakerModel(Some(root.join("speaker.gguf")))).unwrap();
        tx.send(Request::FixtureLabelGate(entered, gate)).unwrap();
        tx.send(Request::LabelSpeakers(job.id.clone())).unwrap();
        entry.recv_timeout(Duration::from_secs(3)).unwrap();
        tx.send(Request::Quit).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let quit = wait_for_workspace(events, "Quit while final speaker worker is stalled", |event| matches!(event, Update::Quit));
        // Release the fake backend after checking the deadline, even when the check failed.
        let _ = release.send(());
        assert!(Instant::now() < deadline, "Quit exceeded the final worker shutdown deadline");
        quit
    });
    finished.unwrap();
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
}

#[test]
fn quitting_final_label_worker_reaps_a_native_child_stuck_in_push() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let (selection, _owner) = synthetic_selection(root);
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_take("stuck-child-label", &selection).unwrap();
    let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(root, &job.id, Settings::default().retention_policy(), history::now(), &plain).unwrap();
    run_label_fixture(root, |tx, events| {
        let fixture = selection.clone();
        tx.send(Request::FixtureLabelTask(Box::new(move |cancel| {
            let mut stream = local_asr::speaker_stream::SpeakerStream::open(&fixture.executable, &fixture.model, cancel.clone())?;
            stream.push(&[1; 320])?;
            Ok(())
        }))).unwrap();
        tx.send(Request::SpeakerModel(Some(selection.model.clone()))).unwrap();
        tx.send(Request::LabelSpeakers(job.id.clone())).unwrap();
        let held = started_child(&selection.model, Some(events)).unwrap();
        tx.send(Request::Quit).unwrap();
        wait_for_workspace(events, "Quit reaped stalled speaker child", |event| matches!(event, Update::Quit)).unwrap();
        assert_child_terminated(&held, &selection.model);
    });
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
}

#[test]
fn quitting_reaps_the_native_label_child_even_when_its_caller_cannot_unwind() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let (selection, _owner) = synthetic_selection(root);
    fs::write(selection.model.with_extension("ack"), []).unwrap();
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_take("stalled-native-label", &selection).unwrap();
    let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(root, &job.id, Settings::default().retention_policy(), history::now(), &plain).unwrap();
    run_label_fixture(root, |tx, events| {
        let fixture = selection.clone();
        let (entered, entry) = mpsc::channel();
        let (release, stalled) = mpsc::channel();
        tx.send(Request::FixtureLabelTask(Box::new(move |cancel| {
            let mut stream = local_asr::speaker_stream::SpeakerStream::open(&fixture.executable, &fixture.model, cancel.clone())?;
            stream.push(&[1; 320])?;
            let _ = entered.send(());
            let _ = stalled.recv(); // Simulate a source read that cannot return before Quit.
            drop(stream);
            cancel.check()
        }))).unwrap();
        tx.send(Request::SpeakerModel(Some(selection.model.clone()))).unwrap();
        tx.send(Request::LabelSpeakers(job.id.clone())).unwrap();
        // Opening the fixture speaker stream can take over two seconds on a
        // loaded Windows host. The 3 s bound flaked once when the whole suite
        // ran in parallel; fifteen seconds still fails if the worker never
        // enters, so the reaping assertion is unchanged.
        entry.recv_timeout(Duration::from_secs(15)).unwrap();
        let held = started_child(&selection.model, Some(events)).unwrap();
        tx.send(Request::Quit).unwrap();
        wait_for_workspace(events, "Quit without a live label child", |event| matches!(event, Update::Quit)).unwrap();
        assert_child_terminated(&held, &selection.model);
        release.send(()).unwrap();
    });
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
}

#[test]
fn final_label_worker_panic_reports_optional_failure_and_leaves_result_available() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let (selection, _owner) = synthetic_selection(root);
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_take("panic-label", &selection).unwrap();
    let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(root, &job.id, Settings::default().retention_policy(), history::now(), &plain).unwrap();
    run_label_fixture(root, |tx, events| {
        let (entered, entry) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        tx.send(Request::SpeakerModel(Some(root.join("speaker.gguf")))).unwrap();
        tx.send(Request::FixtureLabelGate(entered, gate)).unwrap();
        tx.send(Request::LabelSpeakers(job.id.clone())).unwrap();
        entry.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(release);
        wait_for_workspace(events, "final worker panic", |event| {
            matches!(event, Update::SpeakerLabelingFinished { id, error: Some(reason) }
                if id == &job.id && reason.contains("panicked"))
        }).unwrap();
    });
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
}

#[test]
fn both_meeting_start_paths_preempt_and_retry_a_final_take_label_request() {
    for speech in [true, false] {
        let sandbox = tempfile::tempdir().unwrap();
        let root = sandbox.path().canonicalize().unwrap();
        let (selection, _owner) = synthetic_selection(&root);
        let settings = Settings {
            engine: speech.then(|| selection.executable.clone()),
            model: speech.then(|| selection.model.clone()),
            meeting_speaker_labels: true,
            ..Default::default()
        };
        settings.save(&root).unwrap();
        let store = JobStore::open(&root).unwrap();
        release::synthetic_stopped_pcm(&root, "meeting-v2-711", settings.retention_policy(), 16_000, &[1, 2, 3]);
        let old = store.enqueue_take("meeting-v2-711", &selection).unwrap();
        let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
        retention::publish_result(&root, &old.id, settings.retention_policy(), history::now(), &plain).unwrap();

        run_label_fixture(&root, |tx, events| {
            let (entered, entry) = mpsc::channel();
            let (release_label, gate) = mpsc::channel();
            tx.send(Request::SpeakerModel(Some(root.join("speaker.gguf")))).unwrap();
            tx.send(Request::Mode("Meeting".into())).unwrap();
            tx.send(Request::FixtureLabelGate(entered, gate)).unwrap();
            tx.send(Request::LabelSpeakers(old.id.clone())).unwrap();
            entry.recv_timeout(Duration::from_secs(3)).unwrap();
            let (released, release_input) = mpsc::channel();
            let (done, drain) = mpsc::channel();
            tx.send(Request::FixtureRoute(released, drain, None)).unwrap();
            tx.send(Request::Start).unwrap();
            wait_for_workspace(events, "Meeting input opened", |event| matches!(event, Update::FixtureCaptureOpened(_))).unwrap();
            release_label.send(()).unwrap();
            // The held worker was already admitted. If Start did not preempt it,
            // it would publish a fresh job while the fixture input remains open.
            let deadline = Instant::now() + Duration::from_millis(300);
            while let Ok(event) = events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                assert!(!matches!(event, Update::SpeakerLabelingFinished { id, .. } if id == old.id));
                if Instant::now() >= deadline { break; }
            }
            assert_eq!(store.list().unwrap().len(), 1);
            done.send(()).unwrap();
            tx.send(Request::Stop).unwrap();
            release_input.recv_timeout(Duration::from_secs(3)).unwrap();
            wait_for_workspace(events, "preempted take label was retried after Stop", |event| {
                matches!(event, Update::SpeakerLabelingFinished { id, error: None } if id == &old.id)
            }).unwrap();
        });
        assert_eq!(store.result(&old.id).unwrap(), Some(plain));
        assert_eq!(store.list().unwrap().len(), 2);
    }
}

#[test]
fn preempted_timed_label_releases_its_optional_claim_without_another_decode() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _owner) = synthetic_selection(&root);
    let settings = Settings { meeting_speaker_labels: true, ..Default::default() };
    settings.save(&root).unwrap();
    let store = JobStore::open(&root).unwrap();
    let take = "meeting-v2-712";
    let key = release::synthetic_label_take(&root, take, settings.retention_policy());
    let old = store.enqueue_take(take, &selection).unwrap();
    let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(&root, &old.id, settings.retention_policy(), history::now(), &plain).unwrap();
    run_label_fixture(&root, |tx, events| {
        let (entered, entry) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        tx.send(Request::FixtureLabelGate(entered, gate)).unwrap();
        tx.send(Request::FixtureTimedLabel(old.id.clone(), plain.clone())).unwrap();
        entry.recv_timeout(Duration::from_secs(3)).unwrap();
        let (released, _input_closed) = mpsc::channel();
        let (finish_input, drain) = mpsc::channel();
        tx.send(Request::SpeakerModel(Some(root.join("speaker.gguf")))).unwrap();
        tx.send(Request::Mode("Meeting".into())).unwrap();
        tx.send(Request::FixtureRoute(released, drain, None)).unwrap();
        tx.send(Request::Start).unwrap();
        wait_for_workspace(events, "Meeting input opened", |event| matches!(event, Update::FixtureCaptureOpened(_))).unwrap();
        resume.send(()).unwrap();
        wait_for_workspace(events, "timed label discard acknowledged", |event| {
            matches!(event, Update::SpeakerLabelingFinished { id, error: Some(reason) }
                if id == &old.id && reason.contains("discarded"))
        }).unwrap();
        finish_input.send(()).unwrap();
    });
    assert_eq!(store.list().unwrap().len(), 1);
    assert_eq!(store.result(&old.id).unwrap(), Some(plain));
    assert!(release::synthetic_speaker_delivery_confirmed(&root, &key));
    assert!(store.speaker_intent(&old.id).unwrap().is_none());
    assert!(root.join(format!("capture-{take}.ulc")).exists(), "optional completion alone cannot release the journal");
}

#[test]
fn startup_completes_a_terminal_speaker_release_marker_without_running_asr() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _owner) = synthetic_selection(&root);
    let store = JobStore::open(&root).unwrap();
    let policy = Settings::default().retention_policy();
    let take = "meeting-v2-713";
    let key = release::synthetic_label_take(&root, take, policy);
    let job = store.enqueue_take(take, &selection).unwrap();
    let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(&root, &job.id, policy, history::now(), &plain).unwrap();
    store.save_speaker_intent(&job.id, &SpeakerIntent::Release).unwrap();
    assert!(!release::synthetic_speaker_delivery_confirmed(&root, &key));
    run_label_fixture(&root, |_, events| {
        wait_for_workspace(events, "workspace ready", |event| matches!(event, Update::Ready)).unwrap();
    });
    assert!(release::synthetic_speaker_delivery_confirmed(&root, &key));
    assert!(store.speaker_intent(&job.id).unwrap().is_none());
    assert_eq!(store.list().unwrap().len(), 1);
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
    assert!(root.join(format!("capture-{take}.ulc")).exists());
}

#[test]
fn startup_clears_the_terminal_speaker_marker_when_the_ready_journal_is_purged() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _owner) = synthetic_selection(&root);
    let store = JobStore::open(&root).unwrap();
    let policy = Settings { keep_audio: false, ..Default::default() }.retention_policy();
    let take = "meeting-v2-714";
    let key = release::synthetic_label_take(&root, take, policy);
    let job = store.enqueue_take(take, &selection).unwrap();
    let plain = transcription::JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(&root, &job.id, policy, history::now(), &plain).unwrap();
    store.save_speaker_intent(&job.id, &SpeakerIntent::Release).unwrap();
    release::confirm(&root, &key, Confirmation::TextDelivered).unwrap();
    release::confirm(&root, &key, Confirmation::SpeakersDone).unwrap();
    run_label_fixture(&root, |_, events| {
        wait_for_workspace(events, "workspace ready", |event| matches!(event, Update::Ready)).unwrap();
    });
    assert!(!root.join(format!("capture-{take}.ulc")).exists());
    assert!(release::pending(&root).unwrap().is_empty());
    assert!(store.speaker_intent(&job.id).unwrap().is_none());
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
}

#[test]
fn queued_relabel_survives_quit_before_a_worker_starts() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _owner) = synthetic_selection(&root);
    let settings = Settings { engine: Some(selection.executable.clone()), model: Some(selection.model.clone()), ..Default::default() };
    settings.save(&root).unwrap();
    let store = JobStore::open(&root).unwrap();
    let source = root.join("original.wav");
    fs::write(&source, include_bytes!("../../../desktop/tests/fixtures/jfk-inaugural-1961-ask-what.wav")).unwrap();
    let policy = settings.retention_policy();
    let blocked = store.enqueue_take("blocked", &selection).unwrap();
    let old = store.enqueue_file_with_retention(&source, &selection, policy).unwrap();
    let plain = transcription::JobResult { raw: "Earlier words".into(), corrected: "Earlier words".into(), recovery_warning: None };
    for id in [&blocked.id, &old.id] {
        retention::publish_result(&root, id, policy, history::now(), &plain).unwrap();
    }

    run_label_fixture(&root, |tx, events| {
        let (entered, entry) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        tx.send(Request::SpeakerModel(Some(root.join("speaker.gguf")))).unwrap();
        tx.send(Request::FixtureLabelGate(entered, gate)).unwrap();
        tx.send(Request::LabelSpeakers(blocked.id.clone())).unwrap();
        entry.recv_timeout(Duration::from_secs(3)).unwrap();
        tx.send(Request::LabelSpeakers(old.id.clone())).unwrap();
        tx.send(Request::Quit).unwrap();
        wait_for_workspace(events, "Quit with a queued label request", |event| {
            matches!(event, Update::Notice(reason) if reason.starts_with("Closing:"))
        }).unwrap();
        release.send(()).unwrap();
    });
    assert_eq!(store.list().unwrap().len(), 2, "fresh job must not exist before the first Quit");
    run_label_fixture(&root, |_, events| {
        wait_for_workspace(events, "queued relabel replay", |event| {
            matches!(event, Update::SpeakerLabelingFinished { id, error: None } if id == &old.id)
        }).unwrap();
    });
    assert_eq!(store.list().unwrap().len(), 3);
    assert_eq!(store.result(&old.id).unwrap(), Some(plain));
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
