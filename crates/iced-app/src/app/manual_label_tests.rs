use super::*;

#[test]
fn manual_label_button_uses_controller_retries_and_ignores_clicks_during_quit() {
    // A file cannot be opened as a workspace: no real service, hardware, tray, or window.
    let file = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unopened) = App::boot(&launch::Options {
        root: Some(file.path().to_owned()),
        tray: false,
        shortcuts: false,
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
