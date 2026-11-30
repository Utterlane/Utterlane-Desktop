use capture_store::{PcmFormat, Store};
use std::{fs, process::Command};
use utterlane_desktop::transcription::{EngineSelection, JobStore};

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
fn history_off_refuses_new_work_without_retaining_an_import_or_starting_notes() {
    use utterlane_desktop::settings::Settings;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    Settings {
        keep_history: false,
        engine: Some(root.join("absent.exe")),
        model: Some(root.join("absent.gguf")),
        ..Settings::default()
    }
    .save(root)
    .unwrap();
    let store = Store::open(root).unwrap();
    let mut take = store
        .start(
            "existing",
            PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
    take.append_pcm(&[3, 1]).unwrap();
    take.commit_segment(0, 2, "existing words").unwrap();
    take.finish().unwrap();
    let wav = root.join("synthetic.wav");
    store
        .recover("existing")
        .unwrap()
        .write_wav(&mut fs::File::create(&wav).unwrap())
        .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
            .arg("--data-dir")
            .arg(root)
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["import", wav.to_str().unwrap()][..],
        &["transcribe", "existing"],
        // No Notes destination exists. Even a regression in this guard cannot open a real input.
        &["notes", "record"],
    ] {
        let out = run(args);
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("History is off"),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(!root.join("transcription-jobs").exists());
    let out = run(&["segments", "existing"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        "existing words"
    );
}

#[test]
#[ignore = "requires a local CrispASR executable, compatible GGUF and public JFK WAV"]
fn killing_recovery_then_retrying_from_the_cli_commits_one_result() {
    use std::{
        env,
        path::PathBuf,
        process::Stdio,
        time::{Duration, Instant},
    };
    let root = tempfile::tempdir().unwrap();
    let fixture = |name| PathBuf::from(env::var_os(name).unwrap());
    let audio = fs::read(fixture("UTTERLANE_TEST_JFK_WAV")).unwrap();
    assert_eq!(&audio[..4], b"RIFF");
    let data = audio.windows(4).position(|bytes| bytes == b"data").unwrap();
    let size = u32::from_le_bytes(audio[data + 4..data + 8].try_into().unwrap()) as usize;
    let samples: Vec<_> = audio[data + 8..data + 8 + size]
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let store = Store::open(root.path()).unwrap();
    let mut recorder = store
        .start(
            "speech",
            PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
    recorder.append_pcm(&samples).unwrap();
    recorder
        .commit_segment(0, 16000, "Previously committed.")
        .unwrap();
    drop(recorder);
    let original = fs::read(root.path().join("capture-speech.ulc")).unwrap();
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"));
        cmd.arg("--data-dir").arg(root.path());
        cmd
    };
    let config = cli()
        .arg("configure")
        .arg(fixture("UTTERLANE_TEST_CRISPASR"))
        .arg(fixture("UTTERLANE_TEST_GGUF"))
        .output()
        .unwrap();
    assert!(
        config.status.success(),
        "{}",
        String::from_utf8_lossy(&config.stderr)
    );
    let mut child = cli()
        .args(["transcribe", "speech", "--keep-text-one-hour"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // Catch the window after the explicit request began exporting the input but before result publication. No sleep is used as proof of progress.
    let work = root
        .path()
        .join("transcription-jobs/take-speech/working.wav");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !work.exists() && Instant::now() < deadline && child.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let was_exporting = work.exists();
    if child.try_wait().unwrap().is_none() {
        child.kill().unwrap();
    }
    let status = child.wait().unwrap();
    assert!(
        was_exporting && !status.success(),
        "did not interrupt a pending audio export/inference"
    );
    let run = |args: &[&str]| {
        let out = cli().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let startup = run(&[]);
    assert!(startup.contains("Interrupted") && startup.contains("Pending"));
    assert_eq!(run(&["segments", "speech"]).trim(), "Previously committed.");
    let first = run(&["transcribe", "speech"]);
    assert!(first.to_lowercase().contains("fellow americans"), "{first}");
    let second = run(&["transcribe", "speech"]);
    assert_eq!(second, first);
    assert_eq!(run(&["jobs"]).lines().count(), 1);
    assert_eq!(
        fs::read(root.path().join("capture-speech.ulc")).unwrap(),
        original
    );
}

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
                resources: Default::default(),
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
