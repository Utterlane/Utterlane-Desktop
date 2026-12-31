use crate::service::{self, HistoryFilter, RecordingSetup, Request, Update};
use std::{
    fs, path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc}, thread,
    time::{Duration, Instant},
};
use utterlane_desktop::{
    recording::{self, InputFormat, PcmSink},
    settings::Settings,
    transcription::{EngineSelection, JobStore},
};

/// Exercise the production controller in an isolated directory with no microphone or global shortcuts. Only the opt-in speech fixture launches a local recognizer.
struct Session {
    tx: mpsc::Sender<Request>,
    events: mpsc::Receiver<Update>,
    worker: Option<thread::JoinHandle<()>>,
}

// Never let a failing test fall through to the host's default input or playback device.
const SYNTHETIC_ROUTE: &str = "Utterlane controller QA input 84ad8f9b";

struct ReleaseOnDrop(Option<mpsc::Sender<()>>);

impl ReleaseOnDrop {
    fn new(sender: mpsc::Sender<()>) -> Self {
        Self(Some(sender))
    }
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

#[test]
fn involuntary_stop_reports_the_cause_and_only_plays_after_input_release() {
    use service::{CaptureFailure, CapturePreservation};
    use utterlane_audio_input::{InputError, InputStatus, cue::Kind};
    let root = tempfile::tempdir().unwrap();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }.save(root.path()).unwrap();
    let format = InputFormat { channels: 1, sample_rate: 16_000 };
    let mut neighbor = PcmSink::new(root.path(), "aaa-neighbor").unwrap();
    neighbor.accept(format, &[900, -900]).unwrap();
    drop(neighbor);
    let session = Session::with_inputs(root.path(), || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| panic!("unexpected clipboard"));
    session.until(|event| matches!(event, Update::Ready));
    let routes = Arc::new(std::sync::Mutex::new(vec![InputStatus::Starting]));
    let (release_entered, release) = mpsc::channel();
    let (allow_release, gate) = mpsc::channel();
    session.tx.send(Request::FixtureFaultRoute(release_entered, gate, routes.clone())).unwrap();
    session.tx.send(Request::Start).unwrap();
    let mut take = String::new();
    session.until(|event| match event {
        Update::FixtureCaptureOpened(id) => { take = id; true }
        _ => false,
    });
    // The test replaces the physical input only. These acknowledged frames are on the real recovery path.
    let mut sink = PcmSink::new(root.path(), &take).unwrap();
    let pcm = [130i16, -220, 310, -400];
    sink.accept(format, &pcm).unwrap();
    drop(sink);
    *routes.lock().unwrap() = vec![InputStatus::Ready];
    session.until(|event| matches!(event, Update::Capture { active: true, .. }));
    *routes.lock().unwrap() = vec![InputStatus::Failed(InputError::Overrun)];
    release.recv_timeout(Duration::from_secs(3)).unwrap();
    session.until(|event| match event {
        Update::CaptureInterrupted(alert) => {
            assert_eq!(alert.cause, CaptureFailure::CaptureOverrun);
            assert_eq!(alert.preservation, CapturePreservation::Checking);
            true
        }
        Update::FixtureCue(Kind::CaptureError) => panic!("error cue preceded confirmed device release"),
        _ => false,
    });
    assert!(!session.events.try_iter().any(|event| matches!(event, Update::FixtureCue(Kind::CaptureError))));
    allow_release.send(()).unwrap();
    let mut alert_sounds = 0;
    session.until(|event| match event {
        Update::FixtureCue(Kind::CaptureError) => { alert_sounds += 1; false }
        Update::CapturePreservationChecked(_, CapturePreservation::Audio { id, duration }) => {
            assert_eq!(id, take);
            assert_eq!(duration, "<1 ms");
            true
        }
        _ => false,
    });
    let export = root.path().join("incident-prefix.wav");
    recording::export_wav(root.path(), &take, &export).unwrap();
    assert_eq!(&fs::read(export).unwrap()[44..], &pcm.into_iter().flat_map(i16::to_le_bytes).collect::<Vec<_>>());
    session.tx.send(Request::ReviewInterrupted(take.clone())).unwrap();
    session.until(|event| matches!(event, Update::Recovery { id, can_export: true, .. } if id == take));
    assert!(recording::inspect(root.path(), "aaa-neighbor").unwrap().can_export());
    session.tx.send(Request::Quit).unwrap();
    while let Ok(event) = session.events.recv_timeout(Duration::from_secs(3)) {
        if matches!(event, Update::FixtureCue(Kind::CaptureError)) {
            alert_sounds += 1;
        }
    }
    assert_eq!(alert_sounds, 1);
    drop(session);
    let reopen = Session::open(root.path());
    reopen.until(|event| match event {
        Update::CaptureInterrupted(_) | Update::FixtureCue(Kind::CaptureError) => panic!("a recovery receipt is not a new capture failure"),
        Update::Recovery { id, can_export: true, .. } if id == "aaa-neighbor" => true,
        _ => false,
    });
}

#[test]
fn remaining_route_and_decoder_failure_keep_capture_active_without_an_error_cue() {
    use utterlane_audio_input::{InputError, InputStatus, cue::Kind};
    let root = tempfile::tempdir().unwrap();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }.save(root.path()).unwrap();
    let session = Session::with_inputs(root.path(), || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| panic!("unexpected clipboard"));
    session.until(|event| matches!(event, Update::Ready));
    let routes = Arc::new(std::sync::Mutex::new(vec![InputStatus::Ready, InputStatus::Ready]));
    let (release_entered, release) = mpsc::channel();
    let (allow_release, gate) = mpsc::channel();
    session.tx.send(Request::FixtureFaultRoute(release_entered, gate, routes.clone())).unwrap();
    session.tx.send(Request::Start).unwrap();
    session.until(|event| matches!(event, Update::Capture { active: true, .. }));
    routes.lock().unwrap()[0] = InputStatus::Failed(InputError::Input("disconnected".into()));
    session.until(|event| match event {
        Update::CaptureRouteLost => true,
        Update::CaptureInterrupted(_) | Update::FixtureCue(Kind::CaptureError) => panic!("a healthy route still records"),
        _ => false,
    });
    session.tx.send(Request::FixtureFailedStream).unwrap();
    session.until(|event| match event {
        Update::Notice(message) if message.contains("Fixture recognition failed.") => true,
        Update::CaptureInterrupted(_) | Update::FixtureCue(Kind::CaptureError) => panic!("decoder failure must not stop audio"),
        _ => false,
    });
    assert!(matches!(release.try_recv(), Err(mpsc::TryRecvError::Empty)));
    session.tx.send(Request::Stop).unwrap();
    session.until(|event| matches!(event, Update::Capture { active: true, status, .. } if status == "Recording · finishing capture…"));
    release.recv_timeout(Duration::from_secs(3)).unwrap();
    allow_release.send(()).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    session.tx.send(Request::Quit).unwrap();
    while let Ok(event) = session.events.recv_timeout(Duration::from_secs(3)) {
        assert!(!matches!(event, Update::CaptureInterrupted(_) | Update::FixtureCue(Kind::CaptureError)));
    }
}

#[test]
fn quitting_an_active_capture_does_not_dispatch_an_error_cue() {
    check_explicit_capture_abort(false);
}

#[test]
fn discarding_an_active_capture_does_not_dispatch_an_error_cue() {
    check_explicit_capture_abort(true);
}

fn check_explicit_capture_abort(discard: bool) {
    use utterlane_audio_input::cue::Kind;
    use utterlane_desktop::settings::DiscardKey;
    let root = tempfile::tempdir().unwrap();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), discard_key: DiscardKey::Escape, ..Default::default() }
        .save(root.path()).unwrap();
    let session = Session::with_inputs(root.path(), || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| panic!("unexpected clipboard"));
    session.until(|event| matches!(event, Update::Ready));
    let (release_entered, release) = mpsc::channel();
    let (allow_release, gate) = mpsc::channel();
    let routes = Arc::new(std::sync::Mutex::new(vec![utterlane_audio_input::InputStatus::Ready]));
    session.tx.send(Request::FixtureFaultRoute(release_entered, gate, routes)).unwrap();
    session.tx.send(Request::Start).unwrap();
    let mut generation = None;
    session.until(|event| match event {
        Update::CaptureGeneration(Some(current)) => { generation = Some(current); false }
        Update::Capture { active: true, .. } => true,
        _ => false,
    });
    if discard {
        session.tx.send(Request::DiscardActive {
            generation: generation.unwrap(), key: DiscardKey::Escape, at: Instant::now(),
        }).unwrap();
    } else {
        session.tx.send(Request::Quit).unwrap();
    }
    release.recv_timeout(Duration::from_secs(3)).unwrap();
    allow_release.send(()).unwrap();
    if discard {
        session.until(|event| match event {
            Update::CaptureInterrupted(_) | Update::FixtureCue(Kind::CaptureError) => panic!("Discard is not a capture fault"),
            Update::CaptureGeneration(None) => true,
            _ => false,
        });
        session.tx.send(Request::Quit).unwrap();
    }
    while let Ok(event) = session.events.recv_timeout(Duration::from_secs(3)) {
        assert!(!matches!(event, Update::CaptureInterrupted(_) | Update::FixtureCue(Kind::CaptureError)));
    }
}

#[test]
fn failed_stream_drops_queued_words_before_typing() {
    let root = tempfile::tempdir().unwrap();
    let workspace = utterlane_desktop::app_data::AppData::open(root.path()).unwrap();
    let (tx, inbox) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    let sender = tx.clone();
    let worker = thread::spawn(move || {
        service::run_with_platform(workspace, inbox, sender, ui, || Ok(vec![]), || Ok(vec![]), |_| {
            panic!("failed recognition must not copy text")
        });
    });
    // Both events are ready before the controller tick. The default test adapter panics if it receives any text.
    tx.send(Request::FixtureFailedStream).unwrap();
    let mut failure_reported = false;
    while let Ok(event) = events.recv_timeout(Duration::from_secs(5)) {
        if matches!(event, Update::Notice(message)
            if message.contains("take-stream-failure") && message.contains("Fixture recognition failed."))
        {
            failure_reported = true;
            break;
        }
    }
    let _ = tx.send(Request::Quit);
    worker.join().expect("failed recognition must not submit queued text");
    assert!(failure_reported);
}

#[test]
fn missing_speech_does_not_block_durable_start_from_any_origin() {
    for reason in [
        RecordingSetup::ChooseModel,
        RecordingSetup::ModelUnavailable,
        RecordingSetup::EngineUnavailable,
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut settings = Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() };
        let model = root.path().join("speech.gguf");
        settings.engine = Some(root.path().join("missing-crispasr.exe"));
        if reason != RecordingSetup::ChooseModel {
            settings.model = Some(model.clone());
        }
        if reason == RecordingSetup::EngineUnavailable {
            fs::write(model, b"fixture; the engine must not be started").unwrap();
        }
        settings.save(root.path()).unwrap();
        let session = Session::with_inputs(root.path(), || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| {
            panic!("unexpected clipboard write")
        });
        session.until(|event| matches!(event, Update::Ready));
        for request in [
            Request::StartFrom(service::CaptureOrigin::Home),
            Request::StartFrom(service::CaptureOrigin::Hud),
            Request::Start,
            Request::Toggle,
            Request::Notes,
        ] {
            let (released, release) = mpsc::channel();
            let (unblock, drain) = mpsc::channel();
            let first_write = Arc::new(AtomicBool::new(false));
            session.tx.send(Request::FixturePendingRoute(released, drain, first_write.clone(), None)).unwrap();
            session.tx.send(request).unwrap();
            session.until(|event| match event {
                Update::Capture { active, can_stop: true, status, .. } => {
                    assert!(!active && !status.starts_with("Recording"), "{status}");
                    true
                }
                Update::RecordingSetupRequired { setup, .. } => {
                    panic!("{reason:?} blocked an otherwise eligible Start: {setup:?}")
                }
                _ => false,
            });
            session.tx.send(Request::RefreshInputs).unwrap();
            let mut unavailable = false;
            session.until(|event| match event {
                Update::Capture { active, can_stop: true, status, .. } => {
                    assert!(!active && !status.starts_with("Recording"), "{status}");
                    true
                }
                Update::HudLive(words, status) if status == "Transcription unavailable" => {
                    assert!(words.is_empty());
                    unavailable = true;
                    false
                }
                _ => false,
            });
            assert!(unavailable);
            first_write.store(true, Ordering::Release);
            session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, .. }));
            session.tx.send(Request::Stop).unwrap();
            release.recv_timeout(Duration::from_secs(2)).unwrap();
            unblock.send(()).unwrap();
            session.until(|event| match event {
                Update::HomeFinal { .. } => {
                    panic!("speech work was started for a degraded take")
                }
                Update::HudFinished(_) => true,
                _ => false,
            });
        }
        assert!(JobStore::open(root.path()).unwrap().list().unwrap().is_empty());
    }
}

#[test]
fn invalid_input_or_storage_opens_setup_without_opening_a_route() {
    for (has_source, retain, expected) in [
        (false, true, RecordingSetup::AudioRoutes),
        (true, false, RecordingSetup::StorageUnavailable),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        Settings { microphone: Some(SYNTHETIC_ROUTE.into()), keep_history: retain, keep_audio: false, ..Default::default() }.save(root).unwrap();
        let inputs: fn() -> _ = if has_source { || Ok(vec![SYNTHETIC_ROUTE.into()]) } else { || Ok(vec![]) };
        let session = Session::with_inputs(root, inputs, |_| panic!("unexpected clipboard write"));
        session.until(|e| matches!(e, Update::Ready));
        let (released, release) = mpsc::channel();
        let (_unblock, drain) = mpsc::channel();
        session.tx.send(Request::FixtureRoute(released, drain, None)).unwrap();
        session.tx.send(Request::Start).unwrap();
        session.until(|e| match e {
            Update::RecordingSetupRequired { setup, .. } => { assert_eq!(setup, expected); true }
            Update::Capture { can_stop: true, .. } => panic!("invalid prerequisites opened input"),
            _ => false,
        });
        assert!(release.try_recv().is_err());
        assert!(recording::discover(root).unwrap().is_empty());
    }
}

#[test]
fn opening_state_is_published_before_a_blocked_open_for_hud_home_and_shortcut_triggers() {
    for entry in ["hud", "home", "shortcut"] {
        let dir = tempfile::tempdir().unwrap();
        Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }
            .save(dir.path())
            .unwrap();
        let session = Session::with_inputs(
            dir.path(),
            || Ok(vec![SYNTHETIC_ROUTE.into()]),
            |_| panic!("unexpected clipboard"),
        );
        session.until(|e| matches!(e, Update::Ready));
        let (gate_entered_tx, gate_entered) = mpsc::channel();
        let (open_release_tx, open_release_rx) = mpsc::channel();
        let open_release = ReleaseOnDrop::new(open_release_tx);
        let (released_tx, released) = mpsc::channel();
        let (_unblock, drain) = mpsc::channel();
        session.tx.send(Request::FixtureStartGate(gate_entered_tx, open_release_rx)).unwrap();
        session
            .tx
            .send(Request::FixturePendingRoute(
                released_tx,
                drain,
                Arc::new(AtomicBool::new(false)),
                None,
            ))
            .unwrap();
        let trigger = || match entry {
            "hud" => Request::StartFrom(service::CaptureOrigin::Hud),
            "home" => Request::StartFrom(service::CaptureOrigin::Home),
            _ => Request::Toggle,
        };
        session.tx.send(trigger()).unwrap();
        session.until(|event| match event {
            Update::FixtureCaptureOpened(_) => {
                panic!("{entry}: capture opened before the opening state")
            }
            Update::Capture {
                active,
                can_stop,
                can_start,
                ready_to_capture,
                status,
                ..
            } => {
                assert!(!active);
                assert!(can_stop);
                assert!(!can_start);
                assert!(!ready_to_capture);
                assert_eq!(status, "Opening sources; awaiting first saved audio block");
                true
            }
            _ => false,
        });
        gate_entered
            .recv_timeout(Duration::from_secs(2))
            .expect("service must be blocked after publishing the opening state");
        if entry == "shortcut" {
            // The second Toggle stops the same opening take instead of creating another.
            session.tx.send(Request::Toggle).unwrap();
        } else {
            // A repeated Start from the same or another surface is ignored while opening.
            session.tx.send(trigger()).unwrap();
            session.tx.send(Request::Stop).unwrap();
        }
        drop(open_release);
        released
            .recv_timeout(Duration::from_secs(3))
            .expect("queued Stop must release the opened input");
        let mut opened = 0;
        let mut became_active = false;
        let mut cleared = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !cleared {
            let event = session.events.recv_timeout(Duration::from_millis(500)).expect("workspace event");
            match event {
                Update::FixtureCaptureOpened(_) => opened += 1,
                Update::Capture { active: true, .. } => became_active = true,
                Update::Capture { active: false, can_stop: false, can_start: true, .. } => {
                    cleared = true;
                }
                _ => {}
            }
        }
        assert_eq!(opened, 1, "{entry}: duplicate trigger must not create a second take");
        assert!(!became_active, "{entry}: Stop during opening must not mark capture active");
        assert!(cleared, "{entry}: Stop must clear opening/release state cleanly");
    }
}

#[test]
fn queued_stop_toggle_cancel_and_discard_during_ready_opening_never_activate_or_tail() {
    use utterlane_audio_input::cue::Kind;
    use utterlane_desktop::settings::DiscardKey;

    for action in ["stop", "toggle", "cancel", "discard"] {
        let dir = tempfile::tempdir().unwrap();
        Settings {
            microphone: Some(SYNTHETIC_ROUTE.into()),
            discard_key: DiscardKey::Escape,
            ..Default::default()
        }
        .save(dir.path())
        .unwrap();
        let session = Session::with_inputs(
            dir.path(),
            || Ok(vec![SYNTHETIC_ROUTE.into()]),
            |_| panic!("unexpected clipboard"),
        );
        session.until(|e| matches!(e, Update::Ready));
        let (gate_entered_tx, gate_entered) = mpsc::channel();
        let (open_release_tx, open_release_rx) = mpsc::channel();
        let open_release = ReleaseOnDrop::new(open_release_tx);
        let (released_tx, released) = mpsc::channel();
        let (drain_tx, drain) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        session.tx.send(Request::FixtureStartGate(gate_entered_tx, open_release_rx)).unwrap();
        session
            .tx
            .send(Request::FixturePendingRoute(
                released_tx,
                drain,
                ready.clone(),
                None,
            ))
            .unwrap();
        session.tx.send(Request::StartFrom(service::CaptureOrigin::Hud)).unwrap();
        let (mut saw_opening, mut generation) = (false, None);
        session.until(|event| {
            match event {
                Update::FixtureCaptureOpened(_) => {
                    panic!("{action}: capture opened before the blocked gate")
                }
                Update::Capture {
                    active,
                    can_stop,
                    can_start,
                    status,
                    ..
                } if status == "Opening sources; awaiting first saved audio block" => {
                    assert!(!active && can_stop && !can_start);
                    saw_opening = true;
                }
                Update::CaptureGeneration(Some(current)) => generation = Some(current),
                _ => {}
            }
            saw_opening && generation.is_some()
        });
        let generation = generation.unwrap();
        gate_entered
            .recv_timeout(Duration::from_secs(2))
            .expect("service must be blocked after publishing the opening state");
        // The route becomes ready before the queued action is drained back into the service.
        ready.store(true, Ordering::Release);
        let request = match action {
            "stop" => Request::Stop,
            "toggle" => Request::Toggle,
            "cancel" => Request::CancelTake { generation },
            _ => Request::DiscardActive {
                generation,
                key: DiscardKey::Escape,
                at: Instant::now(),
            },
        };
        session.tx.send(request).unwrap();
        drop(open_release);
        released
            .recv_timeout(Duration::from_secs(3))
            .expect("the queued stop action must release the fixture");
        let mut opened = 0;
        let mut active = false;
        let mut started_cue = false;
        let mut tail = false;
        let mut idle = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !idle {
            let event = session
                .events
                .recv_timeout(Duration::from_millis(500))
                .expect("workspace event");
            match event {
                Update::FixtureCaptureOpened(_) => opened += 1,
                Update::Capture { active: true, .. } => active = true,
                Update::Capture { status, .. } if status == "Recording · finishing capture…" => {
                    tail = true;
                }
                Update::FixtureCue(Kind::Started) => started_cue = true,
                Update::Capture {
                    active: false,
                    can_stop: false,
                    can_start: true,
                    ..
                } => idle = true,
                _ => {}
            }
        }
        assert_eq!(opened, 1, "{action}: exactly one take");
        assert!(!active, "{action}: queued action must never publish active capture");
        assert!(!started_cue, "{action}: queued action must not play the start cue");
        assert!(!tail, "{action}: queued action must not enter the 500 ms tail");
        assert!(idle, "{action}: release must clear the opening state");
        drop(drain_tx);
    }
}

#[test]
fn opening_expired_discard_active_discards_without_activation() {
    use utterlane_audio_input::cue::Kind;
    use utterlane_desktop::settings::DiscardKey;

    let dir = tempfile::tempdir().unwrap();
    Settings {
        microphone: Some(SYNTHETIC_ROUTE.into()),
        discard_key: DiscardKey::Escape,
        ..Default::default()
    }
    .save(dir.path())
    .unwrap();
    let session = Session::with_inputs(
        dir.path(),
        || Ok(vec![SYNTHETIC_ROUTE.into()]),
        |_| panic!("unexpected clipboard"),
    );
    session.until(|e| matches!(e, Update::Ready));
    let (gate_entered_tx, gate_entered) = mpsc::channel();
    let (open_release_tx, open_release_rx) = mpsc::channel();
    let open_release = ReleaseOnDrop::new(open_release_tx);
    let (released_tx, released) = mpsc::channel();
    let (drain_tx, drain) = mpsc::channel();
    let ready = Arc::new(AtomicBool::new(false));
    session.tx.send(Request::FixtureStartGate(gate_entered_tx, open_release_rx)).unwrap();
    session
        .tx
        .send(Request::FixturePendingRoute(
            released_tx,
            drain,
            ready.clone(),
            None,
        ))
        .unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Hud)).unwrap();
    let (mut saw_opening, mut generation) = (false, None);
    session.until(|event| {
        match event {
            Update::FixtureCaptureOpened(_) => {
                panic!("capture opened before the blocked gate")
            }
            Update::Capture {
                active,
                can_stop,
                can_start,
                status,
                ..
            } if status == "Opening sources; awaiting first saved audio block" => {
                assert!(!active && can_stop && !can_start);
                saw_opening = true;
            }
            Update::CaptureGeneration(Some(current)) => generation = Some(current),
            _ => {}
        }
        saw_opening && generation.is_some()
    });
    let generation = generation.unwrap();
    gate_entered
        .recv_timeout(Duration::from_secs(2))
        .expect("service must be blocked after publishing the opening state");
    let at = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(3);
    while at.elapsed() <= Duration::from_millis(500) {
        assert!(Instant::now() < deadline, "opening gate must let the discard window expire");
        thread::sleep(Duration::from_millis(10));
    }
    ready.store(true, Ordering::Release);
    session
        .tx
        .send(Request::DiscardActive {
            generation,
            key: DiscardKey::Escape,
            at,
        })
        .unwrap();
    drop(open_release);
    released
        .recv_timeout(Duration::from_secs(3))
        .expect("an expired double-press discard from the slow opening must release the input");
    let mut opened = 0;
    let mut active = false;
    let mut started_cue = false;
    let mut tail = false;
    let mut idle = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !idle {
        let event = session
            .events
            .recv_timeout(Duration::from_millis(500))
            .expect("workspace event");
        match event {
            Update::FixtureCaptureOpened(_) => opened += 1,
            Update::Capture { active: true, .. } => active = true,
            Update::Capture { status, .. } if status == "Recording · finishing capture…" => {
                tail = true;
            }
            Update::FixtureCue(Kind::Started) => started_cue = true,
            Update::Capture {
                active: false,
                can_stop: false,
                can_start: true,
                ..
            } => idle = true,
            _ => {}
        }
    }
    assert_eq!(opened, 1, "exactly one opening take");
    assert!(!active, "expired opening discard must never publish active capture");
    assert!(!started_cue, "expired opening discard must not play the start cue");
    assert!(!tail, "expired opening discard must not enter the 500 ms tail");
    assert!(idle, "expired opening discard must clear the opening state");
    drop(drain_tx);
}

#[test]
fn opening_invalid_discard_active_is_ignored() {
    use utterlane_desktop::settings::DiscardKey;

    for invalid in ["generation", "off", "stale"] {
        let dir = tempfile::tempdir().unwrap();
        Settings {
            microphone: Some(SYNTHETIC_ROUTE.into()),
            discard_key: DiscardKey::Escape,
            ..Default::default()
        }
        .save(dir.path())
        .unwrap();
        let session = Session::with_inputs(
            dir.path(),
            || Ok(vec![SYNTHETIC_ROUTE.into()]),
            |_| panic!("unexpected clipboard"),
        );
        session.until(|e| matches!(e, Update::Ready));
        let (gate_entered_tx, gate_entered) = mpsc::channel();
        let (open_release_tx, open_release_rx) = mpsc::channel();
        let open_release = ReleaseOnDrop::new(open_release_tx);
        let (released_tx, released) = mpsc::channel();
        let (drain_tx, drain) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        session.tx.send(Request::FixtureStartGate(gate_entered_tx, open_release_rx)).unwrap();
        session
            .tx
            .send(Request::FixturePendingRoute(
                released_tx,
                drain,
                ready,
                None,
            ))
            .unwrap();
        session.tx.send(Request::StartFrom(service::CaptureOrigin::Hud)).unwrap();
        let (mut saw_opening, mut generation) = (false, None);
        session.until(|event| {
            match event {
                Update::Capture {
                    active,
                    can_stop,
                    status,
                    ..
                } if status == "Opening sources; awaiting first saved audio block" => {
                    assert!(!active && can_stop);
                    saw_opening = true;
                }
                Update::CaptureGeneration(Some(current)) => generation = Some(current),
                _ => {}
            }
            saw_opening && generation.is_some()
        });
        let generation = generation.unwrap();
        gate_entered
            .recv_timeout(Duration::from_secs(2))
            .expect("service must be blocked after publishing the opening state");
        let (requested_generation, key, at) = match invalid {
            "generation" => (generation.wrapping_add(1), DiscardKey::Escape, Instant::now()),
            "off" => (generation, DiscardKey::Off, Instant::now()),
            _ => (
                generation,
                DiscardKey::Escape,
                Instant::now() - Duration::from_secs(2),
            ),
        };
        session
            .tx
            .send(Request::DiscardActive {
                generation: requested_generation,
                key,
                at,
            })
            .unwrap();
        drop(open_release);
        session.until_timeout(Duration::from_secs(3), |event| {
            matches!(event, Update::FixtureCaptureOpened(_))
        });
        session.tx.send(Request::RefreshInputs).unwrap();
        session.until_timeout(Duration::from_secs(3), |event| {
            matches!(event, Update::Inputs(_))
        });
        assert!(
            matches!(released.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "{invalid}: invalid discard confirmation must not release the opening input"
        );
        session.tx.send(Request::Stop).unwrap();
        released
            .recv_timeout(Duration::from_secs(3))
            .expect("a valid Stop must release the opening input");
        session.until_timeout(Duration::from_secs(3), |event| {
            matches!(event, Update::Capture {
                active: false,
                can_stop: false,
                can_start: true,
                ..
            })
        });
        drop(drain_tx);
    }
}

#[test]
fn opening_ready_promotion_absorbs_queued_stop_actions() {
    use utterlane_audio_input::cue::Kind;
    use utterlane_desktop::settings::DiscardKey;

    for action in ["stop", "toggle", "cancel", "discard"] {
        let dir = tempfile::tempdir().unwrap();
        Settings {
            microphone: Some(SYNTHETIC_ROUTE.into()),
            discard_key: DiscardKey::Escape,
            ..Default::default()
        }
        .save(dir.path())
        .unwrap();
        let session = Session::with_inputs(
            dir.path(),
            || Ok(vec![SYNTHETIC_ROUTE.into()]),
            |_| panic!("unexpected clipboard"),
        );
        session.until(|e| matches!(e, Update::Ready));
        let (released_tx, released) = mpsc::channel();
        let (drain_tx, drain) = mpsc::channel();
        let ready = Arc::new(AtomicBool::new(false));
        let (promotion_entered_tx, promotion_entered) = mpsc::channel();
        let (promotion_release_tx, promotion_release_rx) = mpsc::channel();
        let promotion_release = ReleaseOnDrop::new(promotion_release_tx);
        session
            .tx
            .send(Request::FixtureReadyPromotionGate(
                promotion_entered_tx,
                promotion_release_rx,
            ))
            .unwrap();
        session
            .tx
            .send(Request::FixturePendingRoute(
                released_tx,
                drain,
                ready.clone(),
                None,
            ))
            .unwrap();
        session.tx.send(Request::StartFrom(service::CaptureOrigin::Hud)).unwrap();
        let (mut saw_opening, mut generation, mut opened) = (false, None, false);
        session.until_timeout(Duration::from_secs(3), |event| {
            match event {
                Update::Capture {
                    active,
                    can_stop,
                    status,
                    ..
                } if status == "Opening sources; awaiting first saved audio block" => {
                    assert!(!active && can_stop);
                    saw_opening = true;
                }
                Update::CaptureGeneration(Some(current)) => generation = Some(current),
                Update::FixtureCaptureOpened(_) => opened = true,
                _ => {}
            }
            saw_opening && generation.is_some() && opened
        });
        let generation = generation.unwrap();
        promotion_entered
            .recv_timeout(Duration::from_secs(2))
            .expect("tick must block at the Ready promotion boundary");
        ready.store(true, Ordering::Release);
        let request = match action {
            "stop" => Request::Stop,
            "toggle" => Request::Toggle,
            "cancel" => Request::CancelTake { generation },
            _ => Request::DiscardActive {
                generation,
                key: DiscardKey::Escape,
                at: Instant::now(),
            },
        };
        session.tx.send(request).unwrap();
        drop(promotion_release);
        released
            .recv_timeout(Duration::from_secs(3))
            .expect("an action queued before Ready promotion must release the input");
        let mut active = false;
        let mut started_cue = false;
        let mut tail = false;
        let mut idle = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !idle {
            let event = session
                .events
                .recv_timeout(Duration::from_millis(500))
                .expect("workspace event");
            match event {
                Update::Capture { active: true, .. } => active = true,
                Update::Capture { status, .. } if status == "Recording · finishing capture…" => {
                    tail = true;
                }
                Update::FixtureCue(Kind::Started) => started_cue = true,
                Update::Capture {
                    active: false,
                    can_stop: false,
                    can_start: true,
                    ..
                } => idle = true,
                _ => {}
            }
        }
        assert!(opened, "{action}: exactly one opening take");
        assert!(!active, "{action}: action before Ready promotion must never publish active capture");
        assert!(!started_cue, "{action}: action before Ready promotion must not play the start cue");
        assert!(!tail, "{action}: action before Ready promotion must not enter the 500 ms tail");
        assert!(idle, "{action}: action before Ready promotion must clear the opening state");
        drop(drain_tx);
    }
}

#[test]
fn opening_failure_publication_consumes_commands_queued_during_cleanup() {
    use utterlane_desktop::settings::DiscardKey;

    for queued in ["toggle", "notes"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        Settings {
            microphone: Some(SYNTHETIC_ROUTE.into()),
            discard_key: DiscardKey::Escape,
            ..Default::default()
        }
        .save(root)
        .unwrap();
        fs::create_dir(root.join(".track-names.lock")).unwrap();
        let session = Session::with_inputs(
            root,
            || Ok(vec![SYNTHETIC_ROUTE.into()]),
            |_| panic!("unexpected clipboard"),
        );
        session.until(|e| matches!(e, Update::Ready));
        let (publication_entered_tx, publication_entered) = mpsc::channel();
        let (publication_release_tx, publication_release_rx) = mpsc::channel();
        let publication_release = ReleaseOnDrop::new(publication_release_tx);
        session
            .tx
            .send(Request::FixtureFailurePublicationGate(
                publication_entered_tx,
                publication_release_rx,
            ))
            .unwrap();
        session.tx.send(Request::StartFrom(service::CaptureOrigin::Hud)).unwrap();
        publication_entered
            .recv_timeout(Duration::from_secs(3))
            .expect("failed opening must reach the failure publication boundary");
        session
            .tx
            .send(if queued == "toggle" { Request::Toggle } else { Request::Notes })
            .unwrap();
        drop(publication_release);
        let mut openings = 0;
        let mut setups = 0;
        let mut idle = false;
        let mut active = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !idle {
            let event = session
                .events
                .recv_timeout(Duration::from_millis(500))
                .expect("workspace event");
            match event {
                Update::Capture {
                    active: is_active,
                    can_stop: true,
                    status,
                    ..
                } if status == "Opening sources; awaiting first saved audio block" => {
                    assert!(!is_active);
                    openings += 1;
                }
                Update::Capture { active: true, .. } => active = true,
                Update::RecordingSetupRequired {
                    setup: RecordingSetup::StorageUnavailable,
                    ..
                } => setups += 1,
                Update::Capture {
                    active: false,
                    can_stop: false,
                    can_start: true,
                    ..
                } => idle = true,
                _ => {}
            }
        }
        assert!(idle, "{queued}: failed opening must publish its idle failure state");
        session.tx.send(Request::RefreshInputs).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut barrier = false;
        while Instant::now() < deadline && !barrier {
            let event = session
                .events
                .recv_timeout(Duration::from_millis(500))
                .expect("workspace event");
            match event {
                Update::Capture {
                    active: is_active,
                    can_stop: true,
                    status,
                    ..
                } if status == "Opening sources; awaiting first saved audio block" => {
                    assert!(!is_active);
                    openings += 1;
                }
                Update::Capture { active: true, .. } => active = true,
                Update::RecordingSetupRequired {
                    setup: RecordingSetup::StorageUnavailable,
                    ..
                } => setups += 1,
                Update::Inputs(_) => barrier = true,
                _ => {}
            }
        }
        assert!(barrier);
        assert!(!active, "{queued}: queued command must not activate the take");
        assert_eq!(openings, 1, "{queued}: command queued before failure publication must not reopen");
        assert_eq!(setups, 1, "{queued}: failure must be reported once");
        session.tx.send(Request::Toggle).unwrap();
        let (mut fresh_opening, mut fresh_idle) = (false, false);
        session.until_timeout(Duration::from_secs(5), |event| {
            match event {
                Update::Capture {
                    active: false,
                    can_stop: true,
                    status,
                    ..
                } if status == "Opening sources; awaiting first saved audio block" => {
                    fresh_opening = true;
                }
                Update::Capture {
                    active: false,
                    can_stop: false,
                    can_start: true,
                    ..
                } if fresh_opening => fresh_idle = true,
                _ => {}
            }
            fresh_opening && fresh_idle
        });
        assert!(fresh_opening && fresh_idle, "{queued}: fresh Toggle after failure must start normally");
    }
}

#[test]
fn queued_toggle_and_notes_do_not_restart_after_opening_failure() {
    for queued in ["toggle", "notes"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }
            .save(root)
            .unwrap();
        fs::create_dir(root.join(".track-names.lock")).unwrap();
        let session = Session::with_inputs(
            root,
            || Ok(vec![SYNTHETIC_ROUTE.into()]),
            |_| panic!("unexpected clipboard"),
        );
        session.until(|e| matches!(e, Update::Ready));
        let (gate_entered_tx, gate_entered) = mpsc::channel();
        let (open_release_tx, open_release_rx) = mpsc::channel();
        let open_release = ReleaseOnDrop::new(open_release_tx);
        session.tx.send(Request::FixtureStartGate(gate_entered_tx, open_release_rx)).unwrap();
        session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
        session.until(|event| matches!(event, Update::Capture {
            active: false,
            can_stop: true,
            status,
            ..
        } if status == "Opening sources; awaiting first saved audio block"));
        gate_entered
            .recv_timeout(Duration::from_secs(2))
            .expect("service must be blocked after opening publication");
        session
            .tx
            .send(if queued == "toggle" { Request::Toggle } else { Request::Notes })
            .unwrap();
        drop(open_release);
        let mut openings = 1;
        let mut setups = 0;
        let mut idle = false;
        let mut active = false;
        let mut notes_mode = false;
        session.until_timeout(Duration::from_secs(10), |event| match event {
            Update::Capture { active: true, .. } => {
                active = true;
                false
            }
            Update::Capture {
                active: false,
                can_stop: true,
                can_start: false,
                status,
                mode,
                ..
            } if status == "Opening sources; awaiting first saved audio block" => {
                openings += 1;
                notes_mode |= mode == "Notes";
                false
            }
            Update::RecordingSetupRequired {
                setup: RecordingSetup::StorageUnavailable,
                ..
            } => {
                setups += 1;
                false
            }
            Update::Capture {
                active: false,
                can_stop: false,
                can_start: true,
                mode,
                ..
            } => {
                notes_mode |= mode == "Notes";
                idle = true;
                true
            }
            _ => false,
        });
        assert!(idle);
        assert!(!active);
        assert!(!notes_mode);
        assert_eq!(openings, 1, "{queued}: failed opening must not reopen");
        assert_eq!(setups, 1, "{queued}: setup failure must be reported once");
        session.tx.send(Request::RefreshInputs).unwrap();
        session.until_timeout(Duration::from_secs(3), |event| match event {
            Update::Capture { active: true, .. } => {
                panic!("{queued}: failed opening became active")
            }
            Update::Capture { can_stop: true, .. } => {
                panic!("{queued}: queued command restarted opening")
            }
            Update::RecordingSetupRequired { .. } => {
                panic!("{queued}: queued command started another attempt")
            }
            Update::Inputs(_) => true,
            _ => false,
        });
    }
}

