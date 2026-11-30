use std::fs;
use utterlane_desktop::settings::Settings;

#[test]
fn compression_is_opt_in_and_survives_without_granting_audio_consent() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    fs::write(&path, br#"{"audio_format":"M4aAacLc","keep_audio":false}"#).unwrap();
    let mut settings = Settings::load(root.path()).unwrap();
    assert!(settings.retention_policy().audio.is_none());
    settings.keep_audio = true;
    let frozen = settings.retention_policy();
    let mut snapshot = serde_json::to_value(frozen).unwrap();
    assert_eq!(snapshot["audio_format"], "M4aAacLc");
    settings.save(root.path()).unwrap();
    assert_eq!(Settings::load(root.path()).unwrap().retention_policy(), frozen);
    snapshot.as_object_mut().unwrap().remove("audio_format");
    let legacy: utterlane_desktop::retention::RetentionPolicy = serde_json::from_value(snapshot).unwrap();
    assert_eq!(legacy.audio_format, utterlane_desktop::retention::AudioFormat::Wav);
    assert!(serde_json::to_value(legacy).unwrap().get("audio_format").is_none());
    let mut narrowed = frozen;
    narrowed.restrict(legacy);
    assert_eq!(narrowed, frozen, "a later format selection cannot retarget an earlier take");
}

#[test]
fn onboarding_and_personal_vocabulary_survive_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut settings = Settings::load(root.path()).unwrap();
    assert!(!settings.onboarding_complete);
    settings.onboarding_complete = true;
    settings.keep_history = false;
    settings
        .vocabulary
        .push(("utter lane".into(), "Utterlane".into()));
    settings.save(root.path()).unwrap();
    assert_eq!(Settings::load(root.path()).unwrap(), settings);
}

#[test]
fn damaged_preferences_are_reported_without_replacing_the_source() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("settings.json");
    fs::write(&path, b"{broken").unwrap();
    assert!(Settings::load(root.path()).is_err());
    assert_eq!(fs::read(path).unwrap(), b"{broken");
}

#[test]
fn older_preferences_keep_the_users_values_and_gain_missing_defaults() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("settings.json"),
        br#"{"keep_history":false}"#,
    )
    .unwrap();
    let settings = Settings::load(root.path()).unwrap();
    assert!(!settings.keep_history);
    assert!(settings.start_cue);
}
