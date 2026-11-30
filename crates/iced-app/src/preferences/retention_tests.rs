use super::*;
use RetentionWindow::*;

fn reported() -> RetentionPolicy {
    RetentionPolicy {
        text: Some(SixHours),
        audio: None,
        audio_format: Default::default(),
        import_max_seconds: Some(30.5),
        import_max_mb: None,
    }
}

#[test]
fn saving_compression_does_not_enable_live_audio_retention() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::Compress(true));
    let policy = editor.submit().unwrap();
    assert_eq!(policy.audio_format, utterlane_desktop::retention::AudioFormat::M4aAacLc);
    assert!(policy.audio.is_none());
    editor.observe(policy);
    editor.edit(RetentionMessage::Audio(true));
    assert_eq!(editor.submit().unwrap().audio_format, policy.audio_format);
}

#[test]
fn editing_live_retention_preserves_unexposed_legacy_preferences() {
    let mut editor = RetentionEditor::default();
    assert!(editor.submit().is_err());
    editor.observe(reported());
    editor.edit(RetentionMessage::Text(false));
    editor.edit(RetentionMessage::Audio(true));
    editor.edit(RetentionMessage::AudioWindow(NinetyDays));
    assert_eq!(
        editor.submit().unwrap(),
        RetentionPolicy {
            text: None,
            audio: Some(NinetyDays),
            ..reported()
        }
    );
    assert_eq!(editor.confirmed, Some(reported()));
}

#[test]
fn delayed_confirmation_does_not_replace_a_newer_edit() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::TextWindow(SevenDays));
    let first = editor.submit().unwrap();
    editor.edit(RetentionMessage::TextWindow(ThirtyDays));
    editor.observe(first);
    assert_eq!(editor.text_window, ThirtyDays);
    assert!(editor.dirty);
    let second = editor.submit().unwrap();
    editor.observe(second);
    assert_eq!(editor.confirmed.unwrap().text, Some(ThirtyDays));
    assert!(!editor.dirty);
}

#[test]
fn conflicting_saved_policy_preserves_local_draft_until_explicit_reload() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::Audio(true));
    let external = RetentionPolicy {
        text: Some(Forever),
        ..reported()
    };
    editor.observe(external);
    assert!(editor.submit().is_err());
    assert!(editor.audio);
    editor.revert();
    assert_eq!(editor.text_window, Forever);
    assert!(!editor.audio);
    assert!(!editor.dirty);
}