#[test]
fn fresh_toggle_after_opening_failure_starts_and_active_stop_keeps_the_tail() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }
        .save(root)
        .unwrap();
    fs::create_dir(root.join(".track-names.lock")).unwrap();
    let session = Session::with_inputs(
        root,
        || Ok(vec![SYNTHETIC_ROUTE.into()]),
        |_| panic!("unexpected clipboard"),
    );
    session.until(|e| matches!(e, Update::Ready));
    let (gate_entered_tx, gate_entered) = mpsc::channel();
    let (open_release_tx, open_release_rx) = mpsc::channel();
    let open_release = ReleaseOnDrop::new(open_release_tx);
    session.tx.send(Request::FixtureStartGate(gate_entered_tx, open_release_rx)).unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
    gate_entered.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(open_release);
    session.until_timeout(Duration::from_secs(5), |event| matches!(event, Update::Capture {
        active: false,
        can_stop: false,
        can_start: true,
        ..
    }));
    let (released_tx, released) = mpsc::channel();
    let (drain_tx, drain) = mpsc::channel();
    session
        .tx
        .send(Request::FixturePendingRoute(
            released_tx,
            drain,
            Arc::new(AtomicBool::new(true)),
            None,
        ))
        .unwrap();
    session.tx.send(Request::Toggle).unwrap();
    let (mut saw_opening, mut opened) = (false, false);
    session.until_timeout(Duration::from_secs(5), |event| match event {
        Update::Capture {
            active: false,
            can_stop: true,
            status,
            ..
        } if status == "Opening sources; awaiting first saved audio block" => {
            saw_opening = true;
            false
        }
        Update::FixtureCaptureOpened(_) => {
            opened = true;
            false
        }
        Update::Capture { active: true, can_stop: true, .. } => true,
        _ => false,
    });
    assert!(saw_opening, "fresh Toggle must start a new opening after failure");
    assert!(opened);
    session.tx.send(Request::Stop).unwrap();
    session.until_timeout(Duration::from_secs(2), |event| matches!(event, Update::Capture {
        active: true,
        status,
        ..
    } if status == "Recording · finishing capture…"));
    assert!(matches!(
        released.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    released.recv_timeout(Duration::from_secs(2)).unwrap();
    session.until_timeout(Duration::from_secs(3), |event| {
        matches!(event, Update::CaptureGeneration(None))
    });
    drop(drain_tx);
}

#[test]
fn audio_open_failure_after_opening_clears_the_opening_state_and_never_activates() {
    use utterlane_audio_input::{InputError, InputStatus};
    let dir = tempfile::tempdir().unwrap();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }
        .save(dir.path())
        .unwrap();
    let session = Session::with_inputs(
        dir.path(),
        || Ok(vec![SYNTHETIC_ROUTE.into()]),
        |_| panic!("unexpected clipboard"),
    );
    session.until(|e| matches!(e, Update::Ready));
    let (released_tx, released) = mpsc::channel();
    let (release_gate_tx, release_gate_rx) = mpsc::channel();
    let release_gate = ReleaseOnDrop::new(release_gate_tx);
    let routes = Arc::new(std::sync::Mutex::new(vec![InputStatus::Failed(InputError::Input(
        "synthetic open failure".into(),
    ))]));
    session.tx.send(Request::FixtureFaultRoute(released_tx, release_gate_rx, routes)).unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Hud)).unwrap();
    let mut saw_opening = false;
    let mut opened = false;
    session.until_timeout(Duration::from_secs(3), |event| match event {
        Update::Capture { active: true, .. } => panic!("failed open must not become active"),
        Update::Capture {
            active: false,
            can_stop: true,
            can_start: false,
            status,
            ..
        } if status == "Opening sources; awaiting first saved audio block" => {
            saw_opening = true;
            false
        }
        Update::FixtureCaptureOpened(_) => {
            assert!(saw_opening, "opening state must precede capture installation");
            opened = true;
            false
        }
        Update::CaptureInterrupted(alert) => {
            assert!(saw_opening && opened);
            assert!(!alert.started);
            true
        }
        _ => false,
    });
    released.recv_timeout(Duration::from_secs(3)).unwrap();
    drop(release_gate);
    session.until(|event| matches!(event, Update::Capture {
        active: false,
        can_stop: false,
        can_start: true,
        ..
    }));
}

#[test]
fn release_registration_failure_preserves_notice_and_clears_opening_state() {
    let dir = tempfile::tempdir().unwrap();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }
        .save(dir.path())
        .unwrap();
    let session = Session::with_inputs(
        dir.path(),
        || Ok(vec![SYNTHETIC_ROUTE.into()]),
        |_| panic!("unexpected clipboard"),
    );
    session.until(|e| matches!(e, Update::Ready));
    session
        .tx
        .send(Request::FixtureFailNextRelease(
            "synthetic release registration failure".into(),
        ))
        .unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
    let mut saw_opening = false;
    let mut saw_notice = false;
    let mut interrupted = false;
    session.until_timeout(Duration::from_secs(15), |event| match event {
        Update::Capture { active: true, .. } => panic!("missing synthetic route became active"),
        Update::Capture {
            active: false,
            can_stop: true,
            can_start: false,
            status,
            ..
        } if status == "Opening sources; awaiting first saved audio block" => {
            if !saw_notice {
                saw_opening = true;
            }
            false
        }
        Update::Notice(message)
            if message.starts_with(
                "Automatic journal release unavailable: synthetic release registration failure. Recording continues; use recovery to review the source.",
            ) =>
        {
            assert!(saw_opening, "release registration runs after opening publication");
            saw_notice = true;
            false
        }
        Update::CaptureInterrupted(_) => {
            interrupted = true;
            false
        }
        Update::Capture { active: false, can_stop: false, can_start: true, .. } if saw_notice => true,
        _ => false,
    });
    assert!(saw_opening && saw_notice && interrupted);
}

#[test]
fn unavailable_durable_destination_fails_before_native_input_opens() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }.save(root).unwrap();
    fs::create_dir(root.join(".track-names.lock")).unwrap();
    let session = Session::with_inputs(root, || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| panic!("unexpected clipboard"));
    session.until(|e| matches!(e, Update::Ready));
    session.tx.send(Request::Start).unwrap();
    let mut saw_opening = false;
    session.until(|e| match e {
        Update::Capture {
            active: false,
            can_stop: true,
            can_start: false,
            status,
            ..
        } if status == "Opening sources; awaiting first saved audio block" => {
            saw_opening = true;
            false
        }
        Update::RecordingSetupRequired { setup: RecordingSetup::StorageUnavailable, .. } => {
            assert!(saw_opening, "opening state must precede the setup failure");
            false
        }
        Update::Capture { active: false, can_stop: false, can_start: true, .. } => {
            assert!(saw_opening);
            true
        }
        Update::Capture { active: true, .. } => {
            panic!("input opened with an unavailable destination")
        }
        _ => false,
    });
    assert!(saw_opening);
    assert!(recording::discover(root).unwrap().is_empty());
}

#[test]
fn captions_only_lecture_cannot_fall_back_to_durable_capture() {
    use service::capture_preferences::AudioRoute;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    Settings {
        capture_routes: [("Lecture".into(), vec![AudioRoute::Playback(Some(SYNTHETIC_ROUTE.into()))])].into(),
        keep_history: false, keep_audio: false, ..Default::default()
    }.save(root).unwrap();
    let workspace = utterlane_desktop::app_data::AppData::open(root).unwrap();
    let (tx, rx) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    tx.send(Request::Mode("Lecture".into())).unwrap();
    tx.send(Request::Start).unwrap();
    tx.send(Request::Quit).unwrap();
    service::run_with_platform(workspace, rx, tx, ui, || Ok(vec![]), || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| {
        panic!("unexpected clipboard")
    });
    let events: Vec<_> = events.try_iter().collect();
    assert!(events.iter().any(|e| matches!(e, Update::RecordingSetupRequired { setup: RecordingSetup::ChooseModel, .. })));
    assert!(!events.iter().any(|e| matches!(e, Update::Capture { can_stop: true, .. })));
    assert!(recording::discover(root).unwrap().is_empty());
}

#[test]
fn cancel_before_first_write_ignores_late_readiness_and_start() {
    let dir = tempfile::tempdir().unwrap();
    Settings { microphone: Some(SYNTHETIC_ROUTE.into()), ..Default::default() }.save(dir.path()).unwrap();
    let session = Session::with_inputs(dir.path(), || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| panic!("unexpected clipboard"));
    session.until(|e| matches!(e, Update::Ready));
    let (released, release) = mpsc::channel();
    let (unblock, drain) = mpsc::channel();
    let (later_released, later_release) = mpsc::channel();
    let (_later_unblock, later_drain) = mpsc::channel();
    let first_write = Arc::new(AtomicBool::new(false));
    session.tx.send(Request::FixturePendingRoute(released, drain, first_write.clone(), None)).unwrap();
    session.tx.send(Request::FixtureRoute(later_released, later_drain, None)).unwrap();
    session.tx.send(Request::Start).unwrap();
    let mut generation = None;
    session.until(|e| {
        if let Update::CaptureGeneration(Some(current)) = e { generation = Some(current); }
        generation.is_some()
    });
    session.tx.send(Request::Stop).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    first_write.store(true, Ordering::Release);
    unblock.send(()).unwrap();
    session.tx.send(Request::StartAfterRelease { generation: generation.unwrap(), origin: service::CaptureOrigin::Hud }).unwrap();
    session.tx.send(Request::RefreshInputs).unwrap();
    session.until(|e| {
        assert!(!matches!(e, Update::Capture { active: true, .. } | Update::CaptureGeneration(Some(_)) ));
        matches!(e, Update::Inputs(_))
    });
    assert!(later_release.try_recv().is_err());
    assert!(recording::discover(dir.path()).unwrap().is_empty());
}

#[test]
fn an_audio_only_home_take_does_not_hold_an_earlier_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let engine = root.join("fixture-engine.exe");
    let model = root.join("fixture-model.gguf");
    fs::write(&engine, b"fixture never executes").unwrap();
    fs::write(&model, b"fixture never loads").unwrap();
    Settings {
        engine: Some(engine), model: Some(model.clone()), microphone: Some(SYNTHETIC_ROUTE.into()),
        auto_copy: false, ..Default::default()
    }.save(root).unwrap();
    let session = Session::with_inputs(root, || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| panic!("unexpected clipboard"));
    session.until(|e| matches!(e, Update::Ready));
    let (release_old, old_released) = mpsc::channel();
    let (unblock_old, old_drain) = mpsc::channel();
    let (release_new, _new_released) = mpsc::channel();
    let (_unblock_new, new_drain) = mpsc::channel();
    session.tx.send(Request::FixtureRoute(release_old, old_drain, None)).unwrap();
    session.tx.send(Request::FixtureRoute(release_new, new_drain, None)).unwrap();
    let start = || Request::StartFrom(service::CaptureOrigin::Home);
    session.tx.send(start()).unwrap();
    let mut earlier = String::new();
    session.until(|e| match e {
        Update::HomeStarted(id) => { earlier = id; true }
        _ => false,
    });
    session.until(|e| matches!(e, Update::Capture { active: true, .. }));
    session.tx.send(Request::Stop).unwrap();
    old_released.recv_timeout(Duration::from_secs(2)).unwrap();
    session.until(|e| matches!(e, Update::Capture { can_start: true, .. }));
    fs::remove_file(model).unwrap();
    session.tx.send(start()).unwrap();
    session.until(|e| matches!(e, Update::HudLive(words, status) if words.is_empty() && status == "Transcription unavailable"));
    session.until(|e| matches!(e, Update::Capture { active: true, can_stop: true, .. }));
    session.tx.send(Request::FixtureCompleted(earlier.clone(), utterlane_desktop::transcription::JobResult {
        raw: "Earlier words".into(), corrected: "Earlier words".into(), recovery_warning: None,
    })).unwrap();
    session.until(|e| matches!(e, Update::HomeFinal { id, text, .. } if id == earlier && text == "Earlier words"));
    unblock_old.send(()).unwrap();
}

const CRASH_PREFIX: [[i16; 4]; 2] = [[7, -2, 321, -2345], [0, i16::MIN, i16::MAX, 81]];
const CRASH_BUFFERED_TAIL: [i16; 3] = [77, -88, 123];
const CRASH_WORDS: &str = "The committed words.\nNext line.";

fn crash_boundary(root: &Path, stage: &str, take: &str) -> ! {
    let staging = root.join(format!("pending-{stage}"));
    fs::write(&staging, take).unwrap();
    fs::rename(staging, root.join(format!("ready-{stage}"))).unwrap();
    loop {
        std::hint::black_box(CRASH_BUFFERED_TAIL);
        thread::park();
    }
}

#[test]
#[ignore = "child of degraded_start_recovers_committed_pcm_after_process_kill"]
fn degraded_recording_writer() {
    let root = std::path::PathBuf::from(std::env::var_os("UTTERLANE_DEGRADED_TEST_ROOT").unwrap());
    let stage = std::env::var("UTTERLANE_TEST_CRASH_STAGE").unwrap();
    if stage == "recovery" {
        let take = fs::read_to_string(root.join("ready-segment")).unwrap();
        let session = Session::open(&root);
        session.until(|e| matches!(e, Update::Recovery { id, text, can_export: true, .. }
            if id == take && text == CRASH_WORDS));
        // Enter the real journal replay and stop with the verified reader still holding the source open.
        recording::visit_segments(&root, &take, |start, end, words| {
            assert_eq!((start, end, words), (0, 4, CRASH_WORDS));
            crash_boundary(&root, &stage, &take);
        }).expect("recovery reader should reach the first committed segment");
        panic!("no committed segment reached");
    }
    let session = Session::with_inputs(&root, || Ok(vec![SYNTHETIC_ROUTE.into()]), |_| panic!("unexpected clipboard"));
    session.until(|e| matches!(e, Update::Ready));
    let (released, release) = mpsc::channel();
    let (_unblock, drain) = mpsc::channel();
    let (entered, finalizing) = mpsc::channel();
    let first_write = Arc::new(AtomicBool::new(false));
    session.tx.send(Request::FixturePendingRoute(released, drain, first_write.clone(), Some(entered))).unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
    let mut take = String::new();
    session.until(|e| match e {
        Update::FixtureCaptureOpened(id) => { take = id; true }
        Update::RecordingSetupRequired { setup, .. } => panic!("fixture Start blocked: {setup:?}"),
        _ => false,
    });
    // Replace only the physical input. The fixture writes through the production capture store before sending the readiness acknowledgment.
    let mut sink = PcmSink::new(&root, &take).unwrap();
    for block in CRASH_PREFIX {
        sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &block).unwrap();
    }
    if stage != "capture" {
        sink.commit_segment(0, 4, CRASH_WORDS).unwrap();
    }
    first_write.store(true, Ordering::Release);
    session.until(|e| matches!(e, Update::Capture { active: true, can_stop: true, .. }));
    if stage == "finalization" {
        session.tx.send(Request::Stop).unwrap();
        release.recv_timeout(Duration::from_secs(3)).unwrap();
        finalizing.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    // Keep the writer and the simulated input tail alive without committing Stop or that tail.
    crash_boundary(&root, &stage, &take);
}

#[test]
fn degraded_start_recovers_committed_pcm_after_process_kill() {
    use std::process::{Child, Command, Stdio};
    struct Writer(Child);
    impl Drop for Writer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let kill_at = |root: &Path, stage: &str| {
        let mut writer = Writer(Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "service_tests::degraded_recording_writer", "--ignored", "--nocapture"])
            .env("UTTERLANE_DEGRADED_TEST_ROOT", root)
            .env("UTTERLANE_TEST_CRASH_STAGE", stage)
            .stdin(Stdio::null())
            .spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        let id = loop {
            match fs::read_to_string(root.join(format!("ready-{stage}"))) {
                Ok(id) => break id,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => panic!("read fixture readiness: {e}"),
            }
            assert!(writer.0.try_wait().unwrap().is_none(), "capture writer exited before acknowledging PCM");
            assert!(Instant::now() < deadline, "capture writer never acknowledged PCM");
            thread::sleep(Duration::from_millis(10));
        };
        writer.0.kill().unwrap();
        assert!(!writer.0.wait().unwrap().success());
        id
    };

    for (stage, discard) in [("capture", false), ("segment", true), ("finalization", false), ("recovery", false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        Settings { microphone: Some(SYNTHETIC_ROUTE.into()), engine: Some(root.join("missing-crispasr.exe")), ..Default::default() }.save(root).unwrap();
        let id = kill_at(root, if stage == "recovery" { "segment" } else { stage });
        if stage == "recovery" {
            assert_eq!(kill_at(root, stage), id);
        }
        let recovered = recording::inspect(root, &id).unwrap();
        assert_eq!(recovered.evidence, recording::Evidence::Interrupted);
        let summary = recovered.summary.unwrap();
        assert_eq!((summary.frames, summary.segments), (8, u64::from(stage != "capture")));
        println!("{stage}: {} confirmed PCM frames, {} committed segments, {} synthetic buffered frames unwritten",
            summary.frames, summary.segments, CRASH_BUFFERED_TAIL.len());
        let journal = root.join(format!("capture-{id}.ulc"));
        let original = fs::read(&journal).unwrap();

        let expect_take = |event| matches!(event, Update::Recovery {
            id: current, title, info, text, can_export: true, can_transcribe: false, speech_setup: Some(RecordingSetup::ChooseModel), busy: false, ..
        } if current == id && title.starts_with("Interrupted take") && info.contains("8 frames")
            && text == if stage == "capture" { "" } else { CRASH_WORDS });
        let session = Session::open(root);
        session.until(expect_take);
        session.tx.send(Request::Defer(id.clone())).unwrap();
        session.until(|e| matches!(e, Update::Recovery { id, deferred: 1, .. } if id.is_empty()));
        drop(session);
        assert_eq!(fs::read(&journal).unwrap(), original);

        let session = Session::open(root);
        session.until(|e| matches!(e, Update::Recovery { id, deferred: 1, .. } if id.is_empty()));
        session.tx.send(Request::Review).unwrap();
        session.until(expect_take);
        // Check the independently replayed capture-store samples even on the explicit-discard branch.
        let fixture_output = root.join("fixture-prefix.wav");
        recording::export_wav(root, &id, &fixture_output).unwrap();
        let pcm: Vec<_> = CRASH_PREFIX.into_iter().flatten().flat_map(i16::to_le_bytes).collect();
        assert_eq!(&fs::read(fixture_output).unwrap()[44..], pcm.as_slice());
        if discard {
            session.tx.send(Request::Discard(id.clone())).unwrap();
            session.until(|e| matches!(e, Update::Recovery { id, deferred: 0, .. } if id.is_empty()));
            assert!(!journal.exists());
        } else {
            let occupied = root.join("occupied.wav");
            fs::write(&occupied, b"keep existing destination").unwrap();
            session.tx.send(Request::ExportAudio(id.clone(), occupied.clone())).unwrap();
            session.until(|e| matches!(e, Update::Recovery { id: current, export_outcome: Some(Err(message)), .. }
                if current == id && message.contains("occupied.wav")));
            assert_eq!(fs::read(&occupied).unwrap(), b"keep existing destination");
            assert_eq!(fs::read(&journal).unwrap(), original);

            let output = root.join("recovered.wav");
            session.tx.send(Request::ExportAudio(id.clone(), output.clone())).unwrap();
            session.until(|e| matches!(e, Update::Notice(message) if message.starts_with("Verified audio exported")));
            let wav = fs::read(output).unwrap();
            assert_eq!(&wav[44..], pcm.as_slice());
            assert_eq!(fs::read(&journal).unwrap(), original);
        }
        drop(session);
        assert!(JobStore::open(root).unwrap().list().unwrap().is_empty());
    }
}

#[test]
fn discard_shortcut_cannot_stop_a_different_live_generation() {
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("fixture-crispasr.exe");
    let model = dir.path().join("fixture.gguf");
    fs::write(&engine, b"not executed by the fixture route").unwrap();
    fs::write(&model, b"not loaded by the fixture route").unwrap();
    Settings { engine: Some(engine), model: Some(model), ..Settings::default() }
        .save(dir.path()).unwrap();
    let session = Session::with_inputs(dir.path(), || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("discard must not publish clipboard text")
    });
    session.until(|event| matches!(event, Update::Ready));
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session.tx.send(Request::FixtureRoute(released, drain, None)).unwrap();
    session.tx.send(Request::Start).unwrap();
    let mut generation = None;
    session.until(|event| {
        if let Update::CaptureGeneration(Some(value)) = event {
            generation = Some(value);
        }
        generation.is_some()
    });
    let generation = generation.unwrap();
    let discard = |generation, key, at| Request::DiscardActive { generation, key, at };
    use utterlane_desktop::settings::DiscardKey;
    let now = std::time::Instant::now();
    session.tx.send(discard(generation.wrapping_sub(1), DiscardKey::Escape, now)).unwrap();
    session.tx.send(discard(generation, DiscardKey::F8, now)).unwrap();
    session.tx.send(discard(generation, DiscardKey::Escape, now - Duration::from_secs(2))).unwrap();
    session.tx.send(Request::RefreshInputs).unwrap();
    session.until(|event| match event {
        Update::CaptureGeneration(current) => {
            assert_eq!(current, Some(generation));
            true
        }
        _ => false,
    });
    assert!(release.try_recv().is_err());
    use crate::service::capture_preferences::CapturePreference;
    for key in [DiscardKey::F8, DiscardKey::Escape] {
        session.tx.send(Request::CapturePreference(CapturePreference::DiscardKey(key))).unwrap();
        session.until(|event| matches!(event, Update::CaptureGeneration(Some(current)) if current != generation));
    }
    session.tx.send(discard(generation, DiscardKey::Escape, std::time::Instant::now())).unwrap();
    session.tx.send(Request::RefreshInputs).unwrap();
    let mut fresh = None;
    session.until(|event| {
        if let Update::CaptureGeneration(current) = event {
            assert_ne!(current, Some(generation));
            assert!(current.is_some(), "a confirmation before a rebind cannot discard");
            fresh = current;
        }
        fresh.is_some()
    });
    assert!(release.try_recv().is_err());
    session.tx.send(Request::Stop).unwrap();
    session.until(|event| matches!(event, Update::Capture { active: true, status, .. } if status == "Recording · finishing capture…"));
    session.tx.send(discard(fresh.unwrap(), DiscardKey::Escape, std::time::Instant::now())).unwrap();
    release.recv_timeout(Duration::from_millis(350)).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    done.send(()).unwrap();
    assert!(recording::discover(dir.path()).unwrap().is_empty());
}

#[test]
fn reselecting_speech_components_works_when_both_saved_paths_have_moved() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let missing_engine = root.join("old-engine.exe");
    let missing_model = root.join("old-model.gguf");
    Settings {
        engine: Some(missing_engine.clone()),
        model: Some(missing_model.clone()),
        ..Settings::default()
    }.save(root).unwrap();
    let model = root.join("new-model.gguf");
    let mut header = b"GGUF".to_vec();
    header.extend(3u32.to_le_bytes());
    header.extend(1u64.to_le_bytes());
    header.extend(1u64.to_le_bytes());
    fs::write(&model, header).unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::SelectSpeechModel(model.clone())).unwrap();
    session.until(|event| match event {
        Update::Options { model: Some(active), .. } if active == model => true,
        Update::Notice(message) if message.starts_with("Checking") => false,
        Update::Notice(message) => panic!("the old engine blocked model repair: {message}"),
        _ => false,
    });
    assert_eq!(Settings::load(root).unwrap().engine, Some(missing_engine));
}

