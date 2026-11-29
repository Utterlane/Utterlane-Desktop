use std::fs;
use utterlane_desktop::settings::Settings;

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
