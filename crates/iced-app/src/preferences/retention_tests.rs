use super::*;
use RetentionWindow::*;

fn reported() -> RetentionPolicy {
    RetentionPolicy {
        text: Some(SixHours),
        audio: None,
        import_max_seconds: Some(30.5),
        import_max_mb: None,
    }
}

#[test]
fn independent_assets_and_zero_or_blank_limits_are_submitted_together() {
    let mut editor = RetentionEditor::default();
    assert!(editor.submit().is_err());
    editor.observe(reported());
    editor.edit(RetentionMessage::Text(false));
    editor.edit(RetentionMessage::Audio(true));
    editor.edit(RetentionMessage::AudioWindow(NinetyDays));
    editor.edit(RetentionMessage::Seconds("  ".into()));
    editor.edit(RetentionMessage::Megabytes(" 0 ".into()));
    assert_eq!(
        editor.submit().unwrap(),
        RetentionPolicy {
            text: None,
            audio: Some(NinetyDays),
            import_max_seconds: None,
            import_max_mb: Some(0.0),
        }
    );
    assert_eq!(editor.confirmed, Some(reported()));
}

#[test]
fn invalid_limit_survives_failed_save_and_duplicate_service_publications() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    for invalid in ["NaN", "inf", "-0.01", "1e400", "120 seconds"] {
        editor.edit(RetentionMessage::Seconds(invalid.into()));
        assert!(editor.submit().is_err());
        editor.observe(reported());
        assert_eq!(editor.seconds, invalid);
        assert_eq!(editor.confirmed, Some(reported()));
    }
    editor.edit(RetentionMessage::Seconds(" 45.75 ".into()));
    assert_eq!(editor.submit().unwrap().import_max_seconds, Some(45.75));
}

#[test]
fn delayed_confirmation_does_not_replace_a_newer_edit() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::TextWindow(SevenDays));
    let first = editor.submit().unwrap();
    editor.edit(RetentionMessage::Seconds("90.25".into()));
    editor.observe(first);
    assert_eq!(editor.seconds, "90.25");
    assert!(editor.dirty);
    let second = editor.submit().unwrap();
    editor.observe(second);
    assert_eq!(editor.confirmed.unwrap().import_max_seconds, Some(90.25));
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