#[test]
fn stop_keeps_the_input_open_and_accepts_a_next_start_during_the_tail() {
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("fixture-crispasr.exe");
    let model = dir.path().join("fixture.gguf");
    fs::write(&engine, b"not executed by the fixture route").unwrap();
    fs::write(&model, b"not loaded by the fixture route").unwrap();
    Settings { engine: Some(engine), model: Some(model), ..Settings::default() }
        .save(dir.path()).unwrap();
    let workspace = utterlane_desktop::app_data::AppData::open(dir.path()).unwrap();
    let (tx, rx) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    let sender = tx.clone();
    let worker = thread::spawn(move || {
        service::run_with_platform(
            workspace,
            rx,
            sender,
            ui,
            || Ok(vec!["Fixture mic".into()]),
            || Ok(vec![]),
            |_| panic!("unexpected clipboard"),
        )
    });
    let session = Session {
        tx,
        events,
        worker: Some(worker),
    };
    session.until(|e| matches!(e, Update::Ready));
    let (released, release) = mpsc::channel();
    let (unblock, old_verification) = mpsc::channel();
    let (second_released, second_release) = mpsc::channel();
    let (second_done, second_verification) = mpsc::channel();
    // Declare gates after the session, so even a failed assertion unblocks shutdown before joining the service.
    session
        .tx
        .send(Request::FixtureRoute(released, old_verification, None))
        .unwrap();
    session
        .tx
        .send(Request::FixtureRoute(second_released, second_verification, None))
        .unwrap();
    session.tx.send(Request::Start).unwrap();
    session.until(|e| {
        matches!(
            e,
            Update::Capture {
                active: false,
                can_stop: true,
                can_start: false,
                ..
            }
        )
    });
    session.until(|e| matches!(e, Update::Capture { active: true, .. }));
    let stop = std::time::Instant::now();
    session.tx.send(Request::Stop).unwrap();
    assert!(matches!(
        release.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    session.tx.send(Request::Stop).unwrap();
    session.tx.send(Request::Start).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(
        stop.elapsed() >= Duration::from_millis(500),
        "input released before the capture tail elapsed"
    );
    // The old take reports active during the tail. Wait for its generation to close before accepting an active event for the new take.
    session.until(|e| matches!(e, Update::CaptureGeneration(None)));
    session.until(|e| matches!(e, Update::Capture { active: true, .. }));
    session.tx.send(Request::Stop).unwrap();
    second_release.recv_timeout(Duration::from_secs(2)).unwrap();
    second_done.send(()).unwrap();
    unblock.send(()).unwrap();
}

#[test]
fn repeated_stop_shortcut_does_not_reopen_the_input() {
    check_stop_does_not_reopen_input(false);
}

#[test]
fn quitting_during_device_release_cancels_the_queued_start() {
    check_stop_does_not_reopen_input(true);
}

fn check_stop_does_not_reopen_input(quit_during_release: bool) {
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("fixture-crispasr.exe");
    let model = dir.path().join("fixture.gguf");
    fs::write(&engine, b"fixture engine").unwrap();
    fs::write(&model, b"fixture model").unwrap();
    Settings { engine: Some(engine), model: Some(model), ..Settings::default() }
        .save(dir.path()).unwrap();

    let session = Session::with_inputs(dir.path(), || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("unexpected clipboard")
    });
    session.until(|event| matches!(event, Update::Ready));
    let (releasing, release_started) = mpsc::channel();
    let (release, release_gate) = mpsc::channel();
    let (finish, finalizer_gate) = mpsc::channel();
    let (extra, extra_release) = mpsc::channel();
    let (extra_finish, extra_finalizer) = mpsc::channel();
    session.tx.send(Request::FixtureRoute(releasing, finalizer_gate, Some(release_gate))).unwrap();
    session.tx.send(Request::FixtureRoute(extra, extra_finalizer, None)).unwrap();
    session.tx.send(Request::Toggle).unwrap();
    session.until(|event| matches!(event, Update::Capture { active: true, .. }));
    session.tx.send(Request::Toggle).unwrap();
    session.until(|event| matches!(event, Update::Capture { active: true, status, .. } if status == "Recording · finishing capture…"));
    session.tx.send(if quit_during_release { Request::Start } else { Request::Toggle }).unwrap();
    release_started.recv_timeout(Duration::from_secs(2)).unwrap();
    if quit_during_release {
        session.tx.send(Request::Quit).unwrap();
    } else {
        session.tx.send(Request::Toggle).unwrap();
    }
    release.send(()).unwrap();
    finish.send(()).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    if !quit_during_release {
        session.until(|event| match event {
            Update::Capture { active: true, .. } => panic!("a second Stop reopened the input"),
            Update::Capture { can_start: true, .. } => true,
            _ => false,
        });
        session.tx.send(Request::Quit).unwrap();
    }
    extra_finish.send(()).unwrap();
    session.until(|event| {
        assert!(!matches!(event, Update::CaptureGeneration(Some(_))), "a new recording opened after Stop or Quit");
        matches!(event, Update::Quit)
    });
    assert!(extra_release.try_recv().is_err(), "unexpected input had to be closed again");
}

#[test]
#[ignore = "local duration-scaling measurement, kept out of routine controller checks"]
fn measure_writer_finish_and_verified_journal_replay() {
    use std::time::Instant;
    for seconds in [1, 300] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut stop = Vec::new();
        let mut read = Vec::new();
        for run in 0..3 {
            let id = format!("duration-{run}");
            let mut source = PcmSink::new(root, &id).unwrap();
            for _ in 0..seconds {
                source
                    .accept(
                        InputFormat {
                            sample_rate: 16000,
                            channels: 1,
                        },
                        &[7; 16000],
                    )
                    .unwrap();
            }
            let begin = Instant::now();
            source.finish().unwrap();
            stop.push(begin.elapsed().as_micros());
            let begin = Instant::now();
            let summary = recording::inspect(root, &id).unwrap().summary.unwrap();
            read.push(begin.elapsed().as_micros());
            assert_eq!(summary.frames, seconds * 16000);
        }
        stop.sort();
        read.sort();
        eprintln!(
            "{seconds}s, 16 kHz mono: median writer finish {} us; median verified PCM replay {} us",
            stop[1], read[1]
        );
    }
}
impl Session {
    fn open(root: &Path) -> Self {
        Self::with_clipboard(root, |_| panic!("unexpected clipboard write"))
    }
    fn with_clipboard(root: &Path, copy: fn(&str) -> std::io::Result<()>) -> Self {
        Self::with_inputs(root, || Ok(vec![]), copy)
    }
    fn with_inputs(
        root: &Path,
        inputs: fn() -> std::io::Result<Vec<String>>,
        copy: fn(&str) -> std::io::Result<()>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let (ui, events) = mpsc::channel();
        let sender = tx.clone();
        let workspace = utterlane_desktop::app_data::AppData::open(root).unwrap();
        let worker = thread::spawn(move || {
            service::run_with_platform(
                workspace,
                rx,
                sender,
                ui,
                inputs,
                || Ok(vec![]),
                copy,
            )
        });
        Self {
            tx,
            events,
            worker: Some(worker),
        }
    }
    #[track_caller]
    fn until(&self, check: impl FnMut(Update) -> bool) {
        self.until_timeout(Duration::from_secs(5), check);
    }

    #[track_caller]
    fn until_timeout(&self, timeout: Duration, mut check: impl FnMut(Update) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "workspace event deadline expired");
            if check(self.events.recv_timeout(remaining).expect("workspace event")) {
                return;
            }
        }
    }

    #[track_caller]
    fn expect_recognition<T>(
        &self,
        expected: &str,
        is_job: impl Fn(&str) -> bool,
        receipt: impl Fn(&Update) -> Option<T>,
    ) -> T {
        // A quiet inbox is normal while the external engine probes, decodes, and publishes. Use an overall deadlock watchdog and fail immediately on a terminal job outcome.
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut last_job = None;
        let mut last_notice = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "{expected}: job {last_job:?}; notice {last_notice:?}; watchdog expired"
            );
            let event = self.events.recv_timeout(remaining).unwrap_or_else(|error| {
                panic!("{expected}: job {last_job:?}; notice {last_notice:?}; {error}")
            });
            if let Some(result) = receipt(&event) {
                return result;
            }
            match event {
                Update::Catalog { queue, .. } => {
                    if let Some((id, _, status)) = queue.into_iter().find(|row| is_job(&row.0)) {
                        assert!(
                            !status.starts_with("Pending retry"),
                            "{expected}: {id}: {status}; notice {last_notice:?}"
                        );
                        last_job = Some((id, status));
                    }
                }
                Update::Notice(notice) => last_notice = Some(notice),
                Update::HudFinished(id) if is_job(&id) => {
                    panic!(
                        "{expected}: {id} terminated without the expected receipt; job {last_job:?}; notice {last_notice:?}"
                    );
                }
                Update::Quit => {
                    panic!("{expected}: workspace shut down; job {last_job:?}; notice {last_notice:?}");
                }
                _ => (),
            }
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.send(Request::Quit);
        self.worker.take().unwrap().join().unwrap();
    }
}

#[test]
fn import_feedback_reports_every_skipped_file_and_replaces_previous_selection() {
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(root.path());
    session.until(|e| matches!(e, Update::Ready));
    for reasons in [vec!["first.3gp: no audio".to_owned(), "second.wav: truncated".to_owned()], vec![]] {
        session.tx.send(Request::Imported(Ok((vec![], reasons.clone())))).unwrap();
        let mut feedback = None;
        session.until(|event| match event {
            Update::SkippedImports(items) => { feedback = Some(items); false }
            Update::Notice(text) => text.contains("files queued"),
            _ => false,
        });
        assert_eq!(feedback, Some(reasons));
    }
}

#[test]
fn relaunch_clears_confirmed_notes_retry_payloads_but_keeps_unconfirmed_text() {
    use utterlane_desktop::notes::{self, Destination, NotesPreferences};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let notebook = root.join("chosen.md");
    fs::write(&notebook, "Original").unwrap();
    let prefs = NotesPreferences::selected(
        Destination::Notebook(notebook.clone()),
        "".into(),
        "\n".into(),
    )
    .unwrap();
    for id in ["notes-completed", "notes-pending"] {
        notes::prepare(root, id, std::time::SystemTime::now(), &prefs).unwrap();
        if id == "notes-completed" {
            notes::deliver_take(root, id, Some("Delivered")).unwrap();
        }
        let retry = root.join("notes").join(format!("note-{id}"));
        fs::write(retry.join("body.json"), r#""Staged""#).unwrap();
        fs::write(
            retry.join("markdown-delivery.json"),
            b"fixture retry material",
        )
        .unwrap();
    }
    fs::write(&notebook, "My later edit").unwrap();
    let session = Session::open(root);
    session.until(|u| matches!(u, Update::Ready));
    drop(session);
    for name in ["body.json", "markdown-delivery.json"] {
        assert!(!root.join("notes/note-notes-completed").join(name).exists());
        assert!(root.join("notes/note-notes-pending").join(name).is_file());
    }
    assert_eq!(fs::read(&notebook).unwrap(), b"My later edit");
}

#[test]
fn relaunch_offers_verified_audio_and_text_without_recognition_or_valid_preferences() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("settings.json"), b"broken").unwrap();
    let mut sink = PcmSink::new(root, "meeting-recovery").unwrap();
    sink.accept(
        InputFormat {
            channels: 1,
            sample_rate: 16000,
        },
        &vec![2; 20000],
    )
    .unwrap();
    sink.commit_segment(0, 16000, "one saved sentence").unwrap();
    drop(sink);
    let original = fs::read(root.join("capture-meeting-recovery.ulc")).unwrap();
    {
        let s = Session::open(root);
        s.until(|event|matches!(event,Update::Recovery{id,info,text,can_transcribe:false,..} if id=="meeting-recovery" && info.contains("0:01.250") && text=="one saved sentence"));
        s.until(|event| matches!(event, Update::Ready));
        s.tx.send(Request::Transcribe("meeting-recovery".into()))
            .unwrap();
        s.until(|event| matches!(event,Update::Notice(reason) if reason.contains("retained")));
        s.tx.send(Request::Defer("meeting-recovery".into()))
            .unwrap();
        s.until(|event| matches!(event,Update::Recovery{id,deferred:1,..} if id.is_empty()));
        s.tx.send(Request::Discard("meeting-recovery".into()))
            .unwrap();
        s.until(
            |event| matches!(event,Update::Notice(reason) if reason.contains("selection changed")),
        );
    }
    assert_eq!(
        fs::read(root.join("capture-meeting-recovery.ulc")).unwrap(),
        original
    );
    assert_eq!(fs::read(root.join("settings.json")).unwrap(), b"broken");
    {
        let s = Session::open(root);
        s.until(|event| matches!(event,Update::Recovery{id,deferred:1,..} if id.is_empty()));
        s.tx.send(Request::Review).unwrap();
        s.until(|event| matches!(event,Update::Recovery{id,..} if id=="meeting-recovery"));
        s.tx.send(Request::Discard("someone-else".into())).unwrap();
        s.until(
            |event| matches!(event,Update::Notice(reason) if reason.contains("selection changed")),
        );
        assert_eq!(
            fs::read(root.join("capture-meeting-recovery.ulc")).unwrap(),
            original
        );
        s.tx.send(Request::Discard("meeting-recovery".into()))
            .unwrap();
        s.until(|event| matches!(event, Update::HomeDiscarded(id) if id == "take-meeting-recovery"));
        s.until(|event| matches!(event,Update::Notice(reason) if reason.contains("Discarded")));
    }
    assert!(recording::discover(root).unwrap().is_empty());
}

#[test]
fn both_retention_switches_off_never_enumerates_or_starts_microphone() {
    let dir = tempfile::tempdir().unwrap();
    Settings {
        keep_history: false,
        keep_audio: false,
        ..Settings::default()
    }
    .save(dir.path())
    .unwrap();
    let ws = utterlane_desktop::app_data::AppData::open(dir.path()).unwrap();
    let (tx, rx) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    for req in [Request::RefreshInputs, Request::Notes, Request::Quit] {
        tx.send(req).unwrap();
    }
    service::run_with_platform(
        ws,
        rx,
        tx,
        ui,
        || panic!("disabled microphone enumerated"),
        || panic!("disabled playback enumerated"),
        |_| panic!("unexpected clipboard write"),
    );
    assert!(
        events
            .try_iter()
            .any(|e| matches!(e, Update::RecordingSetupRequired { setup: RecordingSetup::StorageUnavailable, .. }))
    );
    assert!(recording::discover(dir.path()).unwrap().is_empty());
}

#[test]
fn retention_autosave_saves_and_acknowledges_its_revision() {
    use utterlane_desktop::retention::{AudioFormat, RetentionPolicy, RetentionWindow::{OneDay, SevenDays}};
    let dir = tempfile::tempdir().unwrap();
    let session = Session::open(dir.path());
    session.until(|event| matches!(event, Update::Ready));
    let policy = RetentionPolicy {
        text: Some(SevenDays),
        audio: Some(OneDay),
        audio_format: AudioFormat::M4aAacLc,
        import_max_seconds: None,
        import_max_mb: None,
    };
    session.tx.send(Request::RetentionPolicy { policy, revision: 7 }).unwrap();
    session.until(|event| {
        matches!(
            event,
            Update::RetentionPolicySaved { revision: 7, result: Ok(saved) } if saved == policy
        )
    });
    assert_eq!(Settings::load(dir.path()).unwrap().retention_policy(), policy);
}

#[test]
fn recovery_first_enqueue_uses_start_consent_even_with_different_current_settings() {
    use utterlane_desktop::retention::RetentionWindow::{OneHour, SevenDays};
    for keep_text in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let id = "meeting-v2-12";
        let mut sink = PcmSink::new(root, id).unwrap();
        sink.accept(
            InputFormat {
                channels: 1,
                sample_rate: 16000,
            },
            &[19; 320],
        )
        .unwrap();
        drop(sink);
        let original = Settings {
            keep_history: keep_text,
            keep_audio: !keep_text,
            text_retention: SevenDays,
            audio_retention: OneHour,
            ..Settings::default()
        }
        .retention_policy();
        let group = root.join(format!("trackset-{id}"));
        fs::create_dir(&group).unwrap();
        fs::write(group.join("routes.json"), serde_json::to_vec(&serde_json::json!({
            "version":2, "take_id":id, "started_unix_ms":1, "language":"fr", "tracks":[{"journal_id":id, "source":{"Input":null}}],"retention":original
        })).unwrap()).unwrap();
        Settings {
            keep_history: !keep_text,
            keep_audio: keep_text,
            engine: Some(root.join("absent.exe")),
            model: Some(root.join("absent.gguf")),
            ..Settings::default()
        }
        .save(root)
        .unwrap();
        let journal = root.join(format!("capture-{id}.ulc"));
        let before = fs::read(&journal).unwrap();
        let s = Session::open(root);
        s.until(|e| matches!(e, Update::Ready));
        s.tx.send(Request::Transcribe(id.into())).unwrap();
        s.until(|e| matches!(e, Update::Catalog {queue,..} if queue.iter().any(|r| r.0 == format!("take-{id}"))));
        drop(s);
        let job = JobStore::open(root)
            .unwrap()
            .get(&format!("take-{id}"))
            .unwrap();
        assert_eq!(job.retention, Some(original));
        assert_eq!(job.selection.language.as_deref(), Some("fr"));
        assert_eq!(crate::history::submission_nanos(root, &job), Some(12));
        let mut changed = Settings::load(root).unwrap();
        changed.recognition_language = Some("en".into());
        changed.model = Some(root.join("replacement.gguf"));
        changed.save(root).unwrap();
        let s = Session::open(root);
        s.until(|e| matches!(e, Update::Ready));
        s.tx.send(Request::Transcribe(id.into())).unwrap();
        s.until(|e| matches!(e, Update::Catalog { queue, .. } if queue.iter().any(|row| row.0 == job.id && row.2.contains("Pending retry"))));
        drop(s);
        let retried = JobStore::open(root).unwrap().get(&job.id).unwrap();
        let mut expected = original;
        expected.restrict(changed.retention_policy());
        assert_eq!(retried.retention, Some(expected));
        assert_eq!(retried.selection.model, changed.model.unwrap());
        assert_eq!(retried.selection.language.as_deref(), Some("fr"));
        assert_eq!(fs::read(&journal).unwrap(), before);
    }
}

#[test]
fn integrated_recovery_first_enqueue_uses_start_consent() {
    use utterlane_desktop::retention::RetentionWindow::{OneHour, SevenDays};
    for keep_text in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let id = "meeting-v2-12";
        let mut sink = PcmSink::new(root, id).unwrap();
        sink.accept(
            InputFormat {
                channels: 1,
                sample_rate: 16000,
            },
            &[19; 320],
        )
        .unwrap();
        drop(sink);
        let original = Settings {
            keep_history: keep_text,
            keep_audio: !keep_text,
            text_retention: SevenDays,
            audio_retention: OneHour,
            ..Settings::default()
        }
        .retention_policy();
        let group = root.join(format!("trackset-{id}"));
        fs::create_dir(&group).unwrap();
        fs::write(group.join("routes.json"), serde_json::to_vec(&serde_json::json!({
            "version":2, "take_id":id, "started_unix_ms":1, "language":"fr", "tracks":[{"journal_id":id, "source":{"Input":null}}],"retention":original
        })).unwrap()).unwrap();
        Settings {
            keep_history: !keep_text,
            keep_audio: keep_text,
            engine: Some(root.join("absent.exe")),
            model: Some(root.join("absent.gguf")),
            ..Settings::default()
        }
        .save(root)
        .unwrap();
        let journal = root.join(format!("capture-{id}.ulc"));
        let before = fs::read(&journal).unwrap();
        let s = Session::open(root);
        s.until(|e| matches!(e, Update::Ready));
        s.tx.send(Request::Transcribe(id.into())).unwrap();
        s.until(|e| matches!(e, Update::Catalog {queue,..} if queue.iter().any(|r| r.0 == format!("take-{id}"))));
        drop(s);
        let job = JobStore::open(root)
            .unwrap()
            .get(&format!("take-{id}"))
            .unwrap();
        assert_eq!(job.retention, Some(original));
        assert_eq!(job.selection.language.as_deref(), Some("fr"));
        assert_eq!(fs::read(&journal).unwrap(), before);
    }
}

#[test]
fn live_status_keeps_failures_and_skips_out_of_caption_text() {
    use utterlane_desktop::live::{LivePhase, LiveSegment, LiveStatus};
    let mut status = LiveStatus {
        tentative: None,
        phase: LivePhase::Failed,
        worker_running: false,
        latest: None,
        committed_segments: 0,
        captured_frames: 32,
        sample_rate: 16_000,
        committed_frames: 0,
        processed_frames: 0,
        decode_seconds_per_frame: None,
        skipped_frames: 32,
        pending_frames: 0,
        last_skipped: None,
        error: Some("model unavailable".into()),
    };
    let (caption, info) = service::live_view(&status);
    assert!(
        caption.is_empty()
            && info.contains("model unavailable")
            && info.contains("32 audio frames skipped")
    );
    status.latest = Some(LiveSegment {
        start_frame: 0,
        end_frame: 16,
        text: "Saved words".into(),
    });
    status.captured_frames += 16;
    status.committed_frames = 16;
    status.committed_segments = 1;
    assert_eq!(service::live_view(&status).0, "Saved words");
}

#[test]
fn notes_folder_and_format_survive_restart_and_bad_destination() {
    use utterlane_desktop::notes::Destination;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    {
        let s = Session::open(root);
        s.until(|u| matches!(u, Update::Ready));
        s.tx.send(Request::NoteDestination(Destination::Folder(
            root.to_owned(),
        )))
        .unwrap();
        s.until(|u| matches!(u, Update::NotesSettings(Some(_))));
        s.tx.send(Request::NoteFormat("{time}: ".into(), "--".into()))
            .unwrap();
        s.until(|u| matches!(u,Update::Notice(msg) if msg.contains("format saved")));
        s.tx.send(Request::NoteDestination(Destination::Notebook(
            root.join("missing.md"),
        )))
        .unwrap();
        s.until(|u| matches!(u, Update::Notice(_)));
    }
    let s = Session::open(root);
    s.until(|u|matches!(u,Update::NotesSettings(Some(n)) if matches!(n.destination,Destination::Folder(_)) && n.prefix=="{time}: " && n.separator=="--"));
}

#[test]
fn legacy_note_recovery_offers_session_text_and_retries_delivery_without_history() {
    use std::process::Command;
    use utterlane_desktop::notes::{self, Destination, NotesPreferences};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let id = "notes-old";
    let job = format!("take-{id}");
    let notebook = root.join("chosen.md");
    fs::write(&notebook, "Header").unwrap();
    let prefs = NotesPreferences::selected(
        Destination::Notebook(notebook.clone()),
        String::new(),
        "\n".into(),
    )
    .unwrap();
    notes::prepare(&root, id, std::time::SystemTime::now(), &prefs).unwrap();
    let mut source = PcmSink::new(&root, id).unwrap();
    source
        .accept(
            InputFormat {
                channels: 1,
                sample_rate: 16000,
            },
            &[1, 2, 3],
        )
        .unwrap();
    drop(source);
    let journal = root.join(format!("capture-{id}.ulc"));
    let original = fs::read(&journal).unwrap();
    let engine = root.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
    let fixture = root.join("fixture.rs");
    fs::write(
        &fixture,
        include_str!("../../desktop/tests/speaker/fixture_cli.rs"),
    )
    .unwrap();
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "-o"])
            .arg(&engine)
            .arg(fixture)
            .status()
            .unwrap()
            .success()
    );
    let model = root.join("model.gguf");
    fs::write(&model, b"GGUF").unwrap();
    Settings {
        engine: Some(engine),
        model: Some(model),
        keep_history: true,
        keep_audio: true,
        ..Settings::default()
    }
    .save(&root)
    .unwrap();
    {
        let s = Session::open(&root);
        s.until(|u| matches!(u, Update::Ready));
        s.tx.send(Request::Transcribe(id.into())).unwrap();
        s.expect_recognition(
            "legacy Notes transcript in Session results",
            |id| id == job,
            |event| {
                matches!(event, Update::SessionResults(rows) if rows.iter().any(|row| row.0 == job))
                    .then_some(())
            },
        );
        s.tx.send(Request::OpenQueued(job.clone())).unwrap();
        s.until(|u| matches!(u, Update::QueuedDetail { id, text, session_only: true, .. }
            if id == job && text.contains("Bonjour.")));
    }
    let delivered = fs::read_to_string(&notebook).unwrap();
    assert!(delivered.contains("Bonjour."));
    let s = Session::open(&root);
    s.until(|u| matches!(u, Update::Ready));
    s.tx.send(Request::DeliverNote(job.clone())).unwrap();
    s.until(|u| matches!(u, Update::Notice(msg) if msg.starts_with("Note delivered to ")));
    assert_eq!(fs::read_to_string(notebook).unwrap(), delivered);
    assert!(
        JobStore::open(&root)
            .unwrap()
            .result(&job)
            .unwrap()
            .is_none()
    );
    assert_eq!(fs::read(journal).unwrap(), original);
}

#[test]
fn retry_note_uses_start_snapshot_once_and_only_the_final_text() {
    use utterlane_desktop::notes::{self, Destination, NotesPreferences};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let notebook = root.join("chosen.md");
    fs::write(&notebook, "Before").unwrap();
    let id = "notes-100";
    let prefs = NotesPreferences::selected(
        Destination::Notebook(notebook.clone()),
        "## {date} {time}\n".into(),
        "\n--\n".into(),
    )
    .unwrap();
    notes::prepare(root, id, std::time::SystemTime::now(), &prefs).unwrap();
    let job = JobStore::open(root)
        .unwrap()
        .enqueue_take(
            id,
            &EngineSelection {
                executable: root.join("missing.exe"),
                model: root.join("missing.gguf"),
                language: None,
                resources: Default::default(),
            },
        )
        .unwrap();
    fs::write(
        root.join("transcription-jobs")
            .join(&job.id)
            .join("result.json"),
        r#"{"raw":"not corrected","corrected":"Final result","recovery_warning":null}"#,
    )
    .unwrap();
    for _ in 0..2 {
        let s = Session::open(root);
        s.until(|u| matches!(u, Update::Ready));
        s.tx.send(Request::DeliverNote(job.id.clone())).unwrap();
        s.until(|u| matches!(u,Update::Notice(message) if message.contains("Note delivered")));
    }
    let saved = fs::read_to_string(notebook).unwrap();
    assert!(saved.starts_with("Before\n--\n## "));
    assert_eq!(saved.matches("Final result").count(), 1);
    assert!(
        !saved.contains("{date}") && !saved.contains("{time}") && !saved.contains("not corrected")
    );
}

#[test]
fn unavailable_note_reopens_under_the_same_id_and_retries_without_history() {
    use utterlane_desktop::{notes::{self, Destination, NotesPreferences}, retention, transcription::JobResult};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let id = "notes-retry";
    let job = format!("take-{id}");
    let notebook = root.join("chosen.md");
    let moved = root.join("unavailable.md");
    fs::write(&notebook, b"Earlier\nUnrelated entry").unwrap();
    let prefs = NotesPreferences::selected(
        Destination::Notebook(notebook.clone()),
        "## Entry\n".into(),
        "\n---\n".into(),
    )
    .unwrap();
    notes::prepare(root, id, std::time::SystemTime::now(), &prefs).unwrap();
    let mut source = PcmSink::new(root, id).unwrap();
    source.accept(InputFormat { channels: 1, sample_rate: 16000 }, &[1, 2, 3]).unwrap();
    source.finish().unwrap();
    let journal = root.join(format!("capture-{id}.ulc"));
    let original = fs::read(&journal).unwrap();
    let policy = Settings { keep_history: false, keep_audio: false, ..Default::default() }.retention_policy();
    let store = JobStore::open(root).unwrap();
    store.enqueue_take_with_retention(id, &EngineSelection {
        executable: root.join("unused"), model: root.join("unused.gguf"), language: None, resources: Default::default(),
    }, policy).unwrap();
    retention::publish_result(root, &job, policy, crate::history::now(), &JobResult {
        raw: "Exact text".into(), corrected: "Exact text".into(), recovery_warning: None,
    }).unwrap();
    assert!(notes::delivery_state(root, id).unwrap().has_staged_entry);
    assert_eq!(fs::read(&notebook).unwrap(), b"Earlier\nUnrelated entry");
    fs::rename(&notebook, &moved).unwrap();
    assert!(notes::deliver_take(root, id, Some("Exact text")).is_err());
    let prepared = "## Entry\nExact text";
    let s = Session::with_clipboard(root, |text| {
        assert_eq!(text, "## Entry\nExact text");
        Ok(())
    });
    s.until(|u| matches!(u, Update::NotesResults(rows) if rows.iter().any(|row|
        row.id == job && row.state == notes::DeliveryState::Uncertain && row.can_retry)));
    s.until(|u| matches!(u, Update::Catalog { completed, queue } if completed.is_empty() && queue.iter().any(|row| row.0 == job)));
    s.tx.send(Request::OpenNote { id: job.clone(), request_id: 17 }).unwrap();
    s.until(|u| matches!(u, Update::NoteDetail { id, request_id: 17, entry: Ok(entry) }
        if id == job && entry == prepared));
    let export = root.join("prepared.md");
    s.tx.send(Request::ExportNote(job.clone(), export.clone())).unwrap();
    s.until(|u| matches!(u, Update::Notice(message) if message.starts_with("Prepared entry saved to ")));
    assert_eq!(fs::read_to_string(&export).unwrap(), prepared);
    fs::rename(&moved, &notebook).unwrap();
    s.tx.send(Request::DeliverNote(job.clone())).unwrap();
    s.until(|u| matches!(u, Update::NotesResults(rows) if rows.iter().any(|row|
        row.id == job && row.state == notes::DeliveryState::Pending && row.busy)));
    s.until(|u| matches!(u, Update::NotesResults(rows) if rows.iter().any(|row|
        row.id == job && row.state == notes::DeliveryState::Confirmed)));
    s.tx.send(Request::OpenNote { id: job.clone(), request_id: 18 }).unwrap();
    s.until(|u| matches!(u, Update::NoteDetail { id, request_id: 18, entry: Ok(entry) }
        if id == job && entry == prepared));
    s.tx.send(Request::CopyNote(job.clone())).unwrap();
    s.until(|u| matches!(u, Update::Notice(message) if message == "Prepared entry copied."));
    assert!(store.result(&job).unwrap().is_none());
    assert_eq!(fs::read(journal).unwrap(), original);
    assert_eq!(fs::read(&notebook).unwrap(), b"Earlier\nUnrelated entry\n---\n## Entry\nExact text");
}

#[test]
#[ignore = "requires local CrispASR, a compatible GGUF and the public 16 kHz mono JFK fixture"]
fn deferred_speech_becomes_one_corrected_note_after_relaunch() {
    use std::{env, path::PathBuf, time::Instant};
    use utterlane_desktop::notes::{self, Destination, NotesPreferences};
    let fixture = |name| PathBuf::from(env::var_os(name).expect(name));
    let wav = fs::read(fixture("UTTERLANE_TEST_JFK_WAV")).unwrap();
    let data = wav.windows(4).position(|b| b == b"data").unwrap();
    let size = u32::from_le_bytes(wav[data + 4..data + 8].try_into().unwrap()) as usize;
    let samples: Vec<_> = wav[data + 8..data + 8 + size]
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let id = "notes-interrupted";
    let job = format!("take-{id}");
    let notebook = root.join("selected.md");
    fs::write(&notebook, "Notebook").unwrap();
    let prefs = NotesPreferences::selected(
        Destination::Notebook(notebook.clone()),
        String::new(),
        "\n\n".into(),
    )
    .unwrap();
    notes::prepare(root, id, std::time::SystemTime::now(), &prefs).unwrap();
    Settings {
        engine: Some(fixture("UTTERLANE_TEST_CRISPASR")),
        model: Some(fixture("UTTERLANE_TEST_GGUF")),
        vocabulary: vec![("fellow Americans".into(), "FELLOW AMERICANS".into())],
        ..Settings::default()
    }
    .save(root)
    .unwrap();
    let mut sink = PcmSink::new(root, id).unwrap();
    sink.accept(
        InputFormat {
            channels: 1,
            sample_rate: 16_000,
        },
        &samples,
    )
    .unwrap();
    sink.commit_segment(0, 16_000, "Earlier caption").unwrap();
    drop(sink);
    let journal = root.join(format!("capture-{id}.ulc"));
    let original = fs::read(&journal).unwrap();
    {
        let s = Session::open(root);
        s.until(|u| matches!(u, Update::Recovery { id: shown, text, .. } if shown == id && text == "Earlier caption"));
        s.tx.send(Request::Defer(id.into())).unwrap();
        s.until(|u| matches!(u, Update::Recovery { deferred: 1, .. }));
    }
    {
        let s = Session::open(root);
        s.until(|u| matches!(u, Update::Ready));
        assert!(JobStore::open(root).unwrap().list().unwrap().is_empty());
        assert_eq!(fs::read_to_string(&notebook).unwrap(), "Notebook");
        s.tx.send(Request::Review).unwrap();
        s.until(|u| matches!(u, Update::Recovery { id: shown, can_transcribe: true, .. } if shown == id));
        s.tx.send(Request::Transcribe(id.into())).unwrap();
        // Inference legitimately emits no update for longer than the fixture's ordinary UI-event timeout.
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            match s
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("recovery did not finish")
            {
                Update::Notice(msg) if msg.starts_with("Note delivered to ") => break,
                Update::Notice(msg)
                    if msg.contains("not confirmed") || msg.contains("Source retained") =>
                {
                    panic!("{msg}")
                }
                _ => (),
            }
        }
    }
    let delivered = fs::read_to_string(&notebook).unwrap();
    assert!(
        delivered.contains("FELLOW AMERICANS") && !delivered.contains("Earlier caption"),
        "{delivered}"
    );
    let s = Session::open(root);
    s.until(|u| matches!(u, Update::Ready));
    s.tx.send(Request::DeliverNote(job)).unwrap();
    s.until(|u| matches!(u, Update::Notice(msg) if msg.starts_with("Note delivered to ")));
    assert_eq!(fs::read_to_string(&notebook).unwrap(), delivered);
    assert_eq!(fs::read(&journal).unwrap(), original);
    assert_eq!(JobStore::open(root).unwrap().list().unwrap().len(), 1);
}

