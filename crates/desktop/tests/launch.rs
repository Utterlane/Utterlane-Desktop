use capture_store::{PcmFormat, Store};
use std::{fs, process::Command};

#[test]
fn both_record_commands_refuse_before_the_workspace_lock_or_any_capture_write() {
    use utterlane_desktop::settings::Settings;
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let settings = Settings {
        keep_history: false,
        microphone: Some(" ".into()),
        ..Settings::default()
    };
    settings.save(root).unwrap();
    let original = fs::read(root.join("settings.json")).unwrap();
    for args in [&["record", " "][..], &["notes", "record", " "][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
            .arg("--data-dir")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("History is off"));
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
        assert_eq!(fs::read(root.join("settings.json")).unwrap(), original);
    }
}

#[test]
fn cli_capture_validates_selected_route_and_saved_language_before_opening_any_device() {
    use utterlane_desktop::{
        notes::{Destination, NotesPreferences},
        settings::Settings,
    };
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let settings = Settings {
        microphone: Some(" ".into()),
        keep_audio: false,
        notes: Some(
            NotesPreferences::selected(
                Destination::Folder(root.to_owned()),
                String::new(),
                String::new(),
            )
            .unwrap(),
        ),
        ..Settings::default()
    };
    settings.save(root).unwrap();
    for verb in [&["record"][..], &["notes", "record"][..]] {
        let run = |mic: Option<&str>| {
            Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
                .arg("--data-dir")
                .arg(root)
                .args(verb)
                .args(mic)
                .output()
                .unwrap()
        };
        let output = run(None);
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("invalid or duplicate track route")
        );
        let invalid_language = Settings {
            recognition_language: Some("x".repeat(1025)),
            ..settings.clone()
        };
        invalid_language.save(root).unwrap();
        let output = run(Some("synthetic named microphone"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid track receipt header"));
        settings.save(root).unwrap();
    }
    assert!(!root.join("notes").exists());
    assert!(!root.join("transcription-jobs").exists());
    assert!(!root.join(".track-names.lock").exists());
}

#[test]
fn ordinary_launch_identifies_real_interrupted_audio_and_deferral_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).unwrap();
    let mut recorder = store
        .start(
            "meeting-14",
            PcmFormat {
                channels: 1,
                sample_rate: 16_000,
            },
        )
        .unwrap();
    recorder.append_pcm(&[1, 2, -1, 3]).unwrap();
    recorder.commit_segment(0, 4, "partial text").unwrap();
    drop(recorder);
    for _ in 0..2 {
        let output = Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
            .arg("--data-dir")
            .arg(root.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.contains("meeting-14") && output.contains("Interrupted"),
            "{output}"
        );
        assert!(
            output.contains("4 frames") && output.contains("1 committed"),
            "{output}"
        );
        assert!(
            output.contains("transcribe") && output.contains("keep for later"),
            "{output}"
        );
    }
    let dest = root.path().join("saved.wav");
    let out = Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
        .arg("--data-dir")
        .arg(root.path())
        .args(["export", "meeting-14"])
        .arg(&dest)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        &fs::read(dest).unwrap()[44..],
        &[1, 0, 2, 0, 255, 255, 3, 0]
    );
    assert_eq!(store.discover().unwrap(), ["meeting-14"]);
}
