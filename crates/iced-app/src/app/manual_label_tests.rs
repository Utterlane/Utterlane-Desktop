use super::*;

#[test]
fn restored_import_detail_displays_its_absolute_source_even_after_it_moves() {
    check_import_detail_path("Réunion meeting.notes.wav".into(), "Réunion meeting.notes.txt");
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn non_unicode_import_path_survives_reopen_and_uses_a_labeled_display_fallback() {
    #[cfg(unix)]
    let filename = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(b"meeting-\xff.wav".to_vec())
    };
    #[cfg(windows)]
    let filename = {
        use std::os::windows::ffi::OsStringExt;
        let mut units: Vec<_> = "meeting-".encode_utf16().collect();
        units.push(0xd800);
        units.extend(".wav".encode_utf16());
        std::ffi::OsString::from_wide(&units)
    };
    check_import_detail_path(filename, "transcript.txt");
}

#[test]
fn transcript_save_name_replaces_only_the_final_extension_and_keeps_the_default() {
    assert_eq!(transcript_save_name(None), "transcript.txt");
    for (source, expected) in [
        ("meeting.notes.m4a", "meeting.notes.txt"),
        ("Réunion notes", "Réunion notes.txt"),
    ] {
        assert_eq!(transcript_save_name(Some(Path::new("source folder").join(source).as_path())), expected);
    }
}

fn check_import_detail_path(filename: std::ffi::OsString, expected_save_name: &str) {
    use utterlane_desktop::transcription::{EngineSelection, JobStore};
    let app_dir = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let source = external.path().join(filename);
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
    for phase in 0..3 {
        if phase == 1 {
            // Exercise the actual activation path while the old detail still offers Open. A substitute or missing original must be rejected before any desktop application is launched.
            std::fs::rename(&source, external.path().join("moved.wav")).unwrap();
            let stale = app.detail.as_ref().unwrap().original.as_ref().unwrap();
            assert!(stale.available);
            assert!(
                iced::futures::executor::block_on(original::open(stale.reference.clone())).is_err()
            );
            app.detail_audio_action(detail_audio::Action::Play(detail_audio::Source::Imported));
            loop {
                let event = app.runtime.as_ref().unwrap().updates.recv_timeout(Duration::from_secs(5)).unwrap();
                let playback = matches!(&event, Update::PlaybackReady { id, .. } if id == &job.id);
                let _ = app.service_event(event);
                if playback {
                    break;
                }
            }
            assert!(!app.detail.as_ref().unwrap().original.as_ref().unwrap().available);
            assert_eq!(app.detail.as_ref().unwrap().text, "Synthetic words.");
        }
        if phase == 2 {
            std::fs::copy(external.path().join("moved.wav"), &source).unwrap();
        }
        // Exercise both the queue and History routes, including reopening from History after the original moves.
        let queued = phase == 0;
        let _ = app.update(if queued {
            Message::OpenQueued(job.id.clone())
        } else {
            Message::Recent(None, job.id.clone())
        });
        loop {
            let event = app
                .runtime
                .as_ref()
                .unwrap()
                .updates
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            let opened = match &event {
                Update::QueuedDetail { id, .. } if queued => id == &job.id,
                Update::Detail { id, .. } if !queued => id == &job.id,
                _ => false,
            };
            let _ = app.service_event(event);
            if opened {
                break;
            }
        }
        let detail = app.detail.as_ref().unwrap();
        assert_eq!(detail.queued, queued);
        let original = detail.original.as_ref().unwrap();
        assert_eq!(original.reference.path(), source);
        assert_eq!(original.reference.open_verified().is_ok(), phase == 0);
        assert_eq!(
            transcript_save_name(Some(original.reference.path())),
            expected_save_name,
        );
        for dark in [false, true] {
            app.system_dark = dark;
            let words = surfaces::surface_words(surfaces::detail(&app));
            assert_eq!(words.iter().any(|s| s == "Open original"), phase == 0);
            assert_eq!(words.iter().any(|s| s.contains("Some filename characters could not be displayed exactly")), source.to_str().is_none());
            surfaces::check_selectable_text(surfaces::detail(&app), &source.to_string_lossy(), dark);
        }
        assert_eq!(app.detail.as_ref().unwrap().text, "Synthetic words.");
    }
}

#[test]
fn result_detail_keeps_the_playback_sources_after_deleting_text() {
    use utterlane_desktop::transcription::PlaybackTrack;
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _) = App::boot(&launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
    });
    let id = "take-meeting-4";
    app.open_result(id.into(), false);
    let _ = app.service_event(Update::Detail {
        request_id: Some(app.sequence),
        original: None, id: id.into(), title: "Meeting".into(), info: String::new(), text: "Saved words.".into(),
    });
    let _ = app.service_event(Update::HistoryAudio {
        id: id.into(), tracks: vec![], compressed_tracks: vec![], session_retry: false, playback_tracks: vec![],
    });
    assert!(surfaces::surface_words(surfaces::detail(&app)).iter().any(|s| s.contains("Transcript only")));
    let _ = app.service_event(Update::HistoryAudio {
        id: id.into(), tracks: vec![0, 1], compressed_tracks: vec![], session_retry: false,
        playback_tracks: vec![
            PlaybackTrack { ordinal: 0, label: "Desk microphone".into(), offset: Duration::ZERO, duration: Some(Duration::from_secs(8)) },
            PlaybackTrack { ordinal: 1, label: "Room microphone".into(), offset: Duration::from_secs(3), duration: Some(Duration::from_secs(12)) },
        ],
    });
    let _ = app.service_event(Update::TranscriptDeleted { id: id.into(), result: Ok(()) });
    let words = surfaces::surface_words(surfaces::detail(&app));
    for expected in ["Audio only", "Desk microphone", "Primary recognition source", "Room microphone", "Playback source", "All sources", "0:08", "0:12", "0:15"] {
        assert!(words.iter().any(|s| s.contains(expected)), "missing {expected}: {words:?}");
    }
    assert!(app.detail.as_ref().unwrap().text.is_empty());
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
    app.open_result(id.clone(), false);
    assert!(matches!(requests.try_recv(), Ok(Request::OpenWorkspaceResult { id: job, .. }) if job == id));
    let _ = app.service_event(Update::Detail {
        request_id: Some(app.sequence),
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