#[test]
fn completed_job_content_and_saved_preferences_survive_a_new_controller() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = JobStore::open(root).unwrap();
    let job = store
        .enqueue_take(
            "retained",
            &EngineSelection {
                executable: root.join("engine"),
                model: root.join("model"),
                language: None,
                resources: Default::default(),
            },
        )
        .unwrap();
    // Seed a published result using its durable format; opening a library must not require the engine, original take or a microphone.
    fs::write(
        root.join("transcription-jobs")
            .join(&job.id)
            .join("result.json"),
        r#"{"raw":"raw spelling","corrected":"Correct spelling","recovery_warning":null}"#,
    )
    .unwrap();
    {
        let s = Session::open(root);
        s.until(|event| matches!(event, Update::Guide));
        s.tx.send(Request::Onboard).unwrap();
        s.tx.send(Request::Vocabulary("raw".into(), "Correct".into()))
            .unwrap();
        s.until(|event| matches!(event, Update::ClearDraft(_, _)));
        for (submission, expected, replacement) in [(1, "Stale", "Wrong"), (2, "Correct", "Future")] {
            s.tx.send(Request::SaveCorrection {
                submission,
                original: Some(("raw".into(), expected.into())),
                heard: "raw".into(),
                written: replacement.into(),
            }).unwrap();
            s.until(|event| matches!(event, Update::CorrectionSaved { submission: id, applied }
                if id == submission && applied == (submission == 2)));
            let saved = if submission == 1 { "Correct" } else { "Future" };
            assert_eq!(Settings::load(root).unwrap().vocabulary, vec![("raw".into(), saved.into())]);
        }
    }
    assert!(Settings::load(root).unwrap().onboarding_complete);
    {
        let s = Session::open(root);
        s.until(|event|matches!(event,Update::Catalog{completed,..} if completed.iter().any(|row|row.0==job.id)));
        s.until(|event| match event {
            Update::Guide => panic!("completed onboarding was shown again"),
            Update::Ready => true,
            _ => false,
        });
        s.tx.send(Request::Open(job.id.clone())).unwrap();
        s.until(|event|matches!(event,Update::Detail{id,text,..} if id==job.id && text=="Correct spelling"));
    }
    assert_eq!(
        Settings::load(root).unwrap().vocabulary,
        vec![("raw".into(), "Future".into())]
    );
}

#[test]
fn correction_replacement_can_retry_after_a_failed_settings_write() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let initial = Settings {
        vocabulary: vec![("old words".into(), "Original".into()), ("another".into(), "Kept".into())],
        ..Default::default()
    };
    initial.save(root).unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));

    // Let the real atomic write fail at publication, without relying on process permissions.
    let settings = root.join("settings.json");
    let backup = root.join("original-settings-fixture.json");
    let original = fs::read(&settings).unwrap();
    fs::rename(&settings, &backup).unwrap();
    fs::create_dir(&settings).unwrap();
    let replace = |submission| Request::SaveCorrection {
        submission,
        original: Some(("old words".into(), "Original".into())),
        heard: "new words".into(),
        written: "Replacement".into(),
    };
    session.tx.send(replace(1)).unwrap();
    session.until(|event| matches!(event, Update::CorrectionSaved { submission: 1, applied: false }));
    assert_eq!(fs::read(&backup).unwrap(), original);

    fs::remove_dir(&settings).unwrap();
    fs::rename(backup, &settings).unwrap();
    session.tx.send(replace(2)).unwrap();
    session.until(|event| matches!(event, Update::CorrectionSaved { submission: 2, applied: true }));
    assert_eq!(
        Settings::load(root).unwrap().vocabulary,
        vec![("new words".into(), "Replacement".into()), ("another".into(), "Kept".into())],
    );
}

#[test]
fn idle_controller_expires_pending_import_text_without_another_request() {
    use crate::history;
    use std::time::Instant;
    use utterlane_desktop::{retention::RetentionWindow, transcription::{JobStatus, write_pending_import_fixture}};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let original = include_bytes!("../../desktop/tests/fixtures/jfk-inaugural-1961-ask-what.wav");
    let source = root.join("source.wav");
    fs::write(&source, original).unwrap();
    let settings = Settings {
        keep_history: true,
        text_retention: RetentionWindow::OneHour,
        ..Default::default()
    };
    settings.save(root).unwrap();
    let jobs = JobStore::open(root).unwrap();
    let selection = EngineSelection {
        executable: root.join("missing-engine"),
        model: root.join("missing-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = jobs.enqueue_file_with_retention(&source, &selection, settings.retention_policy()).unwrap();
    let expiry = history::now() + 4;
    let checkpoint = write_pending_import_fixture(root, &job.id, expiry - 3600).unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    assert!(checkpoint.exists(), "the controller must start while the saved prefix is still eligible");
    let deadline = Instant::now() + Duration::from_secs(8);
    while checkpoint.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!checkpoint.exists(), "idle controller did not wake for import expiry");
    assert!(history::now() >= expiry);
    assert_eq!(jobs.get(&job.id).unwrap().status, JobStatus::Pending);
    assert_eq!(fs::read(source).unwrap(), original);
}

#[test]
fn idle_import_expiry_survives_a_damaged_publication_receipt() {
    use crate::history;
    use std::time::Instant;
    use utterlane_desktop::{retention::RetentionWindow, transcription::write_pending_import_fixture};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let original = include_bytes!("../../desktop/tests/fixtures/jfk-inaugural-1961-ask-what.wav");
    let source = root.join("source.wav");
    fs::write(&source, original).unwrap();
    let settings = Settings { keep_history: true, text_retention: RetentionWindow::OneHour, ..Default::default() };
    settings.save(root).unwrap();
    let selection = EngineSelection {
        executable: root.join("missing-engine"),
        model: root.join("missing-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = JobStore::open(root).unwrap().enqueue_file_with_retention(&source, &selection, settings.retention_policy()).unwrap();
    let expiry = history::now() + 4;
    let checkpoint = write_pending_import_fixture(root, &job.id, expiry - 3600).unwrap();
    let receipt = checkpoint.parent().unwrap().join("retention-v1/receipt.json");
    fs::create_dir(receipt.parent().unwrap()).unwrap();
    fs::write(&receipt, b"{truncated").unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Notice(note) if note.contains("job receipts unavailable")));
    assert!(checkpoint.exists());
    let deadline = Instant::now() + Duration::from_secs(8);
    while checkpoint.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!checkpoint.exists(), "publication damage must not retain an expired pending prefix");
    assert!(history::now() >= expiry);
    assert_eq!(fs::read(source).unwrap(), original);
    assert_eq!(fs::read(receipt).unwrap(), b"{truncated");
}

#[test]
fn import_cancel_is_job_bound_and_retry_is_explicit_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (selection, _owner) = service::shutdown_tests::synthetic_selection(root);
    let settings = Settings { engine: Some(selection.executable.clone()), model: Some(selection.model.clone()), keep_history: true, ..Default::default() };
    settings.save(root).unwrap();
    let mut sink = PcmSink::new(root, "import-fixture").unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16000 }, &[123; 32]).unwrap();
    sink.finish().unwrap();
    let files = ["running.wav", "cancel-queued.wav", "sibling.wav"].map(|name| root.join(name));
    for path in &files {
        recording::export_wav(root, "import-fixture", path).unwrap();
    }
    let original = fs::read(&files[0]).unwrap();
    let store = JobStore::open(root).unwrap();
    let jobs = files.each_ref().map(|path| store.enqueue_file_with_retention(path, &selection, settings.retention_policy()).unwrap());
    let [running, queued, sibling] = jobs.each_ref().map(|job| job.id.as_str());

    let session = Session::open(root);
    session.until(|update| matches!(update, Update::Ready));
    session.tx.send(Request::RetryJob(running.into())).unwrap();
    let _witness = service::shutdown_tests::started_child(&selection.model, None).unwrap();
    for id in [queued, sibling] {
        session.tx.send(Request::RetryJob(id.into())).unwrap();
    }
    session.until(|update| matches!(update, Update::Catalog { queue, .. } if
        [queued, sibling].iter().all(|id| queue.iter().any(|row| row.0 == *id && row.2 == "Queued"))
    ));
    session.tx.send(Request::CancelImport(queued.into())).unwrap();
    session.until(|update| matches!(update, Update::Catalog { queue, .. } if
        queue.iter().any(|row| row.0 == queued && row.2.starts_with("Cancelled"))
        && queue.iter().any(|row| row.0 == running && row.2 == "Transcribing locally")
    ));
    fs::write(selection.model.with_extension("allow"), []).unwrap();
    session.tx.send(Request::CancelImport(running.into())).unwrap();
    session.until(|update| matches!(update, Update::Catalog { completed, queue } if
        completed.iter().any(|row| row.0 == sibling)
        && [queued, running].iter().all(|id| queue.iter().any(|row| row.0 == *id && row.2.starts_with("Cancelled")))
    ));
    session.tx.send(Request::CancelImport(sibling.into())).unwrap();
    assert_eq!(store.result(sibling).unwrap().unwrap().corrected, "synthetic recovery");
    for id in [queued, running] {
        assert!(store.result(id).unwrap().is_none());
    }
    drop(session);

    let reopened = Session::open(root);
    reopened.until(|update| matches!(update, Update::Ready));
    assert_eq!(store.result(sibling).unwrap().unwrap().corrected, "synthetic recovery");
    reopened.tx.send(Request::Import(vec![files[1].clone(), files[1].clone()])).unwrap();
    reopened.until(|update| matches!(update, Update::SkippedImports(reasons) if reasons.len() == 1 && reasons[0].contains("Retry")));
    assert_eq!(store.list().unwrap().len(), 3);
    assert!(store.get(queued).unwrap().import_cancelled);
    reopened.tx.send(Request::RetryJob(queued.into())).unwrap();
    reopened.until(|update| matches!(update, Update::Catalog { completed, .. } if completed.iter().any(|row| row.0 == queued)));
    assert!(store.get(running).unwrap().import_cancelled);
    assert_eq!(store.result(queued).unwrap().unwrap().corrected, "synthetic recovery");
    for path in files {
        assert_eq!(fs::read(path).unwrap(), original);
    }
}

#[test]
fn reimport_retries_pending_file_once_and_preserves_audio_after_engine_failure() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let wav = root.join("source.wav");
    let mut sink = PcmSink::new(root, "wav-source").unwrap();
    sink.accept(
        InputFormat {
            channels: 1,
            sample_rate: 16000,
        },
        &[7; 32],
    )
    .unwrap();
    sink.finish().unwrap();
    recording::export_wav(root, "wav-source", &wav).unwrap();
    let original = fs::read(&wav).unwrap();
    Settings {
        engine: Some(root.join("missing.exe")),
        model: Some(root.join("missing.gguf")),
        ..Settings::default()
    }
    .save(root)
    .unwrap();
    let s = Session::open(root);
    s.until(|event| matches!(event, Update::Ready));
    for _ in 0..2 {
        s.tx.send(Request::Import(vec![wav.clone()])).unwrap();
        s.until(|event|matches!(event,Update::Catalog{queue,..} if queue.iter().any(|row|row.2=="Transcribing locally")));
        s.until(|event|matches!(event,Update::Catalog{completed,queue} if completed.is_empty() && queue.len()==1 && queue[0].2.contains("Pending retry")));
    }
    let jobs = JobStore::open(root).unwrap();
    let old = jobs.list().unwrap().pop().unwrap();
    let moved = root.join("original.wav");
    fs::rename(&wav, &moved).unwrap();
    let mut replacement = original.clone();
    *replacement.last_mut().unwrap() ^= 1;
    fs::write(&wav, &replacement).unwrap();
    s.tx.send(Request::RetryJob(old.id.clone())).unwrap();
    s.until(|u| matches!(u, Update::Catalog { queue, .. } if queue.iter().any(|row| row.0 == old.id && row.2.contains("changed"))));
    s.tx.send(Request::Import(vec![wav.clone(), wav.clone()])).unwrap();
    s.until(|u| match u {
        Update::Catalog { queue, .. } if queue.iter().any(|row| row.2 == "Transcribing locally") => {
            assert_eq!(queue.len(), 2, "explicit selection must enqueue the replacement");
            assert!(queue.iter().any(|row| row.0 != old.id && row.2 == "Transcribing locally"));
            true
        }
        _ => false,
    });
    drop(s);
    assert_eq!(jobs.list().unwrap().len(), 2);
    assert_eq!(fs::read(moved).unwrap(), original);
    assert_eq!(fs::read(wav).unwrap(), replacement);
}

fn retained_take(root: &Path, take: &str, text: &str) -> String {
    let job = JobStore::open(root)
        .unwrap()
        .enqueue_take(
            take,
            &EngineSelection {
                executable: root.join("engine"),
                model: root.join("model"),
                language: None,
                resources: Default::default(),
            },
        )
        .unwrap();
    publish_fixture_result(root, &job.id, text);
    job.id
}

fn publish_fixture_result(root: &Path, id: &str, text: &str) {
    let receipt = root.join("transcription-jobs").join(id).join("result.json");
    fs::write(
        receipt,
        serde_json::to_vec(&serde_json::json!({
            "raw": "uncorrected fixture",
            "corrected": text,
            "recovery_warning": null
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn catalog_orders_distinct_modes_by_start_instead_of_job_name_or_completion() {
    let dir = tempfile::tempdir().unwrap();
    let newest = retained_take(dir.path(), "dictation-300", "new");
    let older = retained_take(dir.path(), "notes-20", "old");
    let session = Session::open(dir.path());
    session.until(|update| {
        if let Update::Catalog { completed, .. } = update {
            assert_eq!(
                completed.iter().map(|r| &r.0).collect::<Vec<_>>(),
                [&newest, &older]
            );
            true
        } else {
            false
        }
    });
}

#[test]
fn history_search_pages_full_corrected_text_without_touching_job_audio() {
    let dir = tempfile::tempdir().unwrap();
    let older = retained_take(dir.path(), "meeting-20", "before\r\nCase\r\nNeedle\n");
    let text = format!("{}\r\nCASE\t Needle\nlast line\n", "word ".repeat(100));
    let newer = retained_take(dir.path(), "dictation-300", &text);
    retained_take(dir.path(), "notes-350", "unrelated");
    let session = Session::open(dir.path());
    session.until(|update| matches!(update, Update::Ready));
    // JobStore::scan performs abandoned-export cleanup. A search must never call it.
    let audio = dir
        .path()
        .join("transcription-jobs")
        .join(&older)
        .join("working.wav");
    fs::write(&audio, b"audio owned by a worker").unwrap();
    for (offset, expected) in [newer.clone(), older].into_iter().enumerate() {
        session
            .tx
            .send(Request::SearchHistory {
                request_id: offset as u64,
                query: "case needle".into(),
                offset,
                limit: 1,
                imports_only: false,
            })
            .unwrap();
        session.until(|update| {
            if let Update::HistoryPage {
                request_id,
                rows,
                has_more,
                unavailable,
            } = update
            {
                assert_eq!(request_id, offset as u64);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].0, expected);
                assert!(!rows[0].2.contains(['\r', '\n']));
                assert_eq!(has_more, offset == 0);
                assert_eq!(unavailable, 0);
                true
            } else {
                false
            }
        });
    }
    session.tx.send(Request::Open(newer)).unwrap();
    session.until(|update| matches!(update, Update::Detail {text: full, ..} if full == text));
    assert_eq!(fs::read(audio).unwrap(), b"audio owned by a worker");
}

#[test]
fn statistics_counts_only_completed_personal_writing_and_pairs_time_with_its_words() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut sink = PcmSink::new(root, "notes-20").unwrap();
    sink.accept(
        InputFormat {
            channels: 1,
            sample_rate: 16000,
        },
        &[1; 8000],
    )
    .unwrap();
    sink.finish().unwrap();
    retained_take(root, "notes-20", "three\nreal words");
    retained_take(root, "agentic-10", "one   more");
    retained_take(root, "lecture-40", "not personal writing");
    retained_take(root, "meeting-60", "not personal writing either");
    let input = root.join("dictation-source.wav");
    recording::export_wav(root, "notes-20", &input).unwrap();
    let import = JobStore::open(root)
        .unwrap()
        .enqueue_file(
            &input,
            &EngineSelection {
                executable: root.join("engine"),
                model: root.join("model"),
                language: None,
                resources: Default::default(),
            },
        )
        .unwrap();
    publish_fixture_result(root, &import.id, "exclude imported file");
    let session = Session::open(root);
    session.until(|update| matches!(update, Update::Ready));
    session.tx.send(Request::Statistics).unwrap();
    session.until(|update| {
        if let Update::Statistics(stats) = update {
            assert_eq!((stats.live_takes, stats.imports), (4, 1));
            assert_eq!((stats.writing_takes, stats.writing_words), (2, 5));
            assert_eq!(stats.timed_words, 3);
            assert_eq!(stats.recorded_seconds, 0.5);
            true
        } else {
            false
        }
    });
    session
        .tx
        .send(Request::SearchHistory {
            request_id: 8,
            query: "exclude".into(),
            offset: 0,
            limit: 10,
            imports_only: true,
        })
        .unwrap();
    session.until(|update| matches!(update, Update::HistoryPage {rows, ..} if rows.len() == 1 && rows[0].0 == import.id && rows[0].1 == "dictation-source.wav"));
}

#[test]
fn history_filters_durable_sources_before_paging_and_preserves_legacy_results() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for id in ["dictation-91", "notes-82", "meeting-73", "lecture-64", "agentic-55", "notes-unclassified", "meeting-103"] {
        retained_take(root, id, if id == "meeting-103" { "different words" } else { "needle" });
    }
    let mut sink = PcmSink::new(root, "fixture-1").unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16000 }, &[1; 8]).unwrap();
    sink.finish().unwrap();
    let input = root.join("meeting-source.wav");
    recording::export_wav(root, "fixture-1", &input).unwrap();
    let import = JobStore::open(root).unwrap().enqueue_file(
        &input,
        &EngineSelection { executable: root.join("engine"), model: root.join("model"), language: None, resources: Default::default() },
    ).unwrap();
    publish_fixture_result(root, &import.id, "needle");
    let session = Session::open(root);
    session.until(|update| matches!(update, Update::Ready));
    let mut request_id = 0;
    let mut page = |filter, offset, limit| {
        request_id += 1;
        session.tx.send(Request::SearchLibrary {
            request_id, query: "needle".into(), offset, limit, filter,
        }).unwrap();
        let mut answer = None;
        session.until(|update| match update {
            Update::HistoryPage { request_id: id, rows, has_more, unavailable } if id == request_id => {
                assert_eq!(unavailable, 0);
                answer = Some((rows.into_iter().map(|row| row.0).collect::<Vec<_>>(), has_more));
                true
            }
            _ => false,
        });
        answer.unwrap()
    };
    for (filter, expected) in [
        (HistoryFilter::Dictation, "take-dictation-91"),
        (HistoryFilter::Notes, "take-notes-82"),
        (HistoryFilter::Meeting, "take-meeting-73"),
        (HistoryFilter::Lecture, "take-lecture-64"),
        (HistoryFilter::Agentic, "take-agentic-55"),
        (HistoryFilter::Imports, import.id.as_str()),
    ] {
        assert_eq!(page(filter, 0, 1), (vec![expected.to_owned()], false));
    }
    let (mut first, more) = page(HistoryFilter::All, 0, 2);
    assert!(more);
    assert_eq!(page(HistoryFilter::Meeting, 2, 2), (vec![], false));
    let (older, more) = page(HistoryFilter::All, 2, 10);
    assert!(!more);
    first.extend(older);
    first.sort();
    let mut expected = ["take-dictation-91", "take-notes-82", "take-meeting-73", "take-lecture-64", "take-agentic-55", "take-notes-unclassified", &import.id];
    expected.sort();
    assert_eq!(first.iter().map(String::as_str).collect::<Vec<_>>(), expected);
}

#[test]
fn picker_returns_only_its_requested_original_or_an_id_bound_error() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COPIES: AtomicUsize = AtomicUsize::new(0);
    let dir = tempfile::tempdir().unwrap();
    let id = retained_take(dir.path(), "dictation-200", "  line one\r\nline two\n");
    let session = Session::with_clipboard(dir.path(), |text| {
        assert_eq!(text, "  line one\r\nline two\n");
        COPIES.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    session.until(|update| matches!(update, Update::Ready));
    for (ticket, selected) in [(40, id.as_str()), (41, "../escape")] {
        session
            .tx
            .send(Request::PickTranscript {
                request_id: ticket,
                id: selected.into(),
            })
            .unwrap();
        session.until(|update| match update {
            Update::PickedTranscript {
                request_id,
                id,
                result,
            } => {
                assert_eq!((request_id, id.as_str()), (ticket, selected));
                if ticket == 40 {
                    assert_eq!(result.unwrap(), "  line one\r\nline two\n");
                } else {
                    assert!(result.is_err());
                }
                true
            }
            Update::HomeFinal { .. } | Update::Detail { .. } => {
                panic!("picker lookup reached a different destination")
            }
            _ => false,
        });
    }
    assert_eq!(COPIES.load(Ordering::Relaxed), 0);
    session.tx.send(Request::Copy(id)).unwrap();
    session.until(|update| matches!(update,Update::Notice(msg) if msg.contains("copied")));
    assert_eq!(COPIES.load(Ordering::Relaxed), 1);
}

#[test]
fn expired_managed_job_stays_completed_but_cannot_reappear_as_a_legacy_result() {
    use utterlane_desktop::{retention, transcription::JobResult};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = JobStore::open(root).unwrap();
    let policy = Settings::default().retention_policy();
    let job = store
        .enqueue_take_with_retention(
            "dictation-52",
            &EngineSelection {
                executable: root.join("engine"),
                model: root.join("model"),
                language: None,
                resources: Default::default(),
            },
            policy,
        )
        .unwrap();
    let result = JobResult {
        raw: "private".into(),
        corrected: "private".into(),
        recovery_warning: None,
    };
    retention::publish_result(root, &job.id, policy, 1, &result).unwrap();
    let denied = store.recover_for_session(&job.id, &utterlane_desktop::vocabulary::Vocabulary::new(&[]).unwrap(), &job.selection).unwrap_err();
    assert!(denied.to_string().contains("explicit text-off receipt"));
    publish_fixture_result(root, &job.id, "not an eligible legacy result");
    let session = Session::open(root);
    session.until(|update| match update {
        Update::Catalog { completed, queue } => {
            assert!(completed.is_empty());
            assert!(
                queue
                    .iter()
                    .any(|row| row.0 == job.id && row.2.contains("Completed"))
            );
            true
        }
        _ => false,
    });
    session
        .tx
        .send(Request::SearchHistory {
            request_id: 99,
            query: String::new(),
            offset: 0,
            limit: 1,
            imports_only: false,
        })
        .unwrap();
    session.until(
        |update| matches!(update,Update::HistoryPage{rows,unavailable:0,..} if rows.is_empty()),
    );
    session
        .tx
        .send(Request::PickTranscript {
            request_id: 101,
            id: job.id,
        })
        .unwrap();
    session.until(|update| {
        matches!(
            update,
            Update::PickedTranscript {
                request_id: 101,
                result: Err(_),
                ..
            }
        )
    });
}

#[test]
fn quit_drains_accepted_track_exports_behind_a_blocked_history_read() {
    use std::{io::Write, sync::Mutex};
    use utterlane_desktop::{retention, transcription::JobResult};

    static GATE: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> = Mutex::new(None);
    const AUDIO: &[u8] = b"fixture track\0\xfe\xff";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let policy = Settings {
        keep_history: true,
        keep_audio: true,
        ..Default::default()
    }
    .retention_policy();
    let id = JobStore::open(root)
        .unwrap()
        .enqueue_take_with_retention(
            "meeting-16",
            &EngineSelection {
                executable: root.join("unused"),
                model: root.join("unused.gguf"),
                language: None,
                resources: Default::default(),
            },
            policy,
        )
        .unwrap()
        .id;
    let now = crate::history::now();
    retention::publish_result(
        root,
        &id,
        policy,
        now,
        &JobResult {
            raw: "block this read".into(),
            corrected: "block this read".into(),
            recovery_warning: None,
        },
    )
    .unwrap();
    retention::archive_live_track(root, &id, 0, now, |out| out.write_all(AUDIO)).unwrap();
    let occupied = root.join("existing.wav");
    let fresh = root.join("fresh.wav");
    fs::write(&occupied, b"existing contents").unwrap();

    let session = Session::with_clipboard(root, |_| {
        let (started, release) = GATE
            .lock()
            .unwrap()
            .take()
            .expect("unexpected clipboard replay");
        started.send(()).unwrap();
        release.recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(())
    });
    let (started, blocked) = mpsc::channel();
    let (unblock, release) = mpsc::channel();
    *GATE.lock().unwrap() = Some((started, release));
    session.until(|u| matches!(u, Update::Ready));
    session.tx.send(Request::Copy(id.clone())).unwrap();
    blocked.recv_timeout(Duration::from_secs(5)).unwrap();
    session
        .tx
        .send(Request::SearchHistory {
            request_id: 8,
            query: String::new(),
            offset: 0,
            limit: 1,
            imports_only: false,
        })
        .unwrap();
    session.tx.send(Request::CancelSearch(8)).unwrap();
    session.tx.send(Request::Copy(id.clone())).unwrap();
    for destination in [&occupied, &fresh] {
        session
            .tx
            .send(Request::ExportTrack {
                id: id.clone(),
                track: 0,
                destination: destination.clone(),
            })
            .unwrap();
    }
    session.tx.send(Request::Quit).unwrap();
    session.until(|u| matches!(u, Update::Notice(msg) if msg.starts_with("Closing")));
    unblock.send(()).unwrap();
    let mut successes = 0;
    let mut failures = 0;
    session.until(|u| match u {
        Update::TrackExportError(msg) => {
            assert!(msg.contains("existing.wav"), "{msg}");
            failures += 1;
            false
        }
        Update::Notice(msg) if msg.contains("exported") => {
            successes += 1;
            false
        }
        Update::HistoryPage { .. } => panic!("cancelled history search answered"),
        Update::Quit => true,
        _ => false,
    });
    assert_eq!(fs::read(&fresh).unwrap(), AUDIO);
    assert_eq!(fs::read(&occupied).unwrap(), b"existing contents");
    assert_eq!((successes, failures), (1, 1));
}

fn interrupted_export_fixture(root: &Path) {
    let mut sink = PcmSink::new(root, "interrupted").unwrap();
    sink.accept(InputFormat { sample_rate: 16000, channels: 1 }, &[7, -2, 321]).unwrap();
}

fn pause_archive_worker(session: &Session) -> mpsc::Sender<()> {
    let (entered, ready) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    session.tx.send(Request::FixtureArchiveGate(entered, release)).unwrap();
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    resume
}

#[test]
fn recovery_export_does_not_require_a_transcription_job_store() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    interrupted_export_fixture(root);
    fs::write(root.join("transcription-jobs"), b"unavailable").unwrap();
    let session = Session::open(root);
    session.until(|u| matches!(u, Update::Ready));
    let dest = root.join("saved.wav");
    session.tx.send(Request::ExportAudio("interrupted".into(), dest.clone())).unwrap();
    drop(session); // Accepted exports drain on Quit.
    assert_eq!(&fs::read(dest).expect("recovery must work without History")[44..], &[7, 0, 254, 255, 65, 1]);
}

#[test]
fn recovery_export_cannot_be_overtaken_by_discard() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    interrupted_export_fixture(root);
    let session = Session::open(root);
    session.until(|u| matches!(u, Update::Ready));
    let resume = pause_archive_worker(&session);
    let dest = root.join("saved.wav");
    session.tx.send(Request::ExportAudio("interrupted".into(), dest.clone())).unwrap();
    session.tx.send(Request::Discard("interrupted".into())).unwrap();
    session.until(|u| matches!(u, Update::Notice(msg) if msg.contains("busy")));
    assert!(!dest.exists());
    assert!(root.join("capture-interrupted.ulc").is_file());
    session.tx.send(Request::Quit).unwrap();
    session.until(|u| matches!(u, Update::Notice(msg) if msg.starts_with("Closing")));
    drop(resume);
    drop(session);
    assert_eq!(&fs::read(dest).unwrap()[44..], &[7, 0, 254, 255, 65, 1]);
}

fn complete_synthetic_release(root: &Path, take: &str) {
    use utterlane_desktop::recording::tracks::release;
    let key = release::pending(root)
        .unwrap()
        .into_iter()
        .find(|key| key.take_id() == take)
        .unwrap();
    release::confirm(root, &key, release::Confirmation::TextDelivered).unwrap();
    assert!(matches!(
        release::resume(root, &key).unwrap(),
        release::Progress::Released
    ));
}

