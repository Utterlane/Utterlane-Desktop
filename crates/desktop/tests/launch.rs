use capture_store::{PcmFormat, Store};
use std::{fs, process::Command};
use utterlane_desktop::transcription::{EngineSelection, JobStore};

#[test]
fn pending_work_is_visible_on_restart_even_with_damaged_preferences() {
    let root = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(root.path()).unwrap();
    let job = jobs
        .enqueue_take(
            "meeting",
            &EngineSelection {
                executable: root.path().join("missing-engine"),
                model: root.path().join("missing-model"),
                language: None,
            },
        )
        .unwrap();
    let prefs = root.path().join("settings.json");
    fs::write(&prefs, b"{unfinished").unwrap();

    for args in [&[][..], &["jobs"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
            .arg("--data-dir")
            .arg(root.path())
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success() && text.contains(&job.id) && text.contains("Pending"),
            "{text}"
        );
        assert!(jobs.result(&job.id).unwrap().is_none());
        assert_eq!(fs::read(&prefs).unwrap(), b"{unfinished");
    }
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
