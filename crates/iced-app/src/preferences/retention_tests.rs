use super::*;
use utterlane_desktop::retention::AudioFormat;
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
    let initial = RetentionPolicy {
        audio_format: AudioFormat::Wav,
        ..reported()
    };
    editor.observe(initial);
    editor.edit(RetentionMessage::Compress(true));
    let (revision, policy) = editor.request().unwrap().unwrap();
    assert_eq!(policy.audio_format, AudioFormat::M4aAacLc);
    assert!(policy.audio.is_none());
    editor.saved(revision, policy);
    editor.edit(RetentionMessage::Audio(true));
    let (_, enabled) = editor.request().unwrap().unwrap();
    assert_eq!(enabled.audio_format, policy.audio_format);
    assert_eq!(enabled.audio, Some(editor.audio_window));
}

#[test]
fn editing_live_retention_preserves_unexposed_legacy_preferences() {
    let mut editor = RetentionEditor::default();
    assert!(editor.request().is_err());
    editor.observe(reported());
    editor.edit(RetentionMessage::Text(false));
    editor.request().unwrap().unwrap();
    editor.edit(RetentionMessage::Audio(true));
    editor.request().unwrap().unwrap();
    editor.edit(RetentionMessage::AudioWindow(NinetyDays));
    let (_, policy) = editor.request().unwrap().unwrap();
    assert_eq!(
        policy,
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
    let (first_revision, first) = editor.request().unwrap().unwrap();
    editor.edit(RetentionMessage::TextWindow(ThirtyDays));
    let (second_revision, second) = editor.request().unwrap().unwrap();
    editor.saved(first_revision, first);
    assert_eq!(editor.text_window, ThirtyDays);
    assert!(editor.dirty);
    editor.saved(second_revision, second);
    assert_eq!(editor.confirmed.unwrap().text, Some(ThirtyDays));
    assert!(!editor.dirty);
}

#[test]
fn external_policy_does_not_replace_a_pending_autosave() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::Audio(true));
    let (revision, pending) = editor.request().unwrap().unwrap();
    let external = RetentionPolicy {
        text: Some(Forever),
        ..reported()
    };
    editor.observe(external);
    assert!(editor.audio);
    assert_eq!(editor.confirmed, Some(external));
    assert!(editor.dirty);
    editor.saved(revision, pending);
    assert_eq!(editor.confirmed, Some(pending));
    assert_eq!(editor.text_window, SixHours);
    assert!(!editor.dirty);
}

#[test]
fn toggling_back_while_saving_requests_the_confirmed_policy_again() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::Audio(true));
    let (first_revision, _) = editor.request().unwrap().unwrap();
    editor.edit(RetentionMessage::Audio(false));
    let (second_revision, policy) = editor.request().unwrap().unwrap();
    assert_ne!(first_revision, second_revision);
    assert_eq!(policy, reported());
    editor.saved(second_revision, policy);
    assert!(!editor.dirty);
}

#[test]
fn failed_autosave_keeps_draft_and_next_edit_retries_full_policy() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::TextWindow(OneDay));
    let (first_revision, _) = editor.request().unwrap().unwrap();
    assert!(editor.failed(first_revision));
    assert!(!editor.failed(first_revision));
    assert!(editor.dirty);
    assert_eq!(editor.text_window, OneDay);
    editor.edit(RetentionMessage::Audio(true));
    let (second_revision, policy) = editor.request().unwrap().unwrap();
    assert_ne!(second_revision, first_revision);
    assert_eq!(policy.text, Some(OneDay));
    assert_eq!(policy.audio, Some(editor.audio_window));
    editor.saved(second_revision, policy);
    assert!(!editor.dirty);
}

#[test]
fn editing_an_inactive_window_does_not_send_a_redundant_request() {
    let mut editor = RetentionEditor::default();
    editor.observe(reported());
    editor.edit(RetentionMessage::AudioWindow(ThirtyDays));
    assert!(editor.request().unwrap().is_none());
    assert!(!editor.dirty);
}