fn sealed_export_fixture(root: &Path, take: &str, keep_history: bool) -> (String, utterlane_desktop::transcription::JobResult) {
    use utterlane_desktop::{recording::tracks::release, retention, transcription::JobResult};
    let policy = Settings { keep_history, keep_audio: false, ..Default::default() }
        .retention_policy();
    release::synthetic_stopped_take(root, take, policy);
    let store = JobStore::open(root).unwrap();
    let selection = EngineSelection {
        executable: root.join("unused"),
        model: root.join("unused.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = store.enqueue_take_with_retention(take, &selection, policy).unwrap();
    let result = JobResult { raw: "test".into(), corrected: "test".into(), recovery_warning: None };
    retention::publish_result(root, &job.id, policy, crate::history::now(), &result).unwrap();
    (job.id, result)
}

#[test]
fn recovery_export_precedes_newly_eligible_group_release_on_quit() {
    use utterlane_desktop::recording::tracks::release;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let take = "dictation-v2-101";
    let (job, result) = sealed_export_fixture(root, take, true);
    let session = Session::open(root);
    session.until(|u| matches!(u, Update::Ready));
    session.until(|u| matches!(u, Update::Recovery { id, busy: false, .. } if id == take));

    // Present the completed text after export is accepted. This independently authorizes real group release under the take's no-retained-audio policy.
    let resume = pause_archive_worker(&session);
    let dest = root.join("explicit.wav");
    session.tx.send(Request::ExportAudio(take.into(), dest.clone())).unwrap();
    session.until(|u| matches!(u, Update::Recovery { id, busy: true, .. } if id == take));
    session.tx.send(Request::FixtureQueueDestination(job.clone())).unwrap();
    session.tx.send(Request::FixtureCompleted(job, result)).unwrap();
    session.tx.send(Request::Quit).unwrap();
    session.until(|u| matches!(u, Update::Notice(msg) if msg.starts_with("Closing")));
    assert!(!dest.exists());
    drop(resume);
    drop(session);
    assert_eq!(&fs::read(dest).unwrap()[44..], &[12, 0, 3, 0, 4, 0]);
    assert!(!root.join(format!("capture-{take}.ulc")).exists());
    assert!(release::pending(root).unwrap().is_empty());
}

#[test]
fn failed_export_survives_eligible_release_quit_and_relaunch_until_retry_or_discard() {
    use utterlane_desktop::retention;
    for (discard, keep_history) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let take = "dictation-v2-101";
        let neighbor = "dictation-v2-102";
        let journal = root.join(format!("capture-{take}.ulc"));
        let (job, result) = sealed_export_fixture(root, take, keep_history);
        let (other, other_result) = sealed_export_fixture(root, neighbor, keep_history);
        let occupied = root.join("occupied.wav");
        fs::write(&occupied, b"keep").unwrap();
        let session = Session::open(root);
        session.until(|u| matches!(u, Update::Ready));
        session.until(|u| matches!(u, Update::Recovery { id, busy: false, .. } if id == take));
        let resume = pause_archive_worker(&session);
        session.tx.send(Request::ExportAudio(take.into(), occupied.clone())).unwrap();
        session.until(|u| matches!(u, Update::Recovery { id, busy: true, .. } if id == take));
        let duplicate = root.join("duplicate.wav");
        session.tx.send(Request::ExportAudio(take.into(), duplicate.clone())).unwrap();
        session.until(|u| matches!(u, Update::Notice(msg) if msg.contains("busy")));
        for (id, words) in [(job.clone(), result), (other, other_result)] {
            session.tx.send(Request::FixtureQueueDestination(id.clone())).unwrap();
            session.tx.send(Request::FixtureCompleted(id, words)).unwrap();
        }
        session.tx.send(Request::Quit).unwrap();
        session.until(|u| matches!(u, Update::Notice(msg) if msg.starts_with("Closing")));
        drop(resume);
        session.until(|u| matches!(u, Update::Recovery { id, export_outcome: Some(Err(msg)), .. }
            if id == take && msg.contains("occupied.wav")));
        drop(session);
        assert!(journal.is_file(), "a failed explicit save lost the only audio to group release");
        assert!(!root.join(format!("capture-{neighbor}.ulc")).exists());
        assert!(!duplicate.exists());
        assert_eq!(fs::read(&occupied).unwrap(), b"keep");
        let session = Session::open(root);
        session.until(|u| matches!(u, Update::Ready));
        session.until(|u| matches!(u, Update::Recovery { id, busy: false, .. } if id == take));
        assert_eq!(recording::inspect(root, take).unwrap().summary.unwrap().frames, 3);
        let assets = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
        assert_eq!(assets.has_text, keep_history);
        assert!(assets.audio_tracks.is_empty());
        session.tx.send(Request::ExportAudio(take.into(), occupied.clone())).unwrap();
        session.until(|u| matches!(u, Update::Recovery { id, export_outcome: Some(Err(msg)), .. }
            if id == take && msg.contains("occupied.wav")));
        let dest = root.join("retry.wav");
        let request = if discard { Request::Discard(take.into()) }
            else { Request::ExportAudio(take.into(), dest.clone()) };
        session.tx.send(request).unwrap();
        drop(session);
        assert!(!journal.exists(), "retry or explicit discard must end temporary recovery");
        if !discard { assert_eq!(&fs::read(dest).unwrap()[44..], &[12, 0, 3, 0, 4, 0]); }
        assert!(retention::open_audio(root, &job, 0, crate::history::now()).unwrap().is_none());
    }
}

#[test]
fn export_requested_after_release_is_queued_is_not_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let take = "dictation-v2-101";
    let (job, result) = sealed_export_fixture(root, take, false);
    let session = Session::open(root);
    session.until(|u| matches!(u, Update::Ready));
    session.until(|u| matches!(u, Update::Recovery { id, busy: false, .. } if id == take));
    let resume = pause_archive_worker(&session);
    session.tx.send(Request::FixtureQueueDestination(job.clone())).unwrap();
    session.tx.send(Request::FixtureCompleted(job, result)).unwrap();
    let dest = root.join("late.wav");
    session.tx.send(Request::ExportAudio(take.into(), dest.clone())).unwrap();
    session.until(|u| matches!(u, Update::Notice(msg) if msg.contains("busy")));
    drop(resume);
    drop(session);
    assert!(!dest.exists());
    assert!(!root.join(format!("capture-{take}.ulc")).exists());
}

#[test]
fn recovery_projects_only_confirmed_track_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (id, rate, samples) in [
        ("meeting", 4, &[4, 5, 6, 7][..]),
        ("aux-1-meeting", 8, &[10, 11][..]),
    ] {
        let mut sink = PcmSink::new(root, id).unwrap();
        sink.accept(InputFormat { channels: 1, sample_rate: rate }, samples).unwrap();
        if id == "meeting" {
            sink.finish().unwrap();
        }
    }
    let group = root.join("trackset-meeting");
    fs::create_dir(&group).unwrap();
    fs::write(group.join("routes.json"), br#"{"version":2,"take_id":"meeting","started_unix_ms":1767225600000,"language":null,"tracks":[{"journal_id":"meeting","source":{"Input":"Selected mic"}},{"journal_id":"aux-1-meeting","source":{"Playback":"Selected speakers"}}]}"#).unwrap();
    fs::write(group.join("timing-1.jsonl"), concat!(
        r#"{"FirstBlock":{"callback_us":12000,"frames":1,"sample_rate":8,"channels":1,"endpoint":"Recorded speakers"}}"#, "\n",
        r#"{"DeliveryGap":{"after_frames":1,"previous_callback_us":12000,"callback_us":512000}}"#, "\n",
        r#"{"DeliveryGap":{"after_frames":99,"previous_callback_us":512000,"callback_us":2012000}}"#, "\n",
    )).unwrap();
    fs::write(group.join("timing-0.jsonl"), concat!(
        r#"{"FirstBlock":{"callback_us":12000,"frames":4,"sample_rate":4,"channels":1,"endpoint":"Recorded mic"}}"#, "\n",
    )).unwrap();

    let session = Session::open(root);
    session.until(|event| match event {
        Update::Recovery { id, info, .. } if id == "aux-1-meeting" => {
            assert!(info.contains("Recorded speakers"), "{info}");
            assert!(info.contains("2026-01-01 00:00:00 UTC"), "{info}");
            assert!(info.contains("0:00.250") && info.contains("2 frames at 8 Hz"), "{info}");
            assert!(info.contains("1 observed delivery gap"), "{info}");
            assert!(info.contains("0:00.125"), "{info}");
            true
        }
        _ => false,
    });
    session.tx.send(Request::Defer("aux-1-meeting".into())).unwrap();
    session.until(|event| match event {
        Update::Recovery { id, info, .. } if id == "meeting" => {
            assert!(info.contains("Recorded mic") && !info.contains("Recorded speakers"), "{info}");
            assert!(info.contains("0:01.000") && info.contains("4 frames at 4 Hz"), "{info}");
            assert!(info.contains("Gaps unknown"), "{info}");
            true
        }
        _ => false,
    });
}

#[test]
fn recovery_projects_empty_damaged_and_legacy_journals_separately() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Independent v1 journal fixture: 8 kHz mono header, then one signed PCM frame for the legacy take.
    let header = b"ULCS16L1\x40\x1f\0\0\x01\0\x26\x38\x4a\xad";
    let frame = b"\x01\x02\0\0\0\xff\xff\x3e\x67\xf5\xc8";
    fs::write(root.join("capture-a-empty.ulc"), header).unwrap();
    fs::write(root.join("capture-b-damaged.ulc"), b"broken header").unwrap();
    fs::write(root.join("capture-c-legacy.ulc"), [header.as_slice(), frame].concat()).unwrap();

    let session = Session::open(root);
    for (id, title, description, export) in [
        ("a-empty", "Empty take", "No audio was committed", false),
        ("b-damaged", "Damaged take", "Audio duration and journal text could not be verified", false),
        ("c-legacy", "Interrupted take", "1 frame at 8000 Hz", true),
    ] {
        session.until(|event| match event {
            Update::Recovery { id: current, title: label, info, text, can_export, .. } if current == id => {
                assert!(label.starts_with(title));
                assert!(info.contains("Source unknown") && info.contains("Start time unknown") && info.contains("Gaps unknown"));
                assert!(info.contains(description), "{info}");
                assert_eq!(can_export, export);
                assert!(text.is_empty());
                true
            }
            _ => false,
        });
        session.tx.send(Request::Defer(id.into())).unwrap();
    }
}

#[test]
fn recovery_keeps_committed_journal_text_reviewable_when_no_audio_survives() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = root.join("capture-words-only.ulc");
    {
        let mut sink = PcmSink::new(root, "words-only").unwrap();
        sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &[17, 18]).unwrap();
        sink.commit_segment(0, 2, "First\nSecond").unwrap();
    }
    let original = fs::read(&source).unwrap();
    fs::OpenOptions::new().write(true).open(root.join("capture-words-only.parts/part-0.wav")).unwrap()
        .set_len(44).unwrap();
    let session = Session::open(root);
    session.until(|event| match event {
        Update::Recovery { id, text, can_export, can_transcribe, .. } if id == "words-only" => {
            assert_eq!(text, "First\nSecond");
            assert!(!can_export && !can_transcribe);
            true
        }
        _ => false,
    });
    let target = root.join("empty.wav");
    session.tx.send(Request::ExportAudio("words-only".into(), target.clone())).unwrap();
    session.until(|event| matches!(event, Update::Notice(text) if text.contains("no verified audio")));
    session.tx.send(Request::Transcribe("words-only".into())).unwrap();
    session.until(|event| matches!(event, Update::Notice(text) if text.contains("no verified audio to transcribe")));
    assert!(!target.exists());
    assert_eq!(fs::read(source).unwrap(), original);
    assert!(JobStore::open(root).unwrap().list().unwrap().is_empty());
}

#[test]
fn recovery_export_reconfirms_the_selected_prefix_before_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut sink = PcmSink::new(root, "changes").unwrap();
    for samples in [[3; 60], [7; 60]] {
        sink.accept(InputFormat { channels: 1, sample_rate: 1 }, &samples).unwrap();
    }
    drop(sink);
    let session = Session::open(root);
    session.until(|e| matches!(e, Update::Recovery { id, info, can_export: true, busy: false, .. }
        if id == "changes" && info.contains("120 frames")));
    let resume = pause_archive_worker(&session);
    let target = root.join("out.wav");
    session.tx.send(Request::ExportAudio("changes".into(), target.clone())).unwrap();
    session.until(|e| matches!(e, Update::Recovery { id, busy: true, .. } if id == "changes"));
    fs::OpenOptions::new().write(true).open(root.join("capture-changes.parts/part-1.wav")).unwrap()
        .set_len(44).unwrap();
    drop(resume);
    session.until(|e| match e {
        Update::Recovery { id, busy: false, export_outcome: Some(result), info, .. } if id == "changes" => {
            assert!(result.is_err(), "a shorter prefix was saved without confirmation");
            assert!(info.contains("60 frames at 1 Hz"), "{info}");
            true
        }
        _ => false,
    });
    assert!(!target.exists());
    session.tx.send(Request::ExportAudio("changes".into(), target.clone())).unwrap();
    session.until(|e| matches!(e, Update::Recovery { id, busy: false, export_outcome: Some(Ok(_)), .. } if id == "changes"));
    assert_eq!(&fs::read(target).unwrap()[44..], &[3, 0].repeat(60));
}

#[test]
fn old_recovery_export_failure_does_not_replace_the_new_notice() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    interrupted_export_fixture(root);
    PcmSink::new(root, "later").unwrap().accept(
        InputFormat { channels: 1, sample_rate: 16_000 }, &[99],
    ).unwrap();
    fs::write(root.join("deferred-takes.json"), br#"["later"]"#).unwrap();
    let occupied = root.join("occupied.wav");
    fs::write(&occupied, b"do not replace").unwrap();
    let session = Session::open(root);
    session.until(|e| matches!(e, Update::Recovery { id, can_export: true, busy: false, .. } if id == "interrupted"));
    let resume = pause_archive_worker(&session);
    session.tx.send(Request::ExportAudio("interrupted".into(), occupied.clone())).unwrap();
    session.until(|e| matches!(e, Update::Recovery { id, busy: true, .. } if id == "interrupted"));
    let duplicate = root.join("duplicate.wav");
    session.tx.send(Request::ExportAudio("interrupted".into(), duplicate.clone())).unwrap();
    session.until(|e| matches!(e, Update::Notice(msg) if msg.contains("busy")));
    session.tx.send(Request::Review).unwrap();
    session.until(|event| match event {
        Update::Recovery { id, busy: true, can_export: false, .. } if id.is_empty() => true,
        Update::Recovery { id, .. } if id == "later" => panic!("the old Save action was never invalidated"),
        _ => false,
    });
    session.until(|e| matches!(e, Update::Recovery { id, busy: false, .. } if id == "later"));
    drop(resume);
    session.until(|e| match e {
        Update::Recovery { id, export_outcome, busy, .. } if !id.is_empty() => {
            assert_eq!(id, "later");
            assert!(!busy && export_outcome.is_none());
            true
        }
        Update::TrackExportError(msg) => panic!("late completion escaped its take: {msg}"),
        _ => false,
    });
    session.tx.send(Request::Defer("later".into())).unwrap();
    session.until(|e| matches!(e, Update::Recovery { id, can_export: true, busy: false, export_outcome: Some(Err(msg)), .. }
        if id == "interrupted" && msg.contains("occupied.wav")));
    assert_eq!(fs::read(occupied).unwrap(), b"do not replace");
    assert!(!duplicate.exists());
}

#[test]
fn recovery_export_failure_preserves_source_and_allows_retry() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    interrupted_export_fixture(root);
    let session = Session::open(root);
    session.until(|u| matches!(u, Update::Ready));
    let occupied = root.join("occupied.wav");
    fs::write(&occupied, b"keep").unwrap();
    session.tx.send(Request::ExportAudio("interrupted".into(), occupied.clone())).unwrap();
    session.until(|u| match u {
        Update::Recovery { id, can_export: true, busy: false, export_outcome: Some(Err(msg)), .. } if id == "interrupted" => {
            assert!(msg.contains("occupied.wav"));
            true
        }
        Update::Notice(msg) => panic!("export failure needs a destination-specific error: {msg}"),
        _ => false,
    });
    assert_eq!(fs::read(occupied).unwrap(), b"keep");
    let dest = root.join("retry.wav");
    session.tx.send(Request::ExportAudio("interrupted".into(), dest.clone())).unwrap();
    session.until(|u| matches!(u, Update::Recovery { id, busy: false, export_outcome: Some(Ok(msg)), .. }
        if id == "interrupted" && msg.contains("retry.wav")));
    drop(session);
    assert_eq!(&fs::read(dest).unwrap()[44..], &[7, 0, 254, 255, 65, 1]);
    assert_eq!(recording::inspect(root, "interrupted").unwrap().summary.unwrap().frames, 3);
}

#[test]
#[cfg(windows)]
fn denied_recovery_destination_preserves_source_and_unrelated_result() {
    use std::{io::ErrorKind, process::Command};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    interrupted_export_fixture(root);
    let journal = root.join("capture-interrupted.ulc");
    let original = fs::read(&journal).unwrap();
    let store = JobStore::open(root).unwrap();
    let kept = store.enqueue_take("unrelated", &EngineSelection {
        executable: root.join("missing-engine"), model: root.join("missing-model"),
        language: None, resources: Default::default(),
    }).unwrap();
    let result_path = root.join("transcription-jobs").join(kept.id).join("result.json");
    let retained = br#"{"raw":"Unrelated result","corrected":"Unrelated result","recovery_warning":null}"#;
    fs::write(&result_path, retained).unwrap();

    let protected = root.join("denied");
    fs::create_dir(&protected).unwrap();
    let marker = protected.join("existing.txt");
    fs::write(&marker, b"preserve").unwrap();
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let identity = Command::new(system.join("whoami.exe")).args(["/user", "/fo", "csv", "/nh"]).output().unwrap();
    assert!(identity.status.success());
    let identity = String::from_utf8_lossy(&identity.stdout);
    let sid = identity.split('"').find(|part| part.starts_with("S-1-")).unwrap();
    let deny_writes = Command::new(system.join("icacls.exe")).arg(&protected)
        .args(["/deny", &format!("*{sid}:(WD,AD)")]).output().unwrap();
    assert!(deny_writes.status.success(), "could not deny writes inside the disposable destination");
    let destination = protected.join("denied.wav");
    assert_eq!(fs::File::create(&destination).unwrap_err().kind(), ErrorKind::PermissionDenied);

    let session = Session::open(root);
    session.until(|e| matches!(e, Update::Recovery { id, can_export: true, busy: false, .. } if id == "interrupted"));
    session.tx.send(Request::ExportAudio("interrupted".into(), destination.clone())).unwrap();
    session.until(|e| matches!(e, Update::Recovery { id, can_export: true, busy: false, export_outcome: Some(Err(msg)), .. }
        if id == "interrupted" && msg.contains("denied.wav")));
    assert!(!destination.exists());
    assert_eq!(fs::read(marker).unwrap(), b"preserve");
    assert_eq!(fs::read(journal).unwrap(), original);
    assert_eq!(fs::read(result_path).unwrap(), retained);
    let allowed = root.join("allowed.wav");
    session.tx.send(Request::ExportAudio("interrupted".into(), allowed.clone())).unwrap();
    session.until(|e| matches!(e, Update::Recovery { id, export_outcome: Some(Ok(_)), .. } if id == "interrupted"));
    assert_eq!(&fs::read(allowed).unwrap()[44..], &[7, 0, 254, 255, 65, 1]);
}

#[test]
fn recovery_export_reports_an_unwritable_m4a_destination_before_quit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    interrupted_export_fixture(root);
    fs::write(root.join("transcription-jobs"), b"unavailable").unwrap();
    let session = Session::open(root);
    session.until(|u| matches!(u, Update::Ready));
    let resume = pause_archive_worker(&session);
    let destination = root.join("missing-directory").join("saved.m4a");
    session.tx.send(Request::ExportAudio("interrupted".into(), destination.clone())).unwrap();
    session.tx.send(Request::Quit).unwrap();
    session.until(|u| matches!(u, Update::Notice(msg) if msg.starts_with("Closing")));
    drop(resume);
    session.until(|u| match u {
        Update::Recovery { id, export_outcome: Some(Err(message)), .. } =>
            id == "interrupted" && message.contains(destination.to_str().unwrap()),
        Update::Quit => panic!("Quit hid the accepted export failure"),
        _ => false,
    });
    drop(session);
    assert!(!destination.exists());
    assert_eq!(recording::inspect(root, "interrupted").unwrap().summary.unwrap().frames, 3);
}

fn configure_synthetic_frame_counter(root: &Path) -> EngineSelection {
    let executable = root.join(format!("synthetic{}", std::env::consts::EXE_SUFFIX));
    assert!(std::process::Command::new("rustc").args(["--edition=2024", "-o"]).arg(&executable)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../desktop/tests/recording/volatile_cli.rs")).status().unwrap().success());
    let model = root.join("count-frames.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let cfg = EngineSelection { executable: executable.clone(), model: model.clone(), language: None, resources: Default::default() };
    Settings { engine: Some(executable), model: Some(model), keep_history: true, ..Default::default() }.save(root).unwrap();
    cfg
}

#[test]
fn a_fixed_speaker_take_recovers_after_failed_recognition_without_a_speaker_model() {
    use utterlane_desktop::{recording::tracks::release, vocabulary::Vocabulary};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let working = configure_synthetic_frame_counter(root);
    let mut broken = working.clone();
    broken.model = root.join("missing.gguf");
    let take = "meeting-v2-91";
    let settings = Settings { keep_history: true, keep_audio: false, meeting_speaker_labels: true, ..Default::default() };
    release::synthetic_stopped_pcm(root, take, settings.retention_policy(), 10, &[7]);
    // The test fixture stands in for a take registered before capture with the explicit one-speaker option.
    let registration = root.join(format!("trackset-{take}/routes.json"));
    let mut document: serde_json::Value = serde_json::from_slice(&fs::read(&registration).unwrap()).unwrap();
    document["one_speaker"] = true.into();
    fs::write(&registration, serde_json::to_vec(&document).unwrap()).unwrap();
    let jobs = JobStore::open(root).unwrap();
    let job = jobs.enqueue_recovered_take(take, &broken, None).unwrap();
    let vocabulary = Vocabulary::new(&[]).unwrap();
    assert!(jobs.run(&job.id, &vocabulary).is_err());
    drop(jobs);
    // The failed take still owns its choice, even though future Meetings now use automatic detection.
    settings.save(root).unwrap();
    let jobs = JobStore::open(root).unwrap();
    jobs.reselect(&job.id, &working).unwrap();
    let plain = jobs.run(&job.id, &vocabulary).unwrap();
    let labels = jobs.speaker_labels(&job.id, &plain).unwrap().expect("the one-speaker choice survived restart and retry");
    assert_eq!(labels.len(), 1);
    assert_eq!((labels[0].start_ms, labels[0].end_ms, labels[0].speaker), (0, 100, Some(1)));
    assert_eq!(labels[0].text, plain.raw);
    assert_eq!(jobs.result(&job.id).unwrap(), Some(plain));
}

#[test]
fn completed_lecture_meeting_and_notes_follow_independent_history_retention() {
    use utterlane_desktop::{
        notes::{self, Destination, NotesPreferences},
        recording::tracks::release,
        retention,
    };

    let sandbox = tempfile::tempdir().unwrap();
    let engine = configure_synthetic_frame_counter(sandbox.path());
    for mode in ["lecture", "meeting", "notes"] {
        for (keep_text, keep_audio) in [(true, false), (false, true), (true, true)] {
            let take = format!("{mode}-v2-42");
            let root = sandbox.path().join(format!("{mode}-{keep_text}-{keep_audio}"));
            fs::create_dir(&root).unwrap();
            let settings = Settings {
                engine: Some(engine.executable.clone()),
                model: Some(engine.model.clone()),
                keep_history: keep_text,
                keep_audio,
                ..Settings::default()
            };
            settings.save(&root).unwrap();
            if mode == "lecture" {
                let path = root.join("settings.json");
                let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                old["lecture_keep_transcript"] = serde_json::Value::Bool(false);
                old["lecture_keep_audio_tracks"] = serde_json::Value::Bool(false);
                fs::write(path, serde_json::to_vec(&old).unwrap()).unwrap();
            }
            let notebook = root.join("test.md");
            if mode == "notes" {
                fs::write(&notebook, "Existing note").unwrap();
                let prefs = NotesPreferences::selected(
                    Destination::Notebook(notebook.clone()),
                    String::new(),
                    "\n".into(),
                ).unwrap();
                notes::prepare(&root, &take, std::time::SystemTime::now(), &prefs).unwrap();
            }
            let policy = Settings::load(&root).unwrap().retention_policy();
            release::synthetic_stopped_take(&root, &take, policy);

            let session = Session::open(&root);
            // Startup may advertise the take while its journal release is still being checked.
            session.until(|event| matches!(event, Update::Recovery {
                id, can_transcribe: true, busy: false, ..
            } if id == take));
            session.tx.send(Request::Transcribe(take.clone())).unwrap();
            session.until(|event| match event {
                Update::Notice(message) if message.starts_with("Transcript ready ") => mode != "notes",
                Update::Notice(message) if message.starts_with("Note delivered to ") => mode == "notes",
                Update::Notice(message) if message.starts_with(&format!("take-{take}:"))
                    || message.contains("recovery selection changed or is busy") =>
                    panic!("{mode} text={keep_text} audio={keep_audio}: {message}"),
                _ => false,
            });
            drop(session);

            let id = format!("take-{take}");
            let now = crate::history::now();
            let assets = retention::status(&root, &id, now).unwrap().unwrap();
            assert_eq!(assets.has_text, keep_text, "{mode}");
            assert_eq!(!assets.audio_tracks.is_empty(), keep_audio, "{mode}");
            assert_eq!(
                retention::read_text(&root, &id, now).unwrap().map(|result| result.corrected),
                keep_text.then(|| "4800 frames ending in 4".to_owned()),
                "{mode}",
            );
            let reopened = Session::open(&root);
            reopened.until(|event| matches!(event, Update::Ready));
            reopened.tx.send(Request::SearchHistory {
                request_id: 42,
                query: "frames ending".into(),
                offset: 0,
                limit: 8,
                imports_only: false,
            }).unwrap();
            reopened.until(|event| match event {
                Update::HistoryPage { request_id: 42, rows, unavailable: 0, .. } => {
                    assert_eq!(rows.len(), usize::from(keep_text), "{mode}");
                    assert!(rows.iter().all(|row| row.0 == id), "{mode}");
                    true
                }
                _ => false,
            });
            reopened.tx.send(Request::SearchLibrary {
                request_id: 43, query: String::new(), offset: 0, limit: 8, filter: HistoryFilter::All,
            }).unwrap();
            reopened.until(|event| match event {
                Update::HistoryPage { request_id: 43, rows, unavailable: 0, .. } => {
                    assert_eq!(rows.len(), 1, "{mode}");
                    assert_eq!(rows[0].0, id, "{mode}");
                    true
                }
                _ => false,
            });
            if mode == "notes" {
                assert_eq!(fs::read_to_string(&notebook).unwrap(), "Existing note\n4800 frames ending in 4");
            }
        }
    }
}

#[test]
fn speech_choices_update_only_the_selected_path_and_reject_invalid_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let initial = configure_synthetic_frame_counter(root);
    let model = root.join("custom.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let executable = root.join(format!("external{}", std::env::consts::EXE_SUFFIX));
    fs::copy(&initial.executable, &executable).unwrap();
    let invalid = root.join("invalid.gguf");
    fs::write(&invalid, b"not a model").unwrap();
    let session = Session::open(root);
    session.until(|update| matches!(update, Update::Ready));

    session.tx.send(Request::SelectSpeechModel(model.clone())).unwrap();
    session.until(|update| matches!(update, Update::Options {
        engine: Some(engine), model: Some(selected), ..
    } if engine == initial.executable && selected == model));
    session.until(|update| matches!(update, Update::SpeechModelSelectionFinished { applied: true }));
    session.tx.send(Request::SelectEngine(Some(executable.clone()))).unwrap();
    session.until(|update| matches!(update, Update::Options {
        engine: Some(engine), model: Some(selected), ..
    } if engine == executable && selected == model));
    session.until(|update| matches!(update, Update::SpeechEngineSelectionFinished { applied: true }));
    session.tx.send(Request::SelectEngine(Some(root.join("missing-engine")))).unwrap();
    session.until(|update| matches!(update, Update::SpeechEngineSelectionFinished { applied: false }));
    assert_eq!(Settings::load(root).unwrap().engine, Some(executable.clone()));
    session.tx.send(Request::SelectSpeechModel(invalid)).unwrap();
    session.until(|update| matches!(update, Update::SpeechModelSelectionFinished { applied: false }));
    session.until(|update| matches!(update, Update::Notice(message) if message.contains("GGUF")));
    drop(session);

    let reopened = Session::open(root);
    reopened.until(|update| matches!(update, Update::Options {
        engine: Some(engine), model: Some(selected), ..
    } if engine == executable && selected == model));
}

#[test]
fn copied_speech_model_is_published_only_after_validation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let original = configure_synthetic_frame_counter(root);
    let mut staged = tempfile::NamedTempFile::new_in(root).unwrap();
    std::io::Write::write_all(&mut staged, b"not GGUF").unwrap();
    let staged = staged.into_temp_path();
    let temporary = staged.to_path_buf();
    let destination = root.join("custom.gguf");
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::SelectCopiedSpeechModel(staged, destination.clone())).unwrap();
    session.until(|event| matches!(event, Update::SpeechModelSelectionFinished { applied: false }));
    session.until(|event| matches!(event, Update::Notice(message) if message.contains("GGUF")));
    assert!(!temporary.exists());
    assert!(!destination.exists());
    assert_eq!(Settings::load(root).unwrap().model, Some(original.model));

    let mut staged = tempfile::NamedTempFile::new_in(root).unwrap();
    std::io::Write::write_all(&mut staged, b"GGUF").unwrap();
    session.tx.send(Request::SelectCopiedSpeechModel(staged.into_temp_path(), destination.clone())).unwrap();
    session.until(|event| matches!(event, Update::Options {
        model: Some(path), ..
    } if path == destination));
    session.until(|event| matches!(event, Update::SpeechModelSelectionFinished { applied: true }));
    drop(session);
    assert_eq!(fs::read(&destination).unwrap(), b"GGUF");
    assert_eq!(Settings::load(root).unwrap().model, Some(destination));
}

#[test]
#[ignore = "requires the packaged audio codec and matching libraries"]
fn retained_rf64_uses_its_original_clock_for_session_recognition() {
    use std::io::Write;
    use utterlane_desktop::{retention, transcription::{JobResult, SessionAudio}, vocabulary::Vocabulary};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut cfg = configure_synthetic_frame_counter(root);
    cfg.model = root.join("count-decoded.gguf");
    fs::write(&cfg.model, b"GGUF").unwrap();
    let take = "meeting-4322"; // A retained legacy WAV need not have a v2 capture receipt.
    let frames = 32014_u64;
    let policy = Settings { keep_history:false, keep_audio:true, ..Default::default() }.retention_policy();
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_take_with_retention(take,&cfg,policy).unwrap().id;
    let now = crate::history::now();
    retention::publish_result(root,&job,policy,now,&JobResult {raw:"private".into(),corrected:"private".into(),recovery_warning:None}).unwrap();
    retention::archive_live_track(root,&job,0,now,|file| {
        file.write_all(b"RF64\xff\xff\xff\xffWAVEds64\x1c\0\0\0")?;
        file.write_all(&(72 + frames * 2).to_le_bytes())?;
        file.write_all(&(frames * 2).to_le_bytes())?;
        file.write_all(&frames.to_le_bytes())?;
        file.write_all(b"\0\0\0\0fmt \x10\0\0\0\x01\0\x01\0")?;
        file.write_all(&32000u32.to_le_bytes())?;
        file.write_all(&64000u32.to_le_bytes())?;
        file.write_all(b"\x02\0\x10\0data\xff\xff\xff\xff")?;
        file.write_all(&234i16.to_le_bytes().repeat(frames as usize))
    }).unwrap();
    let result = store.recover_session_audio(&job,&Vocabulary::new(&[]).unwrap(),&cfg,SessionAudio::RetainedPrimary).unwrap();
    assert_eq!(result.corrected,"16007 decoded frames");
    assert!(store.result(&job).unwrap().is_none());
    assert!(!root.join("transcription-jobs").join(job).join("working.wav").exists());
}

#[test]
#[ignore = "requires the packaged audio codec and matching libraries"]
fn compressed_stop_drains_on_quit_and_audio_only_history_reopens_in_its_actual_format() {
    use utterlane_desktop::{recording::tracks::release, retention::{self, AudioFormat}, transcription::JobResult};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let take = "meeting-v2-4321";
    let job = format!("take-{take}");
    let policy = Settings { keep_history:false, keep_audio:true, audio_format:AudioFormat::M4aAacLc, ..Default::default() }.retention_policy();
    let samples: Vec<_> = (0..32007).map(|n| (10000.0 * (n as f64 * 0.15).sin()) as i16).collect();
    let pending = release::synthetic_stopped_pcm(root,take,policy,16000,&samples);
    let session = Session::open(root);
    session.until(|e| matches!(e,Update::Ready));
    session.tx.send(Request::FixtureStoppedArchives(take.into(),pending)).unwrap();
    drop(session);
    let m4a = root.join("transcription-jobs").join(&job).join("retention-v1/track-0.m4a");
    let bytes = fs::read(&m4a).unwrap();
    assert_eq!(&bytes[4..8], b"ftyp");
    assert!(root.join(format!("capture-{take}.ulc")).exists());
    let session = Session::open(root);
    session.until(|e| matches!(e,Update::Ready));
    session.tx.send(Request::SearchLibrary { request_id:89, query:String::new(), offset:0, limit:10, filter:HistoryFilter::All }).unwrap();
    session.until(|e| matches!(e, Update::HistoryPage { request_id:89,rows,.. } if rows.iter().any(|row| row.0 == job)));
    session.tx.send(Request::Open(job.clone())).unwrap();
    session.until(|e| matches!(e,Update::Detail{id,text,..} if id==job && text.is_empty()));
    for ext in ["wav","3gp","m4a"] {
        let dest = root.join(format!("export.{ext}"));
        session.tx.send(Request::ExportTrack { id:job.clone(),track:0,destination:dest.clone() }).unwrap();
        if ext=="m4a" {
            session.until(|e| matches!(e,Update::Notice(s) if s.contains("exported")));
            assert_eq!(fs::read(dest).unwrap(),bytes);
        } else {
            session.until(|e| matches!(e,Update::TrackExportError(_)));
            assert!(!dest.exists());
        }
    }
    drop(session);
    let mut cfg = configure_synthetic_frame_counter(root);
    cfg.model = root.join("count-decoded.gguf");
    fs::write(&cfg.model,b"GGUF").unwrap();
    let store = JobStore::open(root).unwrap();
    store.enqueue_take_with_retention(take,&cfg,policy).unwrap();
    retention::publish_result(root,&job,policy,crate::history::now(),&JobResult {raw:"private".into(),corrected:"private".into(),recovery_warning:None}).unwrap();
    let words = store.recover_session_audio(&job,&utterlane_desktop::vocabulary::Vocabulary::new(&[]).unwrap(),&cfg,utterlane_desktop::transcription::SessionAudio::RetainedPrimary).unwrap();
    assert_eq!(words.corrected,"32007 decoded frames");
    assert!(store.result(&job).unwrap().is_none());
}

