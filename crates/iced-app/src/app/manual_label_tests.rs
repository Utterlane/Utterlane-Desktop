use super::*;

#[test]
fn restored_import_detail_displays_its_absolute_source_even_after_it_moves() {
    use utterlane_desktop::transcription::{EngineSelection, JobStore};
    let app_dir = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let source = external.path().join("meeting.wav");
    let mut wav = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend_from_slice(&[0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, 16, 0]);
    wav.extend_from_slice(b"data\x02\0\0\0\0\0");
    std::fs::write(&source, wav).unwrap();
    let store = JobStore::open(app_dir.path()).unwrap();
    let selection = EngineSelection {
        executable: app_dir.path().join("unused"),
        model: app_dir.path().join("unused.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = store.enqueue_file(&source, &selection).unwrap();
    std::fs::write(
        app_dir
            .path()
            .join("transcription-jobs")
            .join(&job.id)
            .join("result.json"),
        br#"{"raw":"Synthetic words.","corrected":"Synthetic words.","recovery_warning":null}"#,
    )
    .unwrap();
    let (mut app, _no_window) = App::boot(&launch::Options {
        root: Some(app_dir.path().into()),
        tray: false,
        shortcuts: false,
        startup: false,
        help: false,
    });
    for moved in [false, true] {
        if moved {
            // Exercise the actual activation path while the old detail still offers Open. A substitute or missing original must be rejected before any desktop application is launched.
            std::fs::rename(&source, external.path().join("moved.wav")).unwrap();
            let stale = app.detail.as_ref().unwrap().original.as_ref().unwrap();
            assert!(stale.available);
            assert!(
                iced::futures::executor::block_on(original::open(stale.reference.clone())).is_err()
            );
        }
        app.send(Request::Open(job.id.clone()));
        loop {
            let event = app
                .runtime
                .as_ref()
                .unwrap()
                .updates
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            let opened = matches!(&event, Update::Detail {id, ..} if id == &job.id);
            let _ = app.service_event(event);
            if opened {
                break;
            }
        }
        for dark in [false, true] {
            app.system_dark = dark;
            let words = surfaces::surface_words(surfaces::detail(&app));
            assert_eq!(words.iter().any(|s| s == "Open original"), !moved);
            surfaces::check_selectable_path(surfaces::detail(&app), source.to_str().unwrap(), dark);
        }
        assert_eq!(app.detail.as_ref().unwrap().text, "Synthetic words.");
    }
}

#[test]
fn manual_label_button_uses_controller_retries_and_ignores_clicks_during_quit() {
    // A file cannot be opened as a workspace: no real service, hardware, tray, or window.
    let file = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unopened) = App::boot(&launch::Options {
        root: Some(file.path().to_owned()),
        tray: false,
        shortcuts: false,
        startup: false,
        help: false,
    });
    assert!(app.runtime.is_none());
    let (tx, requests) = mpsc::channel();
    app.runtime = Some(Runtime {
        tx,
        updates: mpsc::channel().1,
        intents: mpsc::channel().1,
        registration: None,
        platform: None,
        worker: None,
    });
    let id = "take-meeting-test".to_string();
    app.speaker_model = Some(file.path().to_owned());
    let _ = app.service_event(Update::Detail {
        original: None,
        id: id.clone(),
        title: "Meeting".into(),
        info: String::new(),
        text: "Original.".into(),
    });
    let click = || Message::LabelSpeakers(id.clone());
    let _ = app.update(click());
    let _ = app.update(click());
    assert!(matches!(requests.try_recv(), Ok(Request::LabelSpeakers(job)) if job == id));
    assert!(requests.try_recv().is_err());
    let _ = app.service_event(Update::SpeakerLabelingFinished {
        id: id.clone(),
        error: Some("fixture failure".into()),
    });
    let _ = app.update(click());
    assert!(matches!(requests.try_recv(), Ok(Request::LabelSpeakers(job)) if job == id));
    let _ = app.service_event(Update::SpeakerLabels {
        id: id.clone(),
        segments: vec![(0, 50, Some(1), "Original.".into())],
    });
    let _ = app.service_event(Update::SpeakerLabelingFinished {
        id: id.clone(),
        error: None,
    });
    assert!(app.labeling.is_none());
    assert_eq!(app.speaker_labels.len(), 1);
    assert_eq!(app.detail.as_ref().unwrap().text, "Original.");
    app.quitting = true;
    let _ = app.update(click());
    assert!(requests.try_recv().is_err());
}