#[test]
#[ignore = "requires the packaged audio codec and matching libraries"]
fn failed_live_encoder_keeps_a_wav_in_history_without_waiting_for_recognition() {
    use utterlane_desktop::{recording::tracks::release, retention::{self, AudioFormat}};
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let take = "meeting-v2-4327";
    let policy = Settings {
        keep_history: false,
        audio_format: AudioFormat::M4aAacLc,
        ..Default::default()
    }.retention_policy();
    let pcm = [478; 48_037];
    drop(release::synthetic_stopped_pcm(root, take, policy, 16_000, &pcm));

    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    let (encoder, _, pending) = retention::compressed::pending_archive();
    encoder.send(Err(std::io::Error::other("synthetic encoder failure"))).unwrap();
    session.tx.send(Request::FixtureStoppedArchives(take.into(), vec![(0, pending)])).unwrap();
    drop(session);

    let job = format!("take-{take}");
    let (format, mut audio) = retention::open_asset(root, &job, 0, crate::history::now())
        .unwrap().expect("failed compression should still publish retained audio");
    assert_eq!(format, AudioFormat::Wav);
    let mut bytes = vec![];
    std::io::Read::read_to_end(&mut audio, &mut bytes).unwrap();
    assert_eq!(&bytes[44..], 478i16.to_le_bytes().repeat(pcm.len()));
    assert!(!root.join("transcription-jobs").join(job).join("job.json").exists());
}

#[test]
fn a_stalled_archive_does_not_block_recovery_export_or_quit() {
    use utterlane_desktop::retention::{self, AudioFormat};
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    interrupted_export_fixture(root);
    let take = "meeting-v2-4328";
    let policy = Settings {
        keep_history: false,
        audio_format: AudioFormat::M4aAacLc,
        ..Default::default()
    }.retention_policy();
    utterlane_desktop::recording::tracks::release::synthetic_stopped_take(root, take, policy);
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    let (_held_encoder, cancelled, pending) = retention::compressed::pending_archive();
    session.tx.send(Request::FixtureStoppedArchives(take.into(), vec![(0, pending)])).unwrap();
    let destination = root.join("recovered.wav");
    session.tx.send(Request::ExportAudio("interrupted".into(), destination.clone())).unwrap();
    session.until(|event| matches!(event, Update::Notice(message) if message.starts_with("Verified audio exported")));
    assert!(destination.is_file());

    let quit = std::time::Instant::now();
    drop(session);
    assert!(quit.elapsed() < Duration::from_secs(6));
    assert!(cancelled.check().is_err());
    assert_eq!(recording::inspect(root, take).unwrap().summary.unwrap().frames, 3);
    assert!(retention::open_asset(root, &format!("take-{take}"), 0, crate::history::now()).unwrap().is_none());
}

#[test]
fn import_queue_keeps_words_without_an_owned_recording() {
    let external = tempfile::tempdir().unwrap();
    let mut sink = PcmSink::new(external.path(), "source").unwrap();
    // Exercise a supported PCM clock both with and without a packaged worker next to the test binary.
    sink.accept(
        InputFormat {
            channels: 1,
            sample_rate: 16_000,
        },
        &[234; 4096],
    )
    .unwrap();
    sink.finish().unwrap();
    let wav = external.path().join("source.wav");
    recording::export_wav(external.path(), "source", &wav).unwrap();
    let bytes = fs::read(&wav).unwrap();
    let permissions = fs::metadata(&wav).unwrap().permissions();
    let mut read_only = permissions.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&wav, read_only).unwrap();
    let mut cfg = configure_synthetic_frame_counter(external.path());
    cfg.model = external.path().join("count-import.gguf");
    fs::write(&cfg.model, b"GGUF").unwrap();
    for keep_history in [true, false] {
        let app = tempfile::tempdir().unwrap();
        let root = app.path();
        Settings {
            keep_history,
            keep_audio: true,
            engine: Some(cfg.executable.clone()),
            model: Some(cfg.model.clone()),
            ..Default::default()
        }
        .save(root)
        .unwrap();
        let session = Session::open(root);
        session.until(|u| matches!(u, Update::Ready));
        session.tx.send(Request::Import(vec![wav.clone()])).unwrap();
        let id = session.expect_recognition(
            "completed synthetic file import",
            |id| id.starts_with("file-"),
            |event| match event {
                Update::Catalog { queue, .. }
                    if queue.len() == 1 && queue[0].0.starts_with("file-")
                        && queue[0].2.starts_with("Completed") =>
                {
                    Some(queue[0].0.clone())
                }
                _ => None,
            },
        );
        session.tx.send(Request::OpenQueued(id.clone())).unwrap();
        session.until(|u| matches!(u, Update::QueuedDetail { id: job, text, original: Some(original), session_only, .. }
            if job == id && text == "4096 frames ending in 234" && session_only != keep_history
                && original.reference.path() == wav && original.available));
        session
            .tx
            .send(Request::SearchLibrary {
                request_id: 11,
                query: String::new(),
                offset: 0,
                limit: 5,
                filter: HistoryFilter::Imports,
            })
            .unwrap();
        session.until(|u| match u {
            Update::HistoryPage {
                request_id: 11,
                rows,
                ..
            } => {
                assert_eq!(
                    rows.iter().map(|row| &row.0).collect::<Vec<_>>(),
                    if keep_history { vec![&id] } else { vec![] }
                );
                true
            }
            _ => false,
        });
        drop(session); // Drain any scheduled archive before checking the filesystem.
        let assets = utterlane_desktop::retention::status(root, &id, crate::history::now())
            .unwrap()
            .unwrap();
        assert_eq!(assets.has_text, keep_history);
        assert!(
            assets.audio_tracks.is_empty(),
            "import unexpectedly owns audio"
        );
        let mut directories = vec![root.to_owned()];
        while let Some(dir) = directories.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    directories.push(entry.path());
                } else {
                    let path = entry.path();
                    assert_ne!(path.file_name().unwrap(), "audio.part");
                    assert!(
                        !path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
                    );
                    assert!(!fs::read(&path).unwrap().starts_with(b"RIFF"), "{path:?}");
                }
            }
        }
        assert_eq!(fs::read(&wav).unwrap(), bytes);
        if keep_history {
            let damaged = root.join("transcription-jobs").join(&id).join("retention-v1/text.json");
            fs::write(&damaged, b"{").unwrap();
            let reopened = Session::open(root);
            reopened.until(|u| match u {
                Update::Catalog { queue, .. } => {
                    let stage = &queue.iter().find(|row| row.0 == id).unwrap().2;
                    assert!(stage.contains("Add audio files"), "{stage}");
                    true
                }
                _ => false,
            });
            reopened.until(|u| matches!(u, Update::Ready));
            reopened.tx.send(Request::Import(vec![wav.clone()])).unwrap();
            let fresh = reopened.expect_recognition(
                "new import admitted after damaged retained text",
                |job| job.starts_with("file-") && job != id,
                |event| match event {
                    Update::Catalog { queue, .. } => {
                        assert!(
                            !queue.iter().any(|row| row.0 == id && row.2 == "Transcribing locally"),
                            "a fresh selection must not try to overwrite damaged retained text"
                        );
                        queue.iter().find(|row| row.0 != id && row.2 == "Transcribing locally")
                            .map(|row| row.0.clone())
                    }
                    _ => None,
                },
            );
            reopened.expect_recognition(
                "new import completed after damaged retained text",
                |job| job == fresh,
                |event| {
                    matches!(event, Update::Catalog { completed, .. } if completed.iter().any(|row| row.0 == fresh))
                        .then_some(())
                },
            );
            assert_eq!(fs::read(damaged).unwrap(), b"{");
        }
    }
    fs::set_permissions(&wav, permissions).unwrap();
}

#[test]
fn import_meeting_request_without_a_timed_decoder_keeps_plain_text_and_writes_no_extra_assets() {
    let external = tempfile::tempdir().unwrap();
    let mut sink = PcmSink::new(external.path(), "source").unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &[234; 4096]).unwrap();
    sink.finish().unwrap();
    let wav = external.path().join("source.wav");
    recording::export_wav(external.path(), "source", &wav).unwrap();
    let original = fs::read(&wav).unwrap();

    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let cfg = configure_synthetic_frame_counter(root);
    let model = root.join("count-import.gguf");
    fs::write(&model, b"GGUF").unwrap();
    Settings {
        keep_history: false,
        keep_audio: false,
        engine: Some(cfg.executable.clone()),
        model: Some(model),
        ..Default::default()
    }
    .save(root)
    .unwrap();
    let speaker = root.join("speaker.gguf");
    fs::write(&speaker, b"GGUF").unwrap();

    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::SpeakerModel(Some(speaker.clone()))).unwrap();
    session.tx.send(Request::ImportWithOptions {
        paths: vec![wav.clone()],
        speaker_model: Some(speaker.clone()),
    }).unwrap();
    let mut id = None;
    session.until(|event| match event {
        Update::ImportQueue(queue) if queue.jobs.len() == 1 && queue.jobs[0].meeting => {
            assert!(queue.speaker_model_available, "the selected speaker model must be exposed to the row");
            id = Some(queue.jobs[0].id.clone());
            true
        }
        _ => false,
    });
    let id = id.unwrap();
    session.expect_recognition("speaker failure keeps the plain import", |job| job == id, |event| {
        matches!(event, Update::Catalog { queue, .. }
            if queue.iter().any(|row| row.0 == id && row.2.starts_with("Completed"))).then_some(())
    });
    session.until(|event| matches!(
        event,
        Update::SpeakerLabelingFinished { id: job, error: Some(reason) }
            if job == id && reason.contains("speaker labels unavailable") && reason.contains("Plain transcription is independent")
    ));
    session.tx.send(Request::OpenQueued(id.clone())).unwrap();
    session.until(|event| matches!(
        event,
        Update::QueuedDetail { id: job, text, session_only: true, .. }
            if job == id && text == "4096 frames ending in 234"
    ));
    session.tx.send(Request::SearchLibrary {
        request_id: 91,
        query: String::new(),
        offset: 0,
        limit: 5,
        filter: HistoryFilter::Imports,
    }).unwrap();
    session.until(|event| matches!(
        event,
        Update::HistoryPage { request_id: 91, rows, .. } if rows.is_empty()
    ));
    drop(session);
    let assets = utterlane_desktop::retention::status(root, &id, crate::history::now()).unwrap().unwrap();
    assert!(!assets.has_text && assets.audio_tracks.is_empty());
    assert_eq!(fs::read(&wav).unwrap(), original);
    let mut directories = vec![root.to_owned()];
    while let Some(dir) = directories.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                directories.push(entry.path());
            } else {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                assert!(
                    !matches!(name.as_ref(), "import-timing.json" | "speaker-labels.json" | "speaker.lock" | "import-prefix-v1"),
                    "text-off import wrote optional durable data: {name}"
                );
            }
        }
    }
}

#[test]
fn history_prepares_verified_playback_and_deletes_only_the_transcript() {
    use crate::history;
    use utterlane_desktop::{retention, vocabulary::Vocabulary};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cfg = configure_synthetic_frame_counter(root);
    let policy = Settings { keep_history: true, keep_audio: true, ..Default::default() }.retention_policy();
    let take = "dictation-v2-207";
    recording::tracks::release::synthetic_stopped_take(root, take, policy);
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_take_with_retention(take, &cfg, policy).unwrap();
    store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert_eq!(history::archive_audio(root, &job.id, take).stored, [0]);
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::PreparePlayback {
        id: job.id.clone(), request: 17, track: Some(0), cancel: Default::default(),
    }).unwrap();
    session.until(|event| matches!(event, Update::PlaybackReady {
        id, request: 17, result: Ok(files)
    } if id == job.id && files.len() == 1 && files[0].track == Some(0)));
    session.tx.send(Request::DeleteTranscript(job.id.clone())).unwrap();
    session.until(|event| matches!(event, Update::TranscriptDeleted { id, result: Ok(()) } if id == job.id));
    assert!(store.result(&job.id).unwrap().is_none());
    assert!(retention::open_audio(root, &job.id, 0, history::now()).unwrap().is_some());
    session.tx.send(Request::Open(job.id.clone())).unwrap();
    session.until(|event| matches!(event, Update::Detail { id, text, .. } if id == job.id && text.is_empty()));
}

#[test]
fn quit_before_private_queue_presentation_can_retry_after_verified_archive_release() {
    use utterlane_desktop::{recording::tracks::release, vocabulary::Vocabulary};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cfg = configure_synthetic_frame_counter(root);
    let store = JobStore::open(root).unwrap();
    let vocabulary = Vocabulary::new(&[]).unwrap();
    for keep_history in [true, false] {
        let take = if keep_history { "dictation-v2-101" } else { "dictation-v2-102" };
        let policy = Settings { keep_history, keep_audio: true, ..Default::default() }.retention_policy();
        release::synthetic_stopped_take(root, take, policy);
        let journal = root.join(format!("capture-{take}.ulc"));
        assert!(journal.is_file());
        let job = store.enqueue_take_with_retention(take, &cfg, policy).unwrap();
        let result = store.run(&job.id, &vocabulary).unwrap();
        assert_eq!(result.corrected, "4800 frames ending in 4");
        let session = Session::open(root);
        session.until(|e| matches!(e, Update::Ready));
        session.tx.send(Request::FixtureQueueDestination(job.id.clone())).unwrap();
        session.tx.send(Request::FixtureCompleted(job.id.clone(), result)).unwrap();
        if !keep_history {
            session.until(|e| matches!(e, Update::SessionResults(rows) if rows.iter().any(|(id, _)| id == &job.id)));
        }
        // No detail, Copy or Save is requested. Quit drains archive and release work after completion.
        drop(session);
        assert!(!journal.exists(), "the controller must reach actual verified release");
        assert!(release::pending(root).unwrap().is_empty());
        assert_eq!(store.result(&job.id).unwrap().is_some(), keep_history);
        if keep_history { continue; }
        let archive = root.join("transcription-jobs").join(&job.id).join("retention-v1/track-0.wav");
        let original = fs::read(&archive).unwrap();
        let session = Session::open(root);
        session.until(|e| matches!(e, Update::Ready));
        session.tx.send(Request::Open(job.id.clone())).unwrap();
        session.until(|e| matches!(e, Update::Detail { id, text, .. } if id == job.id && text.is_empty()));
        session.until(|e| matches!(e, Update::HistoryAudio { id, tracks, session_retry: true,.. } if id == job.id && tracks == [0]));
        session.tx.send(Request::RecoverArchived(job.id.clone())).unwrap();
        session.tx.send(Request::RecoverArchived(job.id.clone())).unwrap();
        session.until(|e| match e {
            Update::HomeFinal { .. } | Update::QueuedDetail { .. } => panic!("recovery disclosed words without Open"),
            Update::Notice(n) if n.contains("selection changed") || n.contains("recovery failed") => panic!("archive-only recovery rejected: {n}"),
            Update::SessionResults(rows) => rows.len() == 1 && rows[0].0 == job.id,
            _ => false,
        });
        session.tx.send(Request::OpenQueued(job.id.clone())).unwrap();
        session.until(|e| matches!(e, Update::QueuedDetail { text, .. } if text == "4800 frames ending in 4"));
        let export = root.join("selected-transcript.txt");
        session.tx.send(Request::ExportQueued(job.id.clone(), export.clone())).unwrap();
        session.until(|e| matches!(e, Update::Notice(n) if n.starts_with("Transcript saved")));
        assert_eq!(fs::read_to_string(export).unwrap(), "4800 frames ending in 4");
        drop(session);
        assert_eq!(fs::read(archive).unwrap(), original);
        assert!(store.result(&job.id).unwrap().is_none());
        assert_eq!(store.get(&job.id).unwrap().retention, Some(policy));
        assert_eq!(store.run(&job.id, &vocabulary).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        utterlane_desktop::retention::expire(root, &job.id, u64::MAX).unwrap();
        let session = Session::open(root);
        session.until(|e| matches!(e, Update::Ready));
        session.tx.send(Request::RecoverArchived(job.id.clone())).unwrap();
        session.until(|e| matches!(e, Update::Notice(n) if n.contains("No eligible retained primary audio")));
    }
}

#[test]
fn completed_text_off_journal_reopens_for_explicit_session_only_recovery() {
    use utterlane_desktop::{retention, transcription::JobResult, vocabulary::Vocabulary};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let id = "dictation-session-retry";
    let mut sink = PcmSink::new(root, id).unwrap();
    sink.accept(InputFormat { sample_rate: 10, channels: 1 }, &[12, 3, 4]).unwrap();
    sink.finish().unwrap();
    let journal = root.join(format!("capture-{id}.ulc"));
    let before = fs::read(&journal).unwrap();
    let cfg = configure_synthetic_frame_counter(root);
    let policy = Settings { keep_history: false, keep_audio: true, ..Default::default() }.retention_policy();
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_take_with_retention(id, &cfg, policy).unwrap();
    // Equivalent durable boundary to the worker finishing after Quit: the completion exists, but the process never offered its RAM result.
    retention::publish_result(root, &job.id, policy, crate::history::now(), &JobResult {
        raw: "not persisted".into(), corrected: "not persisted".into(), recovery_warning: None
    }).unwrap();
    let session = Session::open(root); // Any automatic clipboard access panics.
    session.until(|e| matches!(e, Update::Recovery { id: shown, session_retry: true, can_transcribe: true, .. } if shown == id));
    session.tx.send(Request::RecoverSession(id.into())).unwrap();
    session.tx.send(Request::RecoverSession(id.into())).unwrap();
    session.until(|e| matches!(e, Update::SessionResults(rows) if rows.len() == 1 && rows[0].0 == job.id));
    session.tx.send(Request::OpenQueued(job.id.clone())).unwrap();
    session.until(|e| matches!(e, Update::QueuedDetail { text, .. } if text == "4800 frames ending in 4"));
    drop(session);
    assert_eq!(fs::read(journal).unwrap(), before);
    assert!(store.result(&job.id).unwrap().is_none());
    assert_eq!(store.get(&job.id).unwrap().retention, Some(policy));
    assert_eq!(store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    recording::discard(root, id).unwrap();
    assert!(store.recover_for_session(&job.id, &Vocabulary::new(&[]).unwrap(), &cfg).is_err());
}

#[test]
fn audio_only_history_opens_and_exports_the_original_without_appearing_in_recents() {
    use utterlane_desktop::{retention, transcription::JobResult};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut source = PcmSink::new(root, "meeting-16").unwrap();
    source
        .accept(
            InputFormat {
                channels: 1,
                sample_rate: 16_000,
            },
            &[14, -55, 2, 6],
        )
        .unwrap();
    source.finish().unwrap();
    let store = JobStore::open(root).unwrap();
    let policy = Settings {
        keep_history: false,
        keep_audio: true,
        ..Default::default()
    }
    .retention_policy();
    let job = store
        .enqueue_take_with_retention(
            "meeting-16",
            &EngineSelection {
                executable: root.join("engine"),
                model: root.join("model"),
                language: None,
                resources: Default::default(),
            },
            policy,
        )
        .unwrap();
    retention::publish_result(
        root,
        &job.id,
        policy,
        crate::history::now(),
        &JobResult {
            raw: "not retained".into(),
            corrected: "not retained".into(),
            recovery_warning: None,
        },
    )
    .unwrap();
    let report = crate::history::archive_audio(root, &job.id, "meeting-16");
    assert!(report.warnings.is_empty());
    assert_eq!(report.stored, [0]);
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COPIES: AtomicUsize = AtomicUsize::new(0);
    COPIES.store(0, Ordering::Relaxed);
    let session = Session::with_clipboard(root, |value| {
        assert_eq!(value, "Corrected\nprivate text.");
        COPIES.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    // Existing retained audio after relaunch is not proof of any volatile transcript.
    session.until(|e| matches!(e, Update::SessionResults(items) if items.is_empty()));
    session.until(|e| matches!(e, Update::Ready));
    session
        .tx
        .send(Request::FixtureCompleted(
            job.id.clone(),
            JobResult {
                raw: "uncorrected".into(),
                corrected: "Corrected\nprivate text.".into(),
                recovery_warning: None,
            },
        ))
        .unwrap();
    session.until(|e| matches!(e, Update::SessionResults(items) if items == [(job.id.clone(), "meeting-16".to_owned())]));
    session
        .tx
        .send(Request::OpenQueued(job.id.clone()))
        .unwrap();
    session.until(|e| matches!(e,Update::QueuedDetail {id, text, ..} if id == job.id && text == "Corrected\nprivate text."));
    assert_eq!(COPIES.load(Ordering::Relaxed), 0);
    session
        .tx
        .send(Request::CopyQueued(job.id.clone()))
        .unwrap();
    session.until(|e| matches!(e,Update::Notice(msg) if msg.contains("copied")));
    assert_eq!(COPIES.load(Ordering::Relaxed), 1);
    let text_export = root.join("explicit.txt");
    session
        .tx
        .send(Request::ExportQueued(job.id.clone(), text_export.clone()))
        .unwrap();
    session.until(|e| matches!(e,Update::Notice(msg) if msg.contains("saved to")));
    assert_eq!(
        fs::read_to_string(text_export).unwrap(),
        "Corrected\nprivate text."
    );
    session
        .tx
        .send(Request::SearchHistory {
            request_id: 45,
            query: String::new(),
            offset: 0,
            limit: 8,
            imports_only: false,
        })
        .unwrap();
    session.until(
        |e| matches!(e,Update::HistoryPage{request_id:45,rows,unavailable:0,..} if rows.is_empty()),
    );
    session
        .tx
        .send(Request::SearchLibrary {
            request_id: 46,
            query: "meeting".into(),
            offset: 0,
            limit: 8,
            filter: HistoryFilter::All,
        })
        .unwrap();
    session.until(|e|matches!(e,Update::HistoryPage{request_id:46,rows,..} if rows.len()==1 && rows[0].0==job.id));
    session.tx.send(Request::Open(job.id.clone())).unwrap();
    session.until(|e|matches!(e,Update::Detail{text,info,..} if text.is_empty() && info.contains("Audio only")));
    session.until(|e| matches!(e,Update::HistoryAudio{tracks,..} if tracks==[0]));
    let destination = root.join("export.wav");
    session
        .tx
        .send(Request::ExportTrack {
            id: job.id,
            track: 0,
            destination: destination.clone(),
        })
        .unwrap();
    session.until(|e| matches!(e,Update::Notice(msg) if msg.contains("exported")));
    assert_eq!(
        &fs::read(destination).unwrap()[44..],
        &[14, 0, 201, 255, 2, 0, 6, 0]
    );
}

#[test]
fn damaged_result_does_not_hide_the_take_or_change_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut take = PcmSink::new(root, "reopen").unwrap();
    take.accept(
        InputFormat {
            channels: 1,
            sample_rate: 16_000,
        },
        &[12, 34],
    )
    .unwrap();
    take.commit_segment(0, 2, "recover me").unwrap();
    drop(take);
    let job = JobStore::open(root)
        .unwrap()
        .enqueue_take(
            "reopen",
            &EngineSelection {
                executable: root.join("missing.exe"),
                model: root.join("missing.gguf"),
                language: None,
                resources: Default::default(),
            },
        )
        .unwrap();
    let job_dir = root.join("transcription-jobs").join(&job.id);
    let result = job_dir.join("result.json");
    fs::write(&result, b"{unfinished").unwrap();
    let contents = || {
        let mut files: Vec<_> = fs::read_dir(&job_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        files.sort();
        files
    };
    let original_files = contents();
    let session = Session::open(root);
    session.until(|event| match event {
        Update::Catalog { completed, queue } => {
            assert!(completed.is_empty(), "damaged text was offered as complete");
            queue
                .iter()
                .any(|(id, _, state)| id == &job.id && state.contains("Damaged"))
        }
        _ => false,
    });
    session.until(|e| matches!(e, Update::Recovery { id, text, .. } if id == "reopen" && text == "recover me"));
    session.until(|e| matches!(e, Update::Ready));
    session.tx.send(Request::Open(job.id.clone())).unwrap();
    session.until(|e| matches!(e, Update::Notice(_)));
    drop(session);
    assert_eq!(fs::read(&result).unwrap(), b"{unfinished");
    assert_eq!(contents(), original_files);

    // If the file becomes damaged after startup, opening its old History row must refresh the view without repairing the file.
    fs::write(
        &result,
        br#"{"raw":"text","corrected":"Text","recovery_warning":null}"#,
    )
    .unwrap();
    let session = Session::open(root);
    session.until(|e| matches!(e, Update::Catalog { completed, .. } if completed.len() == 1));
    session.until(|e| matches!(e, Update::Ready));
    fs::write(&result, b"{later damage").unwrap();
    session.tx.send(Request::Open(job.id)).unwrap();
    session.until(|e| matches!(e, Update::Recovery { id, .. } if id == "reopen"));
    drop(session);
    assert_eq!(fs::read(result).unwrap(), b"{later damage");
    assert_eq!(contents(), original_files);
}

#[test]
fn newly_damaged_detail_reopens_recovery_instead_of_hiding_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut source = PcmSink::new(root, "dictation-19").unwrap();
    source
        .accept(
            InputFormat {
                channels: 1,
                sample_rate: 16_000,
            },
            &[14; 32],
        )
        .unwrap();
    source.finish().unwrap();
    let job = retained_take(root, "dictation-19", "valid final");
    let session = Session::open(root);
    session.until(|e| matches!(e, Update::Ready));
    fs::write(
        root.join("transcription-jobs")
            .join(&job)
            .join("result.json"),
        b"truncated",
    )
    .unwrap();
    session.tx.send(Request::Open(job.clone())).unwrap();
    session.until(|e|matches!(e,Update::Catalog{completed,queue} if completed.is_empty() && queue.iter().any(|row|row.0==job && row.2.contains("Damaged"))));
    session.until(|e| matches!(e,Update::Recovery{id,..} if id=="dictation-19"));
    assert!(
        recording::inspect(root, "dictation-19")
            .unwrap()
            .can_export()
    );
}

#[test]
fn uncertain_release_checkpoint_cannot_delete_a_journal_or_hide_the_retained_words() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut source = PcmSink::new(root, "dictation-42").unwrap();
    source
        .accept(
            InputFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            &[8; 32],
        )
        .unwrap();
    source.finish().unwrap();
    let id = retained_take(root, "dictation-42", "retained words");
    let journal = root.join("capture-dictation-42.ulc");
    let before = fs::read(&journal).unwrap();
    let marker = root.join("capture-release-dictation-42.json");
    fs::write(&marker, b"interrupted receipt write").unwrap();
    {
        let session = Session::open(root);
        session.until(|e|matches!(e,Update::Notice(message) if message.contains("Could not verify pending journal releases")));
        session.tx.send(Request::Open(id)).unwrap();
        session.until(|e| matches!(e,Update::Detail{text,..} if text=="retained words"));
    }
    assert_eq!(fs::read(journal).unwrap(), before);
    assert_eq!(fs::read(marker).unwrap(), b"interrupted receipt write");
}

#[test]
fn released_primary_retains_its_measured_writing_duration_after_relaunch() {
    use utterlane_desktop::{retention, transcription::JobResult};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let policy = Settings::default().retention_policy();
    let job = JobStore::open(root)
        .unwrap()
        .enqueue_take_with_retention(
            "dictation-41",
            &EngineSelection {
                executable: root.join("engine"),
                model: root.join("model"),
                language: None,
                resources: Default::default(),
            },
            policy,
        )
        .unwrap();
    // Fixture of an already published managed job: no raw journal or archive survives. Only its inference-time primary frame count and rate can supply a duration.
    let manifest = root
        .join("transcription-jobs")
        .join(&job.id)
        .join("job.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    saved["primary_timing"] = serde_json::json!({"frames":8000,"sample_rate":16000});
    fs::write(manifest, saved.to_string()).unwrap();
    retention::publish_result(
        root,
        &job.id,
        policy,
        crate::history::now(),
        &JobResult {
            raw: "real words".into(),
            corrected: "real words".into(),
            recovery_warning: None,
        },
    )
    .unwrap();
    let session = Session::open(root);
    session.until(|e| matches!(e, Update::Ready));
    session.tx.send(Request::Statistics).unwrap();
    session.until(
        |e| matches!(e,Update::Statistics(s) if s.timed_words==2 && s.recorded_seconds==0.5),
    );
}

#[test]
#[ignore = "requires the matching local desktop library test executable's abrupt-exit fixture"]
fn controller_resumes_owned_release_after_a_real_post_unlink_exit() {
    use utterlane_desktop::{retention, transcription::JobResult};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let exe = std::env::var_os("UTTERLANE_RELEASE_FIXTURE_EXE")
        .expect("set the matching local desktop library test binary");
    let status = std::process::Command::new(exe)
        .args([
            "--exact",
            "--ignored",
            "recording::tracks::release::tests::crash_after_unlink_fixture",
        ])
        .env("UTTERLANE_RELEASE_TEST_ROOT", root)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(37));
    let remaining = root.join("capture-aux-1-meeting-101.ulc");
    let marker = root.join("capture-release-meeting-101.json");
    assert!(remaining.is_file() && marker.is_file());
    assert!(!root.join("capture-meeting-101.ulc").exists());
    let mut neighbor = PcmSink::new(root, "legacy").unwrap();
    neighbor
        .accept(
            InputFormat {
                sample_rate: 8000,
                channels: 1,
            },
            &[55, 66],
        )
        .unwrap();
    neighbor.finish().unwrap();
    let neighbor = root.join("capture-legacy.ulc");
    let original = fs::read(&neighbor).unwrap();
    // A missing result cannot authorize deletion, even though the cleanup checkpoint itself is intact.
    {
        let session = Session::open(root);
        session.until(|e| matches!(e, Update::Ready));
    }
    assert!(remaining.is_file() && marker.is_file());
    let policy = Settings::default().retention_policy();
    let job = JobStore::open(root)
        .unwrap()
        .enqueue_take_with_retention(
            "meeting-101",
            &EngineSelection {
                executable: root.join("engine"),
                model: root.join("model"),
                language: None,
                resources: Default::default(),
            },
            policy,
        )
        .unwrap();
    retention::publish_result(
        root,
        &job.id,
        policy,
        crate::history::now(),
        &JobResult {
            raw: "stored words".into(),
            corrected: "stored words".into(),
            recovery_warning: None,
        },
    )
    .unwrap();
    {
        let session = Session::open(root);
        session.until(|e| matches!(e, Update::Ready));
    }
    assert!(!remaining.exists() && !marker.exists());
    assert_eq!(fs::read(neighbor).unwrap(), original);
    assert_eq!(
        JobStore::open(root)
            .unwrap()
            .result(&job.id)
            .unwrap()
            .unwrap()
            .corrected,
        "stored words"
    );
}

struct NoopSpeakerBackend;
impl utterlane_desktop::live_speakers::backend::Backend for NoopSpeakerBackend {
    fn push(&mut self, _: &[i16]) -> std::io::Result<()> { Ok(()) }
    fn poll(&mut self) -> Vec<utterlane_desktop::live_speakers::backend::Observation> {
        Vec::new()
    }
    fn finish(&mut self) -> std::io::Result<()> { Ok(()) }
    fn cancel(&mut self) {}
}
struct NoopSpeakerFactory;
impl utterlane_desktop::live_speakers::backend::Factory for NoopSpeakerFactory {
    fn capabilities(&self) -> utterlane_desktop::live_speakers::backend::Capabilities {
        utterlane_desktop::live_speakers::backend::Capabilities {
            delivery: utterlane_desktop::live_speakers::backend::Delivery::Streaming,
            live_lag_frames: 256,
            final_lag_frames: 256,
        }
    }
    fn start(
        &self,
        _: &Path,
        _: local_asr::Cancellation,
    ) -> std::io::Result<Box<dyn utterlane_desktop::live_speakers::backend::Backend + Send>> {
        Ok(Box::new(NoopSpeakerBackend))
    }
}

struct FailingSpeakerFactory;
impl utterlane_desktop::live_speakers::backend::Factory for FailingSpeakerFactory {
    fn capabilities(&self) -> utterlane_desktop::live_speakers::backend::Capabilities {
        utterlane_desktop::live_speakers::backend::Capabilities {
            delivery: utterlane_desktop::live_speakers::backend::Delivery::Streaming,
            live_lag_frames: 159,
            final_lag_frames: 159,
        }
    }
    fn start(
        &self,
        _: &Path,
        _: local_asr::Cancellation,
    ) -> std::io::Result<Box<dyn utterlane_desktop::live_speakers::backend::Backend + Send>> {
        Err(std::io::Error::other("speaker backend unavailable"))
    }
}

struct SegmentedVoiceBackend {
    frames: usize,
    flushed: usize,
    channel: usize,
}

#[derive(Default)]
struct SegmentedVoiceFactory {
    next: std::sync::atomic::AtomicUsize,
}

impl utterlane_desktop::live_speakers::backend::Factory for SegmentedVoiceFactory {
    fn capabilities(&self) -> utterlane_desktop::live_speakers::backend::Capabilities {
        utterlane_desktop::live_speakers::backend::Capabilities {
            delivery: utterlane_desktop::live_speakers::backend::Delivery::Streaming,
            live_lag_frames: 159,
            final_lag_frames: 159,
        }
    }

    fn start(
        &self,
        _: &Path,
        _: local_asr::Cancellation,
    ) -> std::io::Result<Box<dyn utterlane_desktop::live_speakers::backend::Backend + Send>> {
        Ok(Box::new(SegmentedVoiceBackend {
            frames: 0,
            flushed: 0,
            channel: self.next.fetch_add(1, Ordering::SeqCst),
        }))
    }
}

impl utterlane_desktop::live_speakers::backend::Backend for SegmentedVoiceBackend {
    fn push(&mut self, pcm: &[i16]) -> std::io::Result<()> {
        self.frames += pcm.len();
        Ok(())
    }

    fn poll(&mut self) -> Vec<utterlane_desktop::live_speakers::backend::Observation> {
        let end = self.frames / 160;
        (std::mem::replace(&mut self.flushed, end)..end)
            .map(|_| {
                let mut row = [0.0; local_asr::speaker_stream::SPEAKER_CHANNELS];
                row[self.channel] = 0.95;
                row
            })
            .collect()
    }

    fn finish(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn cancel(&mut self) {}
}

#[test]
fn live_switch_persists_real_sink_segmented_labels_with_late_words_and_unlabelled_gaps() {
    use utterlane_desktop::{retention, transcription::JobResult};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let engine = root.join("fixture-crispasr.exe");
    let model = root.join("fixture.gguf");
    let speaker = root.join("speaker.gguf");
    fs::write(&engine, b"not executed by the fixture route").unwrap();
    fs::write(&model, b"not loaded by the fixture route").unwrap();
    fs::write(&speaker, b"not loaded by the fixture route").unwrap();
    Settings {
        engine: Some(engine),
        model: Some(model),
        keep_history: true,
        keep_audio: false,
        meeting_speaker_labels: true,
        auto_copy: false,
        auto_paste: false,
        ..Default::default()
    }
    .save(root)
    .unwrap();
    let session = Session::with_inputs(root, || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("mode changes must not deliver or copy text")
    });
    session.until(|event| matches!(event, Update::Ready));
    session
        .tx
        .send(Request::FixtureSpeakerFactory(Arc::new(SegmentedVoiceFactory::default())))
        .unwrap();
    session.tx.send(Request::SpeakerModel(Some(speaker))).unwrap();
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session
        .tx
        .send(Request::FixtureSinkRoute(
            released,
            drain,
            "segmented-fixture".into(),
        ))
        .unwrap();
    session
        .tx
        .send(Request::StartFrom(service::CaptureOrigin::Home))
        .unwrap();
    session.until(|event| match event {
        Update::FixtureCaptureOpened(id) => {
            assert_eq!(id, "segmented-fixture");
            true
        }
        _ => false,
    });
    session.until(|event| {
        matches!(event, Update::Capture { active: true, can_stop: true, mode, .. } if mode == "Dictation")
    });
    let mut generation = None;
    session.until(|event| match event {
        Update::CaptureGeneration(Some(value)) => {
            generation = Some(value);
            true
        }
        _ => false,
    });
    let generation = generation.unwrap();
    let switch = |mode: &str| {
        session.tx.send(Request::Mode(mode.into())).unwrap();
        let mode = mode.to_owned();
        session.until(|event| match event {
            Update::FixtureCaptureOpened(other) => panic!("mode switch restarted capture as {other}"),
            Update::CaptureGeneration(None) => panic!("mode switch stopped the take"),
            Update::CaptureGeneration(Some(other)) => {
                assert_eq!(other, generation);
                false
            }
            Update::Capture { active: true, can_stop: true, mode: current, .. } if current == mode => true,
            _ => false,
        });
    };
    // One second of pre-Meeting audio stays unlabelled.
    session.tx.send(Request::FixtureSinkAudio(16_000, 1)).unwrap();
    switch("Meeting");
    session.tx.send(Request::FixtureSinkAudio(16_000, 2)).unwrap();
    session
        .tx
        .send(Request::FixtureSinkWords(
            0,
            vec![
                (1_200, 1_400, "first".into()),
                (1_600, 1_800, " early".into()),
            ],
        ))
        .unwrap();
    switch("Notes");
    // The delayed word arrives only after an end-at-cutoff worker would finish.
    thread::sleep(Duration::from_millis(700));
    session
        .tx
        .send(Request::FixtureSinkWords(0, vec![(1_900, 1_990, " late".into())]))
        .unwrap();
    session.tx.send(Request::FixtureSinkAudio(16_000, 3)).unwrap();
    session
        .tx
        .send(Request::FixtureSinkWords(
            0,
            vec![
                (2_200, 2_400, " gap".into()),
                (2_600, 2_800, " bridge".into()),
            ],
        ))
        .unwrap();
    switch("Meeting");
    session.tx.send(Request::FixtureSinkAudio(16_000, 4)).unwrap();
    session
        .tx
        .send(Request::FixtureSinkWords(
            0,
            vec![
                (3_200, 3_400, " later".into()),
                (3_500, 3_700, " new".into()),
            ],
        ))
        .unwrap();
    switch("Notes");

    let raw = "first early late gap bridge later new";
    let policy = Settings {
        keep_history: true,
        keep_audio: false,
        ..Default::default()
    }
    .retention_policy();
    let store = JobStore::open(root).unwrap();
    let selection = EngineSelection {
        executable: root.join("unused-engine"),
        model: root.join("unused-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = store
        .enqueue_take_with_retention("segmented-fixture", &selection, policy)
        .unwrap();
    assert_eq!(job.id, "take-segmented-fixture");
    let plain = JobResult {
        raw: raw.into(),
        corrected: raw.into(),
        recovery_warning: None,
    };
    retention::publish_result(root, &job.id, policy, crate::history::now(), &plain).unwrap();
    session.tx.send(Request::Stop).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    done.send(()).unwrap();
    session.until(|event| {
        matches!(event, Update::Catalog { queue, .. } if queue.iter().any(|(id, _, _)| id == &job.id))
    });
    session
        .tx
        .send(Request::FixtureCompleted(job.id.clone(), plain.clone()))
        .unwrap();
    session.until(|event| match event {
        Update::SpeakerLabelingFinished { id, error } if id == job.id => {
            assert_eq!(error, None);
            true
        }
        Update::Notice(text) if text.contains("Speaker labels") || text.contains("speaker label") => panic!("{text}"),
        _ => false,
    });
    let labels = store.speaker_labels(&job.id, &plain).unwrap().unwrap();
    let labelled: Vec<_> = labels
        .iter()
        .map(|segment| (segment.speaker, segment.text.as_str()))
        .collect();
    assert_eq!(
        labelled,
        vec![
            (Some(1), "first early late"),
            (None, "gap bridge"),
            (Some(2), "later new"),
        ]
    );
    assert_eq!(store.list().unwrap().len(), 1, "no fresh relabel job was queued");
}

#[test]
fn switching_away_from_meeting_without_live_labels_clears_the_unavailable_caption() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let engine = root.join("fixture-crispasr.exe");
    let model = root.join("fixture.gguf");
    fs::write(&engine, b"not executed by the fixture route").unwrap();
    fs::write(&model, b"not loaded by the fixture route").unwrap();
    Settings {
        engine: Some(engine),
        model: Some(model),
        keep_history: true,
        keep_audio: false,
        meeting_speaker_labels: true,
        auto_copy: false,
        auto_paste: false,
        ..Default::default()
    }
    .save(root)
    .unwrap();
    let session = Session::with_inputs(root, || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("mode changes must not deliver or copy text")
    });
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::Mode("Meeting".into())).unwrap();
    session.until(|event| matches!(event, Update::Capture { mode, .. } if mode == "Meeting"));
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session.tx.send(Request::FixtureRoute(released, drain, None)).unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
    session.until(|event| matches!(event, Update::FixtureCaptureOpened(_)));
    session.until(|event| matches!(event, Update::HudSpeakerCaption(Some(text)) if text == "Speaker labels unavailable"));
    session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, mode, .. } if mode == "Meeting"));
    let mut generation = None;
    session.until(|event| match event {
        Update::CaptureGeneration(Some(value)) => {
            generation = Some(value);
            true
        }
        _ => false,
    });
    session.tx.send(Request::Mode("Notes".into())).unwrap();
    session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, mode, .. } if mode == "Notes"));
    session.until(|event| {
        assert!(
            !matches!(&event, Update::HudSpeakerCaption(Some(text)) if text == "Speaker labels unavailable"),
            "the unavailable caption belongs only to an active Meeting session"
        );
        matches!(event, Update::HudSpeakerCaption(None))
    });
    session.tx.send(Request::CancelTake { generation: generation.unwrap() }).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    done.send(()).unwrap();
}

#[test]
fn live_mode_switch_keeps_one_capture_and_announces_labels_from_the_switch_instant() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let engine = root.join("fixture-crispasr.exe");
    let model = root.join("fixture.gguf");
    fs::write(&engine, b"not executed by the fixture route").unwrap();
    fs::write(&model, b"not loaded by the fixture route").unwrap();
    let speaker = root.join("speaker.gguf");
    fs::write(&speaker, b"not loaded by the fixture route").unwrap();
    Settings {
        engine: Some(engine),
        model: Some(model),
        meeting_speaker_labels: true,
        auto_copy: false,
        auto_paste: false,
        ..Default::default()
    }
    .save(root)
    .unwrap();
    let session = Session::with_inputs(root, || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("mode changes must not deliver or copy text")
    });
    session.until(|event| matches!(event, Update::Ready));
    session
        .tx
        .send(Request::FixtureSpeakerFactory(Arc::new(NoopSpeakerFactory)))
        .unwrap();
    session.tx.send(Request::SpeakerModel(Some(speaker))).unwrap();
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session.tx.send(Request::FixtureRoute(released, drain, None)).unwrap();
    session
        .tx
        .send(Request::StartFrom(service::CaptureOrigin::Home))
        .unwrap();
    let mut take = None;
    session.until(|event| match event {
        Update::FixtureCaptureOpened(id) => {
            assert!(id.starts_with("dictation-v2-"));
            take = Some(id);
            true
        }
        _ => false,
    });
    let take = take.unwrap();
    session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, mode, .. } if mode == "Dictation"));
    let mut generation = None;
    session.until(|event| match event {
        Update::CaptureGeneration(Some(value)) => {
            generation = Some(value);
            true
        }
        _ => false,
    });
    let generation = generation.unwrap();
    let switch = |mode: &str| {
        session.tx.send(Request::Mode(mode.into())).unwrap();
        let mode = mode.to_owned();
        session.until(|event| match event {
            Update::FixtureCaptureOpened(other) => panic!("mode switch restarted capture as {other}"),
            Update::CaptureGeneration(None) => panic!("mode switch stopped the take"),
            Update::CaptureGeneration(Some(other)) => {
                assert_eq!(other, generation);
                false
            }
            Update::Capture { active: true, can_stop: true, mode: current, .. } if current == mode => true,
            _ => false,
        });
    };
    switch("Notes");
    switch("Meeting");
    // Entering Meeting starts supervised live labeling only from this instant.
    session.until(|event| matches!(event, Update::HudSpeakerCaption(Some(text))
        if text.contains("Speaker labels from 0:00")
            && text.contains("earlier words stay unlabelled")));
    switch("Agentic");
    session.until(|event| matches!(event, Update::HudSpeakerCaption(Some(text))
        if text.contains("Speaker labels stopped")
            && text.contains("earlier labels kept")));
    // Future setting/model changes during capture must not rewrite the active take's
    // frozen Meeting labeling policy or the verified speaker model chosen at Start.
    session
        .tx
        .send(Request::CapturePreference(
            crate::service::capture_preferences::CapturePreference::MeetingSpeakerLabels(false),
        ))
        .unwrap();
    session.tx.send(Request::SpeakerModel(None)).unwrap();
    session.tx.send(Request::RefreshInputs).unwrap();
    session.until(|event| matches!(event, Update::Inputs(_)));
    switch("Meeting");
    session.until(|event| matches!(event, Update::HudSpeakerCaption(Some(text))
        if text.contains("Speaker labels from 0:00")));
    // Lecture remains disabled while this take is capturing.
    session.tx.send(Request::Mode("Lecture".into())).unwrap();
    session.until(|event| matches!(event, Update::Notice(text)
        if text.contains("Stop recording first to switch to Lecture")));
    switch("Notes");
    assert!(take.starts_with("dictation-v2-"));
    assert!(release.try_recv().is_err(), "mode switches must not release the input");
    // Clean up the fixture capture through the explicit cancel path.
    session.tx.send(Request::CancelTake { generation }).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    done.send(()).unwrap();
    assert!(JobStore::open(root).unwrap().list().unwrap().is_empty());
}

#[test]
fn hud_cancel_request_discards_only_the_matching_take_without_history_or_results() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let engine = root.join("fixture-crispasr.exe");
    let model = root.join("fixture.gguf");
    fs::write(&engine, b"not executed by the fixture route").unwrap();
    fs::write(&model, b"not loaded by the fixture route").unwrap();
    Settings {
        engine: Some(engine),
        model: Some(model),
        auto_copy: true,
        auto_paste: false,
        ..Default::default()
    }
    .save(root)
    .unwrap();
    let session = Session::with_inputs(root, || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("cancelled take must not copy or paste text")
    });
    session.until(|event| matches!(event, Update::Ready));
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session.tx.send(Request::FixtureRoute(released, drain, None)).unwrap();
    session
        .tx
        .send(Request::StartFrom(service::CaptureOrigin::Home))
        .unwrap();
    session.until(|event| matches!(event, Update::FixtureCaptureOpened(_)));
    session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, .. }));
    let mut generation = None;
    session.until(|event| match event {
        Update::CaptureGeneration(Some(value)) => {
            generation = Some(value);
            true
        }
        _ => false,
    });
    let generation = generation.unwrap();
    session.tx.send(Request::CancelTake { generation: generation.wrapping_add(1) }).unwrap();
    session.tx.send(Request::RefreshInputs).unwrap();
    session.until(|event| matches!(event, Update::Inputs(_)));
    assert!(release.try_recv().is_err(), "a stale cancel cannot stop the active take");
    session.tx.send(Request::RefreshInputs).unwrap();
    session.until(|event| matches!(event, Update::Inputs(_)));
    assert!(release.try_recv().is_err(), "the take stays active after its stale cancel");
    session.tx.send(Request::CancelTake { generation }).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    done.send(()).unwrap();
    session.tx.send(Request::RefreshInputs).unwrap();
    session.until(|event| matches!(event, Update::Inputs(_)));
    assert!(recording::discover(root).unwrap().is_empty());
    assert!(JobStore::open(root).unwrap().list().unwrap().is_empty());
}


#[test]
fn automatic_live_speaker_start_failure_degrades_without_fresh_job_or_restart_retry() {
    use utterlane_desktop::{retention, transcription::{JobResult, SpeakerIntent}};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let engine = root.join("missing-crispasr.exe");
    let model = root.join("fixture.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let speaker = root.join("speaker.gguf");
    fs::write(&speaker, b"GGUF").unwrap();
    let settings = Settings {
        engine: Some(engine),
        model: Some(model),
        keep_history: true,
        keep_audio: false,
        meeting_speaker_labels: true,
        auto_copy: false,
        auto_paste: false,
        ..Default::default()
    };
    settings.save(root).unwrap();
    let selection = EngineSelection {
        executable: settings.engine.clone().unwrap(),
        model: settings.model.clone().unwrap(),
        language: None,
        resources: Default::default(),
    };
    let policy = settings.retention_policy();
    let take = "meeting-v2-90";
    utterlane_desktop::recording::tracks::release::synthetic_stopped_take(root, take, policy);
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_streamed_take(take, &selection, policy).unwrap();
    let plain = JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(root, &job.id, policy, crate::history::now(), &plain).unwrap();
    complete_synthetic_release(root, take);

    let session = Session::with_inputs(root, || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("speaker degradation must not deliver text")
    });
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::SpeakerModel(Some(speaker.clone()))).unwrap();
    session.tx.send(Request::FixtureSpeakerUnavailable).unwrap();
    session.tx.send(Request::Mode("Meeting".into())).unwrap();
    session.until(|event| matches!(event, Update::Capture { mode, .. } if mode == "Meeting"));
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session.tx.send(Request::FixtureSinkRoute(released, drain, take.into())).unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
    session.until(|event| matches!(event, Update::FixtureCaptureOpened(id) if id == take));
    session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, .. }));
    let mut generation = None;
    session.until(|event| match event {
        Update::CaptureGeneration(Some(value)) => { generation = Some(value); true }
        _ => false,
    });
    session.tx.send(Request::FixtureCompleted(job.id.clone(), plain.clone())).unwrap();
    session.until(|event| match event {
        Update::SpeakerLabelingFinished { id, error: Some(reason) } if id == job.id => {
            assert!(reason.contains("live speaker labeling did not start"), "{reason}");
            assert!(reason.contains("Plain transcription is independent"), "{reason}");
            true
        }
        _ => false,
    });
    assert_eq!(store.list().unwrap().len(), 1, "automatic fallback must not create a fresh speech job");
    assert!(store.speaker_intent(&job.id).unwrap().is_none());
    assert_eq!(store.result(&job.id).unwrap(), Some(plain.clone()));
    session.tx.send(Request::CancelTake { generation: generation.unwrap() }).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    done.send(()).unwrap();
    drop(session);

    // A pre-existing automatic intent must also degrade after restart, never queue a fresh pass.
    store.save_speaker_intent(&job.id, &SpeakerIntent::Automatic(speaker)).unwrap();
    let reopened = Session::with_inputs(root, || Ok(vec![]), |_| panic!("restart must not deliver text"));
    let mut notice = None;
    reopened.until(|event| match event {
        Update::Notice(text) if text.contains("automatic live speaker labeling had no timed evidence") => {
            notice = Some(text);
            false
        }
        Update::SpeakerLabelingFinished { id, .. } if id == job.id => true,
        Update::Ready => true,
        _ => false,
    });
    assert!(notice.is_some(), "restart must explain automatic speaker degradation");
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(store.speaker_intent(&job.id).unwrap().is_none());
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
}

#[test]
fn automatic_live_speaker_worker_failure_never_creates_a_fresh_job() {
    use utterlane_desktop::{retention, transcription::JobResult};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let engine = root.join("missing-crispasr.exe");
    let model = root.join("fixture.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let speaker = root.join("speaker.gguf");
    fs::write(&speaker, b"GGUF").unwrap();
    let settings = Settings {
        engine: Some(engine),
        model: Some(model),
        keep_history: true,
        keep_audio: false,
        meeting_speaker_labels: true,
        auto_copy: false,
        auto_paste: false,
        ..Default::default()
    };
    settings.save(root).unwrap();
    let selection = EngineSelection {
        executable: settings.engine.clone().unwrap(),
        model: settings.model.clone().unwrap(),
        language: None,
        resources: Default::default(),
    };
    let policy = settings.retention_policy();
    let take = "meeting-v2-91";
    utterlane_desktop::recording::tracks::release::synthetic_stopped_take(root, take, policy);
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_streamed_take(take, &selection, policy).unwrap();
    let plain = JobResult { raw: "Keep me".into(), corrected: "Keep me".into(), recovery_warning: None };
    retention::publish_result(root, &job.id, policy, crate::history::now(), &plain).unwrap();
    complete_synthetic_release(root, take);

    let session = Session::with_inputs(root, || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("speaker failure must not deliver text")
    });
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::SpeakerModel(Some(speaker))).unwrap();
    session.tx.send(Request::FixtureSpeakerFactory(Arc::new(FailingSpeakerFactory))).unwrap();
    session.tx.send(Request::Mode("Meeting".into())).unwrap();
    session.until(|event| matches!(event, Update::Capture { mode, .. } if mode == "Meeting"));
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session.tx.send(Request::FixtureSinkRoute(released, drain, take.into())).unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
    session.until(|event| matches!(event, Update::FixtureCaptureOpened(id) if id == take));
    session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, .. }));
    let mut generation = None;
    session.until(|event| match event {
        Update::CaptureGeneration(Some(value)) => { generation = Some(value); true }
        _ => false,
    });
    session.tx.send(Request::FixtureCompleted(job.id.clone(), plain.clone())).unwrap();
    session.tx.send(Request::CancelTake { generation: generation.unwrap() }).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    session.until(|event| matches!(event, Update::CaptureGeneration(None)));
    done.send(()).unwrap();
    session.until(|event| match event {
        Update::SpeakerLabelingFinished { id, error: Some(reason) } if id == job.id => {
            assert!(reason.contains("speaker labels unavailable") || reason.contains("speaker labels require"), "{reason}");
            true
        }
        _ => false,
    });
    assert_eq!(store.list().unwrap().len(), 1, "live speaker worker failure must not start a fresh speech pass");
    assert!(store.speaker_intent(&job.id).unwrap().is_none());
    assert_eq!(store.result(&job.id).unwrap(), Some(plain));
}


#[test]
fn stop_surfaces_persisted_live_warning_and_creates_no_replay_job() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let model = root.join("fixture.gguf");
    fs::write(&model, b"GGUF").unwrap();
    Settings {
        engine: Some(root.join("missing-crispasr.exe")),
        model: Some(model),
        keep_history: true,
        keep_audio: false,
        auto_copy: false,
        auto_paste: false,
        ..Default::default()
    }
    .save(root)
    .unwrap();
    let session = Session::with_inputs(root, || Ok(vec!["Fixture mic".into()]), |_| {
        panic!("live warning must not deliver text")
    });
    session.until(|event| matches!(event, Update::Ready));
    let take = "dictation-v2-live-warning";
    let (released, release) = mpsc::channel();
    let (done, drain) = mpsc::channel();
    session.tx.send(Request::FixtureSinkRoute(released, drain, take.into())).unwrap();
    session.tx.send(Request::StartFrom(service::CaptureOrigin::Home)).unwrap();
    session.until(|event| matches!(event, Update::FixtureCaptureOpened(id) if id == take));
    session.until(|event| matches!(event, Update::Capture { active: true, can_stop: true, .. }));
    let warning = "Live recognition failed: Decode a timed speech window: resident speech worker reported an error. Committed words were kept without replaying saved audio.";
    fs::write(
        root.join(format!("capture-live-warning-{take}.json")),
        serde_json::to_vec(&serde_json::json!({"version": 1, "warning": warning})).unwrap(),
    )
    .unwrap();
    session.tx.send(Request::FixtureSinkAudio(16_000, 1200)).unwrap();
    session.tx.send(Request::Stop).unwrap();
    release.recv_timeout(Duration::from_secs(2)).unwrap();
    done.send(()).unwrap();
    session.until(|event| matches!(event, Update::Notice(text) if text == warning));
    assert!(
        JobStore::open(root).unwrap().list().unwrap().is_empty(),
        "a live failure warning must not enqueue a saved-audio replay job"
    );
}


#[test]
fn explicit_gui_transcribe_recovers_interrupted_streamed_take() {
    use utterlane_desktop::recording::PcmSink;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let _cfg = configure_synthetic_frame_counter(root);
    let take = "meeting-v2-93";
    {
        let mut sink = PcmSink::new(root, take).unwrap();
        sink.accept(
            InputFormat { channels: 1, sample_rate: 16_000 },
            &[234; 4096],
        )
        .unwrap();
        // Drop without finish: the live journal is interrupted.
    }
    let group = root.join(format!("trackset-{take}"));
    fs::create_dir_all(&group).unwrap();
    let receipt = serde_json::json!({
        "version": 2,
        "take_id": take,
        "started_unix_ms": 1,
        "language": null,
        "streamed_live": true,
        "retention": {
            "text": "OneHour",
            "audio": null,
            "import_max_seconds": null,
            "import_max_mb": null
        },
        "tracks": [{"journal_id": take, "source": {"Input": null}}]
    });
    fs::write(group.join("routes.json"), serde_json::to_vec(&receipt).unwrap()).unwrap();

    let session = Session::open(root);
    let mut ready = false;
    let mut recovery = false;
    while !(ready && recovery) {
        let event = session.events.recv_timeout(Duration::from_secs(3)).expect("recovery event");
        match event {
            Update::Ready => ready = true,
            Update::Recovery { id, can_transcribe: true, busy: false, .. } if id == take => {
                recovery = true;
            }
            _ => {}
        }
    }
    session.tx.send(Request::Transcribe(take.into())).unwrap();
    let job = format!("take-{take}");
    session.expect_recognition(
        "interrupted streamed take explicit recovery",
        |id| id == job,
        |event| {
            matches!(event, Update::Catalog { queue, .. }
                if queue.iter().any(|row| row.0 == job && row.2.starts_with("Completed")))
            .then_some(())
        },
    );
    let result = JobStore::open(root)
        .unwrap()
        .result(&job)
        .unwrap()
        .expect("explicit recovery must publish a result");
    assert!(
        result.corrected.contains("4096 frames ending in 234"),
        "explicit GUI recovery must decode the interrupted saved audio: {result:?}"
    );
    assert!(
        result
            .recovery_warning
            .as_deref()
            .is_some_and(|warning| warning.contains("Transcribed an interrupted take")),
        "{result:?}"
    );
    assert!(
        result
            .recovery_warning
            .as_deref()
            .is_none_or(|warning| !warning.contains("not replayed")),
        "{result:?}"
    );
}


fn history_root_with_audio(root: &Path, takes: &[&str]) -> (EngineSelection, Vec<(String, String)>) {
    use utterlane_desktop::{recording::tracks::release, retention::{AudioFormat, RetentionWindow}, vocabulary::Vocabulary};
    let cfg = configure_synthetic_frame_counter(root);
    let settings = Settings {
        engine: Some(cfg.executable.clone()),
        model: Some(cfg.model.clone()),
        keep_history: true,
        keep_audio: true,
        text_retention: RetentionWindow::OneHour,
        audio_retention: RetentionWindow::OneHour,
        audio_format: AudioFormat::Wav,
        ..Default::default()
    };
    let policy = settings.retention_policy();
    settings.save(root).unwrap();
    let store = JobStore::open(root).unwrap();
    let vocabulary = Vocabulary::new(&[]).unwrap();
    let mut jobs = Vec::new();
    for take in takes {
        release::synthetic_stopped_take(root, take, policy);
        let job = store.enqueue_take_with_retention(take, &cfg, policy).unwrap();
        let text = store.run(&job.id, &vocabulary).unwrap().corrected;
        assert_eq!(crate::history::archive_audio(root, &job.id, take).stored, [0]);
        jobs.push((job.id, text));
    }
    (cfg, jobs)
}

fn start_retranscription(session: &Session, root_id: &str, transcript_id: &str) -> String {
    start_retranscription_model(session, root_id, transcript_id, false)
}

fn start_retranscription_model(
    session: &Session,
    root_id: &str,
    transcript_id: &str,
    use_current_model: bool,
) -> String {
    session.tx.send(Request::Retranscribe {
        id: root_id.to_owned(),
        transcript_id: transcript_id.to_owned(),
        use_current_model,
    }).unwrap();
    session.expect_recognition(
        "linked transcript version",
        |id| id != root_id,
        |event| match event {
            Update::RetranscriptionFinished { id, version_id, result: Ok(()) }
                if id == root_id && version_id != root_id => Some(version_id.clone()),
            Update::RetranscriptionFinished { id, result: Err(error), .. } if id == root_id => {
                panic!("re-transcription failed: {error}")
            }
            _ => None,
        },
    )
}

#[test]
fn history_pins_audio_and_transcript_independently_and_unpins_with_a_fresh_countdown() {
    use utterlane_desktop::retention;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_cfg, jobs) = history_root_with_audio(root, &["dictation-v2-601"]);
    let (job, text) = jobs[0].clone();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::OpenWorkspaceResult {
        id: job.clone(), queued: false, request_id: 31,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(31), id, transcript_id, text: opened, .. }
            if id == job && transcript_id == job && opened == text));
    session.until(|event| matches!(event,
        Update::HistoryAudio {
            id, transcript_id, versions, tracks, text_pinned: false, audio_pinned: false,
            original_model, current_model: Some(current), ..
        } if id == job && transcript_id == job && tracks == &[0]
            && versions.len() == 1 && versions[0].label.starts_with("Original")
            && original_model == "count-frames" && current == "count-frames"));

    session.tx.send(Request::SetPinned {
        id: job.clone(), transcript_id: job.clone(), target: service::HistoryPinTarget::Audio, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id, transcript_id, text_pinned: false, audio_pinned: true, result: Ok(message), .. }
            if id == job && transcript_id == job && message.contains("Audio pinned")));
    let status = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_pinned && !status.text_pinned && status.audio_tracks == [0]);
    assert!(status.next_expiry.is_some(), "the independent transcript countdown remains active");

    session.tx.send(Request::SetPinned {
        id: job.clone(), transcript_id: job.clone(), target: service::HistoryPinTarget::Transcript, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id, transcript_id, text_pinned: true, audio_pinned: true, result: Ok(message), .. }
            if id == job && transcript_id == job && message.contains("Transcript pinned")));
    let status = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_pinned && status.text_pinned);
    assert_eq!(status.next_expiry, None);
    session.tx.send(Request::SearchLibrary {
        request_id: 32, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 32, rows, .. }
            if rows.len() == 1 && rows[0].0 == job && rows[0].2.starts_with("Pinned · ")));

    let before_unpin = crate::history::now();
    session.tx.send(Request::SetPinned {
        id: job.clone(), transcript_id: job.clone(), target: service::HistoryPinTarget::Both, pinned: false,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id, transcript_id, text_pinned: false, audio_pinned: false, result: Ok(message), .. }
            if id == job && transcript_id == job && message.contains("Unpinned")));
    let after_unpin = crate::history::now();
    let status = retention::status(root, &job, after_unpin).unwrap().unwrap();
    assert!(!status.audio_pinned && !status.text_pinned);
    let deadline = status.next_expiry.expect("unpinning starts a fresh countdown");
    assert!(deadline >= before_unpin + 3600 && deadline <= after_unpin + 3600,
        "fresh one-hour countdown must start at unpin: {deadline}, {before_unpin}..={after_unpin}");
    assert_eq!(status.audio_tracks, [0]);
    session.tx.send(Request::SearchLibrary {
        request_id: 33, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 33, rows, .. }
            if rows.len() == 1 && rows[0].0 == job && !rows[0].2.starts_with("Pinned")));
}

#[test]
fn retranscription_keeps_original_as_a_linked_version_and_selects_the_newest() {
    use utterlane_desktop::retention;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (cfg, jobs) = history_root_with_audio(root, &["dictation-v2-602"]);
    let (job, text) = jobs[0].clone();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));

    let version = start_retranscription(&session, &job, &job);
    let store = JobStore::open(root).unwrap();
    assert_eq!(store.result(&job).unwrap().unwrap().corrected, text);
    assert_eq!(store.result(&version).unwrap().unwrap().corrected, text);
    let child = store.get(&version).unwrap();
    assert_eq!(child.audio_parent.as_deref(), Some(job.as_str()));
    assert_eq!(child.selection, cfg);
    assert_eq!(child.retention.and_then(|policy| policy.text), Some(retention::RetentionWindow::OneHour));

    session.tx.send(Request::SearchLibrary {
        request_id: 41, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 41, rows, .. }
            if rows.len() == 1 && rows[0].0 == job && rows.iter().all(|row| row.0 != version)));

    session.tx.send(Request::SearchHistory {
        request_id: 44, query: String::new(), offset: 0, limit: 10, imports_only: false,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 44, rows, .. }
            if rows.len() == 1 && rows[0].0 == version));
    session.tx.send(Request::PickTranscript { request_id: 45, id: version.clone() }).unwrap();
    session.until(|event| matches!(event,
        Update::PickedTranscript { request_id: 45, id, result: Ok(selected) }
            if id == version && selected == text));

    session.tx.send(Request::OpenWorkspaceResult {
        id: job.clone(), queued: false, request_id: 42,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(42), id, transcript_id, text: opened, .. }
            if id == job && transcript_id == version && opened == text));
    session.until(|event| matches!(event,
        Update::HistoryAudio { id, transcript_id, versions, tracks, .. }
            if id == job && transcript_id == version && tracks == &[0]
                && versions.len() == 2
                && versions[0].id == version && versions[0].label.starts_with("Version 2")
                && versions[1].id == job && versions[1].label.starts_with("Original")));

    session.tx.send(Request::OpenVersion {
        id: job.clone(), transcript_id: job.clone(), request_id: 43,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(43), id, transcript_id, text: opened, .. }
            if id == job && transcript_id == job && opened == text));
    session.until(|event| matches!(event,
        Update::HistoryAudio { id, transcript_id, versions, .. }
            if id == job && transcript_id == job
                && versions.len() == 2 && versions[0].id == version && versions[1].id == job));

    let exported = root.join("selected-original.txt");
    session.tx.send(Request::Export(job.clone(), exported.clone())).unwrap();
    session.until(|event| matches!(event, Update::Notice(message) if message.starts_with("Transcript saved to")));
    assert_eq!(fs::read_to_string(&exported).unwrap(), text);
    let exported = root.join("selected-version.txt");
    session.tx.send(Request::Export(version.clone(), exported.clone())).unwrap();
    session.until(|event| matches!(event, Update::Notice(message) if message.starts_with("Transcript saved to")));
    assert_eq!(fs::read_to_string(&exported).unwrap(), text);

    session.tx.send(Request::SetPinned {
        id: job.clone(), transcript_id: version.clone(), target: service::HistoryPinTarget::Transcript, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id, transcript_id, text_pinned: true, audio_pinned: false, versions, result: Ok(_), .. }
            if id == job && transcript_id == version
                && versions.len() == 2 && versions[0].id == version && versions[0].text_pinned && !versions[1].text_pinned));
    assert!(!retention::status(root, &job, crate::history::now()).unwrap().unwrap().text_pinned);
    assert!(retention::status(root, &version, crate::history::now()).unwrap().unwrap().text_pinned);
    assert_eq!(store.result(&version).unwrap().unwrap().corrected, text);
}

#[test]
fn history_delete_scopes_preserve_unselected_versions_and_remove_confirmed_assets() {
    use utterlane_desktop::retention;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_cfg, jobs) = history_root_with_audio(root, &["dictation-v2-603"]);
    let (job, text) = jobs[0].clone();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    let version = start_retranscription(&session, &job, &job);

    session.tx.send(Request::SetPinned {
        id: job.clone(), transcript_id: job.clone(), target: service::HistoryPinTarget::Both, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event, Update::Pinned { id, audio_pinned: true, text_pinned: true, result: Ok(_), .. } if id == job));

    session.tx.send(Request::DeleteHistory {
        id: job.clone(), transcript_id: version.clone(), scope: service::HistoryDeleteScope::Audio,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted { id, scope: service::HistoryDeleteScope::Audio, versions, has_audio: false, result: Ok(message) }
            if id == job && versions.len() == 2 && message.contains("Audio")));
    let status = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_tracks.is_empty() && !status.audio_pinned);
    assert!(status.has_text && status.text_pinned, "audio deletion leaves a pinned transcript intact");
    assert_eq!(store_result(root, &job), Some(text.clone()));
    assert_eq!(store_result(root, &version), Some(text.clone()));

    session.tx.send(Request::DeleteHistory {
        id: job.clone(), transcript_id: version.clone(), scope: service::HistoryDeleteScope::Transcript,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted { id, scope: service::HistoryDeleteScope::Transcript, versions, has_audio: false, result: Ok(_) }
            if id == job && versions.len() == 1 && versions[0].id == job));
    assert_eq!(store_result(root, &version), None);
    assert_eq!(store_result(root, &job), Some(text));
    session.tx.send(Request::SearchLibrary {
        request_id: 51, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 51, rows, .. } if rows.len() == 1 && rows[0].0 == job));

    session.tx.send(Request::DeleteHistory {
        id: job.clone(), transcript_id: job.clone(), scope: service::HistoryDeleteScope::AllTranscripts,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted { id, scope: service::HistoryDeleteScope::AllTranscripts, versions, has_audio: false, result: Ok(_) }
            if id == job && versions.is_empty()));
    assert_eq!(store_result(root, &job), None);
    assert_eq!(store_result(root, &version), None);
    session.tx.send(Request::SearchLibrary {
        request_id: 52, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 52, rows, .. } if rows.is_empty()));
}

#[test]
fn combined_history_deletions_remove_audio_even_when_pinned_and_keep_other_versions() {
    use utterlane_desktop::retention;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_cfg, jobs) = history_root_with_audio(root, &["dictation-v2-604", "dictation-v2-605"]);
    let (first, first_text) = jobs[0].clone();
    let (second, second_text) = jobs[1].clone();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));

    let first_version = start_retranscription(&session, &first, &first);
    session.tx.send(Request::SetPinned {
        id: first.clone(), transcript_id: first.clone(), target: service::HistoryPinTarget::Both, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event, Update::Pinned { id, audio_pinned: true, text_pinned: true, result: Ok(_), .. } if id == first));
    session.tx.send(Request::SetPinned {
        id: first.clone(), transcript_id: first_version.clone(), target: service::HistoryPinTarget::Transcript, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event, Update::Pinned { id, transcript_id, text_pinned: true, result: Ok(_), .. }
        if id == first && transcript_id == first_version));

    session.tx.send(Request::DeleteHistory {
        id: first.clone(), transcript_id: first_version.clone(), scope: service::HistoryDeleteScope::AudioAndTranscript,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted { id, scope: service::HistoryDeleteScope::AudioAndTranscript, versions, has_audio: false, result: Ok(_) }
            if id == first && versions.len() == 1 && versions[0].id == first));
    let status = retention::status(root, &first, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_tracks.is_empty());
    assert!(status.has_text && status.text_pinned);
    assert_eq!(store_result(root, &first), Some(first_text));
    assert_eq!(store_result(root, &first_version), None);

    let second_version = start_retranscription(&session, &second, &second);
    session.tx.send(Request::SetPinned {
        id: second.clone(), transcript_id: second.clone(), target: service::HistoryPinTarget::Both, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event, Update::Pinned { id, audio_pinned: true, text_pinned: true, result: Ok(_), .. } if id == second));
    session.tx.send(Request::DeleteHistory {
        id: second.clone(), transcript_id: second_version.clone(), scope: service::HistoryDeleteScope::AudioAndAllTranscripts,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted { id, scope: service::HistoryDeleteScope::AudioAndAllTranscripts, versions, has_audio: false, result: Ok(_) }
            if id == second && versions.is_empty()));
    assert_eq!(store_result(root, &second), None);
    assert_eq!(store_result(root, &second_version), None);
    let status = retention::status(root, &second, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_tracks.is_empty() && !status.has_text);
    assert_ne!(second_text, "");
}

fn store_result(root: &Path, id: &str) -> Option<String> {
    JobStore::open(root).unwrap().result(id).unwrap().map(|result| result.corrected)
}

#[test]
fn retranscription_with_current_model_uses_the_selected_settings_model() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (cfg, jobs) = history_root_with_audio(root, &["dictation-v2-606"]);
    let (job, text) = jobs[0].clone();
    let current_model = root.join("count-import.gguf");
    fs::write(&current_model, b"GGUF").unwrap();
    let mut settings = Settings::load(root).unwrap();
    settings.model = Some(current_model.clone());
    settings.save(root).unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    let version = start_retranscription_model(&session, &job, &job, true);
    let store = JobStore::open(root).unwrap();
    let child = store.get(&version).unwrap();
    assert_eq!(child.selection.model, current_model);
    assert_eq!(child.selection.executable, cfg.executable);
    assert_eq!(store.result(&version).unwrap().unwrap().corrected, text);
    session.tx.send(Request::OpenWorkspaceResult {
        id: job.clone(), queued: false, request_id: 61,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(61), id, transcript_id, .. }
            if id == job && transcript_id == version));
    session.until(|event| matches!(event,
        Update::HistoryAudio { id, transcript_id, original_model, current_model: Some(current), .. }
            if id == job && transcript_id == version
                && original_model == "count-frames" && current == "count-import"));
}

#[test]
fn pending_retranscription_resumes_after_relaunch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (cfg, jobs) = history_root_with_audio(root, &["dictation-v2-607"]);
    let (job, text) = jobs[0].clone();
    let policy = Settings::load(root).unwrap().retention_policy();
    let store = JobStore::open(root).unwrap();
    let pending = store
        .enqueue_retranscription(&job, &cfg, policy)
        .unwrap();
    assert_eq!(
        store.get(&pending.id).unwrap().status,
        utterlane_desktop::transcription::JobStatus::Pending
    );

    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    let version = session.expect_recognition(
        "resumed linked transcript version",
        |id| id == pending.id,
        |event| match event {
            Update::RetranscriptionFinished { id, version_id, result: Ok(()) }
                if id == job.as_str() && version_id == pending.id.as_str() => Some(version_id.clone()),
            Update::RetranscriptionFinished { id, result: Err(error), .. } if id == job.as_str() => {
                panic!("resumed re-transcription failed: {error}")
            }
            _ => None,
        },
    );
    let store = JobStore::open(root).unwrap();
    assert_eq!(store.result(&version).unwrap().unwrap().corrected, text);
    assert_eq!(store.result(&job).unwrap().unwrap().corrected, text);
    assert_eq!(store.get(&version).unwrap().audio_parent.as_deref(), Some(job.as_str()));
}

#[test]
fn import_retranscription_and_deletion_preserve_the_external_original() {
    use utterlane_desktop::{recording, transcription::JobSource, vocabulary::Vocabulary};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let cfg = configure_synthetic_frame_counter(root);
    let settings = Settings {
        engine: Some(cfg.executable.clone()),
        model: Some(cfg.model.clone()),
        keep_history: true,
        keep_audio: false,
        ..Default::default()
    };
    let policy = settings.retention_policy();
    assert!(policy.text.is_some());
    settings.save(root).unwrap();
    let mut sink = PcmSink::new(root, "source-import").unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &[4321; 320]).unwrap();
    sink.finish().unwrap();
    let input = root.join("original-recording.wav");
    recording::export_wav(root, "source-import", &input).unwrap();
    let original_bytes = fs::read(&input).unwrap();
    let store = JobStore::open(root).unwrap();
    let job = store.enqueue_file_with_retention(&input, &cfg, policy).unwrap();
    let first = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert!(first.corrected.contains("320 frames"), "{}", first.corrected);
    let source_path = match store.get(&job.id).unwrap().source {
        JobSource::File(path) => path,
        other => panic!("unexpected source: {other:?}"),
    };
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    let version = start_retranscription(&session, &job.id, &job.id);
    let store = JobStore::open(root).unwrap();
    assert_eq!(fs::read(&source_path).unwrap(), original_bytes);
    assert_eq!(store.result(&job.id).unwrap().unwrap().corrected, first.corrected);
    assert_eq!(store.result(&version).unwrap().unwrap().corrected, first.corrected);
    assert_eq!(store.get(&version).unwrap().selection, cfg);
    assert!(matches!(store.get(&version).unwrap().source, JobSource::File(path) if path == source_path));

    session.tx.send(Request::OpenWorkspaceResult {
        id: job.id.clone(), queued: false, request_id: 71,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(71), id, transcript_id, original: Some(original), .. }
            if id == job.id && transcript_id == version
                && original.available && original.reference.path() == source_path));
    session.tx.send(Request::DeleteHistory {
        id: job.id.clone(), transcript_id: version.clone(), scope: service::HistoryDeleteScope::AllTranscripts,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted { id, scope: service::HistoryDeleteScope::AllTranscripts, versions, has_audio: false, result: Ok(_) }
            if id == job.id && versions.is_empty()));
    assert_eq!(fs::read(&source_path).unwrap(), original_bytes,
        "deleting History transcripts must never delete the external original import");
    assert_eq!(store_result(root, &job.id), None);
    assert_eq!(store_result(root, &version), None);
}

#[test]
fn failed_import_retranscription_child_does_not_shadow_reimport() {
    use utterlane_desktop::{
        retention,
        transcription::{JobResult, JobStatus},
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let working = configure_synthetic_frame_counter(root);
    let mut sink = PcmSink::new(root, "source-import-retry").unwrap();
    sink.accept(InputFormat { channels: 1, sample_rate: 16_000 }, &[4321; 320]).unwrap();
    sink.finish().unwrap();
    let input = root.join("original-recording.wav");
    recording::export_wav(root, "source-import-retry", &input).unwrap();
    let settings = Settings::load(root).unwrap();
    let policy = settings.retention_policy();
    let store = JobStore::open(root).unwrap();
    let broken = EngineSelection {
        executable: root.join("missing-engine.exe"),
        model: root.join("missing-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let parent = store.enqueue_file_with_retention(&input, &broken, policy).unwrap();
    let plain = JobResult {
        raw: "existing words".into(),
        corrected: "Existing words.".into(),
        recovery_warning: None,
    };
    retention::publish_result(root, &parent.id, policy, crate::history::now(), &plain).unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::Retranscribe {
        id: parent.id.clone(),
        transcript_id: parent.id.clone(),
        use_current_model: false,
    }).unwrap();
    let mut child = None;
    session.until(|event| match event {
        Update::RetranscriptionStarted { id, version_id, result: Ok(()) }
            if id == parent.id && !version_id.is_empty() =>
        {
            child = Some(version_id.clone());
            true
        }
        _ => false,
    });
    let child = child.unwrap();
    session.until(|event| matches!(event,
        Update::RetranscriptionFinished { id, version_id, result: Err(error) }
            if id == parent.id && version_id == child && !error.is_empty()));
    let stored = store.get(&child).unwrap();
    assert!(stored.import_cancelled);
    assert_eq!(stored.status, JobStatus::Pending);
    assert_eq!(stored.audio_parent.as_deref(), Some(parent.id.as_str()));

    session.tx.send(Request::Import(vec![input.clone()])).unwrap();
    let mut imported = None;
    let deadline = Instant::now() + Duration::from_secs(45);
    while imported.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "re-import after failed child did not complete");
        let event = session.events.recv_timeout(remaining).unwrap();
        if let Update::Catalog { completed, .. } = event {
            imported = completed
                .into_iter()
                .map(|(id, _, _)| id)
                .find(|id| id != &parent.id && id != &child);
        }
    }
    let imported = imported.unwrap();
    assert!(
        store.result(&imported).unwrap().unwrap().corrected.contains("320 frames"),
        "the fresh import must run its own job"
    );
    assert!(store.get(&child).unwrap().import_cancelled);
    assert_eq!(store.result(&parent.id).unwrap().unwrap(), plain);
    let _ = working;
}

#[test]
fn take_retranscription_child_start_failure_is_cancelled_and_terminal() {
    use utterlane_desktop::transcription::JobStatus;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_cfg, jobs) = history_root_with_audio(root, &["dictation-v2-708"]);
    let (root_job, text) = jobs[0].clone();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::FixtureFailNextStart(
        "simulated retranscription worker start failure".into(),
    )).unwrap();
    session.tx.send(Request::Retranscribe {
        id: root_job.clone(),
        transcript_id: root_job.clone(),
        use_current_model: false,
    }).unwrap();
    let mut child = None;
    session.until(|event| match event {
        Update::RetranscriptionStarted { id, version_id, result: Ok(()) }
            if id == root_job && !version_id.is_empty() =>
        {
            child = Some(version_id.clone());
            true
        }
        _ => false,
    });
    let child = child.unwrap();
    session.until(|event| matches!(event,
        Update::RetranscriptionFinished { id, version_id, result: Err(error) }
            if id == root_job && version_id == child
                && error.contains("simulated retranscription worker start failure")));
    let store = JobStore::open(root).unwrap();
    let stored = store.get(&child).unwrap();
    assert!(stored.import_cancelled, "start failure must persist cancellation");
    assert_eq!(stored.status, JobStatus::Pending);
    assert_eq!(stored.audio_parent.as_deref(), Some(root_job.as_str()));
    assert_eq!(store.list().unwrap().len(), 2, "no generic replacement job is created");
    assert_eq!(store_result(root, &root_job), Some(text));
    drop(session);
    // A cancelled child is terminal and must not be revived forever on the next launch.
    let reopened = Session::open(root);
    reopened.until(|event| matches!(event, Update::Ready));
    assert!(store.get(&child).unwrap().import_cancelled);
}

#[cfg(windows)]
#[test]
fn pinned_partial_audio_deletion_is_resumable_from_history() {
    use std::os::windows::fs::OpenOptionsExt;
    use utterlane_desktop::retention;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_cfg, jobs) = history_root_with_audio(root, &["dictation-v2-701"]);
    let (job, text) = jobs[0].clone();
    let now = crate::history::now();
    retention::set_audio_pinned(root, &job, true, now).unwrap();
    let managed = root.join("transcription-jobs").join(&job).join("retention-v1");
    let track = managed.join("track-0.wav");
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));

    // Hold the track like a closing playback handle so the first deletion writes audio-expired and leaves the pinned audio file behind.
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(&track)
        .unwrap();
    session.tx.send(Request::DeleteHistory {
        id: job.clone(),
        transcript_id: job.clone(),
        scope: service::HistoryDeleteScope::Audio,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted {
            id, scope: service::HistoryDeleteScope::Audio, has_audio: true, result: Err(_), ..
        } if id == job));
    assert!(track.is_file());
    assert!(managed.join("audio-expired").is_file());
    let status = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_cleanup_pending && status.audio_tracks.is_empty());
    drop(handle);

    session.tx.send(Request::OpenWorkspaceResult {
        id: job.clone(), queued: false, request_id: 711,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(711), id, text: opened, .. }
            if id == job && opened == text));
    session.until(|event| matches!(event,
        Update::HistoryAudio {
            id, tracks, audio_cleanup_pending: true, audio_pinned: false, can_pin_transcript: true, ..
        } if id == job && tracks.is_empty()));
    session.tx.send(Request::DeleteHistory {
        id: job.clone(),
        transcript_id: job.clone(),
        scope: service::HistoryDeleteScope::Audio,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted {
            id, scope: service::HistoryDeleteScope::Audio, has_audio: false, versions, result: Ok(message), ..
        } if id == job && versions.len() == 1 && message.contains("Audio")));
    assert!(!track.exists());
    let status = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(!status.audio_cleanup_pending && status.audio_tracks.is_empty());
    assert!(status.has_text, "the pinned transcript survives the audio deletion");
    assert_eq!(store_result(root, &job), Some(text));
}

#[test]
fn audio_only_managed_history_resolves_audio_actions_without_catalog_job() {
    use utterlane_desktop::{
        recording::tracks::release,
        retention::{self, AudioFormat, RetentionWindow},
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let take = "meeting-v2-801";
    let id = format!("take-{take}");
    let policy = Settings {
        keep_history: false,
        keep_audio: true,
        audio_retention: RetentionWindow::OneHour,
        audio_format: AudioFormat::M4aAacLc,
        ..Default::default()
    }.retention_policy();
    release::synthetic_stopped_pcm(root, take, policy, 16_000, &[12, 3, 4]);
    retention::begin_compressed_audio(root, take, crate::history::now()).unwrap();
    let report = crate::history::archive_audio(root, &id, take);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.stored, [0]);
    assert!(!root.join("transcription-jobs").join(&id).join("job.json").exists());

    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::SearchLibrary {
        request_id: 81, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 81, rows, unavailable: 0, .. }
            if rows.len() == 1 && rows[0].0 == id));
    session.tx.send(Request::SearchHistory {
        request_id: 82, query: String::new(), offset: 0, limit: 10, imports_only: false,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 82, rows, unavailable: 0, .. } if rows.is_empty()));
    session.tx.send(Request::Open(id.clone())).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { id: opened, text, info, .. }
            if opened == id && text.is_empty() && info.contains("Audio only")));
    session.until(|event| matches!(event,
        Update::HistoryAudio {
            id: opened, tracks, audio_cleanup_pending: false, can_pin_transcript: false,
            can_retranscribe: false, audio_pinned: false, ..
        } if opened == id && tracks == &[0]));
    session.tx.send(Request::SetPinned {
        id: id.clone(), transcript_id: id.clone(), target: service::HistoryPinTarget::Audio, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id: opened, transcript_id, text_pinned: false, audio_pinned: true, result: Ok(message), .. }
            if opened == id && transcript_id == id && message.contains("Audio pinned")));
    let status = retention::status(root, &id, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_pinned && status.audio_tracks == [0]);
    session.tx.send(Request::SetPinned {
        id: id.clone(), transcript_id: id.clone(), target: service::HistoryPinTarget::Audio, pinned: false,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id: opened, audio_pinned: false, result: Ok(message), .. }
            if opened == id && message.contains("Unpinned")));
    session.tx.send(Request::SetPinned {
        id: id.clone(), transcript_id: id.clone(), target: service::HistoryPinTarget::Transcript, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id: opened, result: Err(error), .. }
            if opened == id && !error.is_empty()));
    let jobs_before = JobStore::open(root).unwrap().list().unwrap().len();
    session.tx.send(Request::Retranscribe {
        id: id.clone(), transcript_id: id.clone(), use_current_model: false,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::RetranscriptionStarted { id: opened, result: Err(error), .. }
            if opened == id && !error.is_empty()));
    assert_eq!(JobStore::open(root).unwrap().list().unwrap().len(), jobs_before);
    session.tx.send(Request::DeleteHistory {
        id: id.clone(), transcript_id: id.clone(), scope: service::HistoryDeleteScope::Audio,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted {
            id: opened, scope: service::HistoryDeleteScope::Audio, versions, has_audio: false, result: Ok(message), ..
        } if opened == id && versions.is_empty() && message.contains("Audio")));
    assert!(retention::status(root, &id, crate::history::now()).unwrap().unwrap().audio_tracks.is_empty());
    session.tx.send(Request::SearchLibrary {
        request_id: 83, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 83, rows, unavailable: 0, .. } if rows.is_empty()));
}

#[test]
fn legacy_unversioned_history_does_not_offer_unsupported_pins_or_retranscription() {
    use utterlane_desktop::transcription::JobResult;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = JobStore::open(root).unwrap();
    let selection = EngineSelection {
        executable: root.join("missing-engine.exe"),
        model: root.join("legacy-model.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = store.enqueue_take("dictation-12", &selection).unwrap();
    let plain = JobResult {
        raw: "Legacy words".into(),
        corrected: "Legacy words.".into(),
        recovery_warning: None,
    };
    fs::write(
        root.join("transcription-jobs").join(&job.id).join("result.json"),
        serde_json::to_vec(&plain).unwrap(),
    ).unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::SearchLibrary {
        request_id: 91, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 91, rows, unavailable: 0, .. }
            if rows.len() == 1 && rows[0].0 == job.id));
    session.tx.send(Request::Open(job.id.clone())).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { id, text, .. } if id == job.id && text == "Legacy words."));
    session.until(|event| matches!(event,
        Update::HistoryAudio {
            id, transcript_id, versions, tracks, text_pinned: false, audio_pinned: false,
            audio_cleanup_pending: false, can_pin_transcript: false, can_retranscribe: false, ..
        } if id == job.id && transcript_id == job.id && versions.len() == 1 && tracks.is_empty()));
    session.tx.send(Request::SetPinned {
        id: job.id.clone(), transcript_id: job.id.clone(),
        target: service::HistoryPinTarget::Transcript, pinned: true,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Pinned { id, result: Err(error), .. }
            if id == job.id && error.contains("no managed transcript receipt")));
    session.tx.send(Request::Retranscribe {
        id: job.id.clone(), transcript_id: job.id.clone(), use_current_model: false,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::RetranscriptionStarted { id, result: Err(error), .. }
            if id == job.id && error.contains("no managed History entry")));
    assert_eq!(store.list().unwrap().len(), 1);
    session.tx.send(Request::DeleteHistory {
        id: job.id.clone(), transcript_id: job.id.clone(), scope: service::HistoryDeleteScope::Transcript,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted {
            id, scope: service::HistoryDeleteScope::Transcript, versions, has_audio: false, result: Ok(_), ..
        } if id == job.id && versions.is_empty()));
    assert_eq!(store.result(&job.id).unwrap(), None);
    assert!(!root.join("transcription-jobs").join(&job.id).join("result.json").exists());
}

#[cfg(windows)]
#[test]
fn automatic_expiry_reports_leftover_audio_cleanup_and_recovers() {
    use std::os::windows::fs::OpenOptionsExt;
    use utterlane_desktop::retention;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_cfg, jobs) = history_root_with_audio(root, &["dictation-v2-711"]);
    let (job, _text) = jobs[0].clone();
    retention::delete_transcript(root, &job).unwrap();
    let now = crate::history::now();
    retention::set_audio_pinned(root, &job, true, now).unwrap();
    // Unpin at a synthetic timestamp so the recorded one-hour countdown reaches its deadline about four seconds from now.
    let deadline = now + 4;
    retention::set_audio_pinned(root, &job, false, deadline - 3600).unwrap();
    let managed = root.join("transcription-jobs").join(&job).join("retention-v1");
    let track = managed.join("track-0.wav");
    assert!(track.is_file());
    // Hold the track like a closing playback handle so expiry writes audio-expired but cannot unlink the file.
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(&track)
        .unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.until_timeout(Duration::from_secs(15), |event| {
        matches!(event, Update::HistoryChanged { id } if id == job)
    });
    assert!(track.is_file(), "delayed unlink must leave the expired track on disk");
    assert!(managed.join("audio-expired").is_file());
    let status = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(status.audio_cleanup_pending && status.audio_tracks.is_empty() && !status.has_text);
    session.tx.send(Request::SearchLibrary {
        request_id: 761, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 761, rows, unavailable: 0, .. }
            if rows.len() == 1 && rows[0].0 == job));
    session.tx.send(Request::OpenWorkspaceResult {
        id: job.clone(), queued: false, request_id: 761,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(761), id, text, info, .. }
            if id == job && text.is_empty() && info == "Audio cleanup pending"));
    session.until(|event| matches!(event,
        Update::HistoryAudio { id, tracks, audio_cleanup_pending: true, .. }
            if id == job && tracks.is_empty()));
    drop(handle);
    session.tx.send(Request::DeleteHistory {
        id: job.clone(),
        transcript_id: job.clone(),
        scope: service::HistoryDeleteScope::Audio,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryDeleted {
            id, scope: service::HistoryDeleteScope::Audio, has_audio: false, result: Ok(_), ..
        } if id == job));
    assert!(!track.exists());
    let status = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(!status.audio_cleanup_pending && status.audio_tracks.is_empty() && !status.has_text);
    session.tx.send(Request::SearchLibrary {
        request_id: 762, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 762, rows, unavailable: 0, .. } if rows.is_empty()));
}

#[test]
fn startup_cleanup_clears_pending_audio_cleanup_and_removes_empty_entry() {
    use utterlane_desktop::retention;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_cfg, jobs) = history_root_with_audio(root, &["dictation-v2-712"]);
    let (job, _text) = jobs[0].clone();
    retention::delete_transcript(root, &job).unwrap();
    let now = crate::history::now();
    retention::set_audio_pinned(root, &job, true, now).unwrap();
    let managed = root.join("transcription-jobs").join(&job).join("retention-v1");
    let track = managed.join("track-0.wav");
    // Simulate an interrupted cleanup that left its authorization marker beside the track on a pinned receipt.
    fs::write(managed.join("audio-expired"), b"").unwrap();
    let pending = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(pending.audio_cleanup_pending && pending.audio_tracks.is_empty());
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(managed.join("audio.lock"))
        .unwrap();
    lock.lock().unwrap();
    let session = Session::open(root);
    session.until(|event| matches!(event, Update::Ready));
    session.tx.send(Request::OpenWorkspaceResult {
        id: job.clone(), queued: false, request_id: 771,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::Detail { request_id: Some(771), id, info, .. }
            if id == job && info == "Audio cleanup pending"));
    session.until(|event| matches!(event,
        Update::HistoryAudio {
            id, tracks, audio_cleanup_pending: true, can_pin_transcript: false, ..
        } if id == job && tracks.is_empty()));
    session.tx.send(Request::SearchLibrary {
        request_id: 772, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 772, rows, unavailable: 0, .. }
            if rows.len() == 1 && rows[0].0 == job));
    drop(lock);
    session.until_timeout(Duration::from_secs(10), |event| {
        matches!(event, Update::HistoryChanged { id } if id == job)
    });
    assert!(!track.exists(), "startup cleanup must remove the remaining track");
    let cleared = retention::status(root, &job, crate::history::now()).unwrap().unwrap();
    assert!(!cleared.audio_cleanup_pending && cleared.audio_tracks.is_empty());
    session.tx.send(Request::SearchLibrary {
        request_id: 773, query: String::new(), offset: 0, limit: 10, filter: HistoryFilter::All,
    }).unwrap();
    session.until(|event| matches!(event,
        Update::HistoryPage { request_id: 773, rows, unavailable: 0, .. } if rows.is_empty()));
}
