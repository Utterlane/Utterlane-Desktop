use capture_store::{PcmFormat, Store};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use utterlane_desktop::{
    recording::capture_consent,
    retention::{RetentionPolicy, RetentionWindow::*},
    settings::Settings,
    transcription::JobStore,
};

fn receipt(id: &str, version: u8) -> Value {
    json!({"version":version, "take_id":id, "started_unix_ms":1, "language":null, "tracks":[{"journal_id":id,"source":{"Input":null}}]})
}

fn write_receipt(root: &Path, id: &str, value: &Value) {
    let dir = root.join(format!("trackset-{id}"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("routes.json"), serde_json::to_vec(value).unwrap()).unwrap();
}

fn cli(root: &Path, id: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
        .arg("--data-dir")
        .arg(root)
        .args(["transcribe", id])
        .output()
        .unwrap()
}

fn manifest(root: &Path, id: &str) -> RetentionPolicy {
    let path = root.join(format!("transcription-jobs/take-{id}/job.json"));
    let json: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    serde_json::from_value(json["retention"].clone()).unwrap()
}

#[test]
fn relaunch_recovers_only_the_registered_assets_and_retry_can_only_tighten() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let exe = root.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
    let model = root.join("fixture.gguf");
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "--crate-name", "consent_fixture"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/speaker/fixture_cli.rs"))
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    fs::write(&model, b"GGUF").unwrap();
    for (n, text, audio, history_now, retry) in [
        (1, None, Some(SixHours), true, false),
        (2, Some(SevenDays), None, true, false),
        (3, None, Some(OneDay), false, false),
        (4, Some(ThirtyDays), Some(SevenDays), true, true),
    ] {
        let id = format!("meeting-v2-{n}");
        let mut doc = receipt(&id, 2);
        let original = RetentionPolicy {
            text,
            audio,
            audio_format: utterlane_desktop::retention::AudioFormat::M4aAacLc,
            import_max_seconds: None,
            import_max_mb: None,
        };
        doc["retention"] = serde_json::to_value(original).unwrap();
        write_receipt(&root, &id, &doc);
        let store = Store::open(&root).unwrap();
        let mut take = store
            .start(
                &id,
                PcmFormat {
                    sample_rate: 16_000,
                    channels: 1,
                },
            )
            .unwrap();
        take.append_pcm(&[1, 2, 3]).unwrap();
        let mut settings = Settings {
            keep_history: history_now,
            keep_audio: audio.is_none(),
            text_retention: OneHour,
            audio_retention: Forever,
            engine: Some(exe.clone()),
            model: Some(model.clone()),
            ..Settings::default()
        };
        if retry {
            settings.model = Some(root.join("unavailable.gguf"));
        }
        settings.save(&root).unwrap(); // Changed while the journal still belongs to the recorder.
        if n == 2 {
            take.finish().unwrap();
        } else {
            drop(take);
        }
        let journal = root.join(format!("capture-{id}.ulc"));
        let bytes = fs::read(&journal).unwrap();
        let mut outcome = cli(&root, &id);
        assert_eq!(manifest(&root, &id), original);
        if retry {
            assert!(!outcome.status.success());
            settings.model = Some(model.clone());
            settings.save(&root).unwrap();
            outcome = cli(&root, &id);
            let mut restricted = original;
            restricted.restrict(settings.retention_policy());
            assert_eq!(manifest(&root, &id), restricted);
        }
        assert!(
            outcome.status.success(),
            "{}",
            String::from_utf8_lossy(&outcome.stderr)
        );
        assert!(
            String::from_utf8(outcome.stdout)
                .unwrap()
                .contains("Bonjour.")
        );
        let job_id = format!("take-{id}");
        let jobs = JobStore::open(&root).unwrap();
        assert_eq!(jobs.result(&job_id).unwrap().is_some(), text.is_some());
        assert!(
            !root
                .join("transcription-jobs")
                .join(job_id)
                .join("result.json")
                .exists()
        );
        assert_eq!(fs::read(journal).unwrap(), bytes);
    }
}

#[test]
fn known_legacy_is_distinct_from_missing_damaged_or_downgraded_consent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let legacy = "meeting-123";
    assert_eq!(capture_consent::read(root, legacy).unwrap(), None);
    write_receipt(root, legacy, &receipt(legacy, 1));
    assert_eq!(capture_consent::read(root, legacy).unwrap(), None);
    let id = "meeting-v2-123";
    let mut settings = Settings {
        keep_history: false,
        engine: Some(root.join("unused.exe")),
        model: Some(root.join("unused.gguf")),
        ..Settings::default()
    };
    settings.save(root).unwrap();
    assert!(String::from_utf8_lossy(&cli(root, legacy).stderr).contains("History is off"));
    assert!(capture_consent::read(root, id).is_err());
    // Consent without an existing nonempty journal cannot create a job while History is disabled.
    let mut valid = receipt(id, 2);
    valid["retention"] =
        json!({"text":null,"audio":"OneHour","import_max_seconds":null,"import_max_mb":null});
    write_receipt(root, id, &valid);
    assert!(String::from_utf8_lossy(&cli(root, id).stderr).contains("History is off"));
    assert!(!root.join("transcription-jobs").exists());
    settings.keep_history = true;
    settings.save(root).unwrap();
    let mut value = receipt(id, 1);
    for malformed in [
        Value::Null,
        json!({}),
        json!({"audio":"SevenDays","text":"nonsense"}),
    ] {
        value["version"] = 2.into();
        value["retention"] = malformed;
        write_receipt(root, id, &value);
        assert!(capture_consent::read(root, id).is_err());
        assert!(!cli(root, id).status.success());
        assert!(
            !root
                .join(format!("transcription-jobs/take-{id}/job.json"))
                .exists()
        );
    }
    for version in [1, 2, 3] {
        write_receipt(root, id, &receipt(id, version));
        assert!(capture_consent::read(root, id).is_err());
    }
    fs::remove_file(root.join(format!("trackset-{id}/routes.json"))).unwrap();
    assert!(capture_consent::read(root, id).is_err());
}

#[test]
fn existing_managed_job_keeps_its_snapshot_and_cannot_be_widened_on_retry() {
    use utterlane_desktop::{transcription::EngineSelection, vocabulary::Vocabulary};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cfg = EngineSelection {
        executable: root.join("absent.exe"),
        model: root.join("absent.gguf"),
        language: None,
        resources: Default::default(),
    };
    let jobs = JobStore::open(root).unwrap();
    let mut original = Settings::default().retention_policy();
    original.text = None;
    original.audio = Some(SixHours);
    let id = "meeting-legacy-managed";
    jobs.enqueue_take_with_retention(id, &cfg, original)
        .unwrap();
    drop(jobs);
    let jobs = JobStore::open(root).unwrap();
    let mut wider = original;
    wider.text = Some(Forever);
    wider.audio = Some(Forever);
    let job = jobs.enqueue_take_with_retention(id, &cfg, wider).unwrap();
    assert_eq!(job.retention, Some(original));
    let vocab = Vocabulary::new(&[]).unwrap();
    assert!(jobs.run_with_retention(&job.id, &vocab, wider).is_err());
    assert_eq!(manifest(root, id), original);
    wider.audio = None;
    assert!(jobs.run_with_retention(&job.id, &vocab, wider).is_err());
    assert_eq!(manifest(root, id).text, None);
    assert_eq!(manifest(root, id).audio, None);
}

#[test]
fn legacy_first_recovery_never_inherits_present_history_settings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let exe = root.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
    let model = root.join("fixture.gguf");
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "--crate-name", "legacy_fixture"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/speaker/fixture_cli.rs"))
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    fs::write(&model, b"GGUF").unwrap();
    Settings {
        engine: Some(exe),
        model: Some(model),
        keep_history: true,
        keep_audio: true,
        ..Settings::default()
    }
    .save(&root)
    .unwrap();
    for (id, grouped) in [("meeting-old", false), ("lecture-old", true), ("meeting-old-pending", false)] {
        if grouped {
            write_receipt(&root, id, &receipt(id, 1));
        }
        let mut take = Store::open(&root)
            .unwrap()
            .start(
                id,
                PcmFormat {
                    sample_rate: 16000,
                    channels: 1,
                },
            )
            .unwrap();
        take.append_pcm(&[1, 2, 3]).unwrap();
        drop(take);
        let journal = root.join(format!("capture-{id}.ulc"));
        let before = fs::read(&journal).unwrap();
        if id == "meeting-old-pending" {
            let settings = Settings::load(&root).unwrap();
            let cfg = utterlane_desktop::transcription::EngineSelection {
                executable: settings.engine.unwrap(),
                model: settings.model.unwrap(),
                language: None,
                resources: Default::default(),
            };
            let old_job = JobStore::open(&root).unwrap().enqueue_take(id, &cfg).unwrap();
            assert_eq!(old_job.retention, None);
        }
        let out = cli(&root, id);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("Bonjour."));
        let policy = manifest(&root, id);
        assert_eq!((policy.text, policy.audio), (None, None));
        let jobs = JobStore::open(&root).unwrap();
        assert!(jobs.result(&format!("take-{id}")).unwrap().is_none());
        assert_eq!(fs::read(journal).unwrap(), before);
    }

    use utterlane_desktop::notes::{self, Destination, NotesPreferences};
    let id = "take-100";
    let prefs = NotesPreferences::selected(
        Destination::Folder(root.clone()),
        String::new(),
        String::new(),
    )
    .unwrap();
    notes::prepare(&root, id, std::time::SystemTime::now(), &prefs).unwrap();
    let mut take = Store::open(&root)
        .unwrap()
        .start(
            id,
            PcmFormat {
                sample_rate: 16000,
                channels: 1,
            },
        )
        .unwrap();
    take.append_pcm(&[1, 2, 3]).unwrap();
    drop(take);
    assert!(String::from_utf8_lossy(&cli(&root, id).stderr).contains("--keep-text-one-hour"));
    assert!(
        !root
            .join(format!("transcription-jobs/take-{id}/job.json"))
            .exists()
    );
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
            .arg("--data-dir")
            .arg(&root)
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["transcribe", id, "--keep-text-one-hour"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let policy = manifest(&root, id);
    assert_eq!((policy.text, policy.audio), (Some(OneHour), None));
    for _ in 0..2 {
        assert!(run(&["notes", "deliver", id]).status.success());
    }
    assert_eq!(
        fs::read_to_string(root.join(format!("{id}.md")))
            .unwrap()
            .matches("Bonjour.")
            .count(),
        1
    );
}

#[test]
fn a_manifestless_legacy_notes_result_is_not_hidden_by_first_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let id = "take-100";
    let dir = root.join(format!("transcription-jobs/take-{id}"));
    fs::create_dir_all(&dir).unwrap();
    let result = br#"{"raw":"previous","corrected":"Previous note.","recovery_warning":null}"#;
    fs::write(dir.join("result.json"), result).unwrap();
    Settings {
        engine: Some(root.join("missing.exe")),
        model: Some(root.join("missing.gguf")),
        ..Settings::default()
    }
    .save(root)
    .unwrap();
    let out = cli(root, id);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Previous note."));
    assert_eq!(fs::read(dir.join("result.json")).unwrap(), result);
    assert!(!dir.join("retention-v1").exists());
}

#[test]
fn pending_legacy_take_retry_does_not_adopt_a_new_modes_text_or_audio_preferences() {
    use utterlane_desktop::{
        retention::{self, ArchiveOutcome},
        transcription::{EngineSelection, JobStatus},
        vocabulary::Vocabulary,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let id = "lecture-old-pending";
    let engine = root.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
    let model = root.join("fixture.gguf");
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "--crate-name", "legacy_retry_fixture"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/speaker/fixture_cli.rs"))
            .arg("-o")
            .arg(&engine)
            .status()
            .unwrap()
            .success()
    );
    fs::write(&model, b"GGUF").unwrap();
    let cfg = EngineSelection {
        executable: engine,
        model,
        language: None,
        resources: Default::default(),
    };
    let mut take = Store::open(&root)
        .unwrap()
        .start(
            id,
            PcmFormat {
                sample_rate: 16000,
                channels: 1,
            },
        )
        .unwrap();
    take.append_pcm(&[1, 2, 3]).unwrap();
    drop(take);
    let journal = root.join(format!("capture-{id}.ulc"));
    let before = fs::read(&journal).unwrap();
    Settings {
        keep_history: false,
        keep_audio: true,
        ..Settings::default()
    }
    .save(&root)
    .unwrap();
    let job = JobStore::open(&root)
        .unwrap()
        .enqueue_take(id, &cfg)
        .unwrap();
    assert_eq!(job.retention, None);
    let changed = Settings {
        keep_history: true,
        keep_audio: true,
        ..Settings::default()
    };
    changed.save(&root).unwrap();
    let jobs = JobStore::open(&root).unwrap();
    let result = jobs
        .spawn_with_retention(
            &job.id,
            Vocabulary::new(&[]).unwrap(),
            Settings::load(&root).unwrap().retention_policy(),
        )
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert!(result.corrected.contains("Bonjour."));
    assert_eq!(jobs.get(&job.id).unwrap().status, JobStatus::Completed);
    assert!(jobs.result(&job.id).unwrap().is_none());
    assert_eq!(
        retention::archive_live_track(&root, &job.id, 0, 0, |_| panic!("audio must not be copied"))
            .unwrap(),
        ArchiveOutcome::NotRetained
    );
    let policy = manifest(&root, id);
    assert_eq!((policy.text, policy.audio), (None, None));
    assert_eq!(fs::read(journal).unwrap(), before);
}

#[test]
fn missing_job_policy_can_only_use_the_verified_capture_receipt_on_managed_retry() {
    use utterlane_desktop::{transcription::EngineSelection, vocabulary::Vocabulary};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let id = "meeting-v2-12345";
    let mut doc = receipt(id, 2);
    doc["retention"] =
        json!({"audio":"SixHours","text":null,"import_max_mb":null,"import_max_seconds":null});
    write_receipt(root, id, &doc);
    let jobs = JobStore::open(root).unwrap();
    let job = jobs
        .enqueue_take(
            id,
            &EngineSelection {
                executable: root.join("absent.exe"),
                model: root.join("absent.gguf"),
                language: None,
                resources: Default::default(),
            },
        )
        .unwrap();
    let path = root
        .join("transcription-jobs")
        .join(&job.id)
        .join("job.json");
    let mut legacy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("retention");
    fs::write(path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let requested = Settings {
        keep_history: true,
        keep_audio: true,
        audio_retention: OneHour,
        ..Settings::default()
    }
    .retention_policy();
    assert!(
        jobs.run_with_retention(&job.id, &Vocabulary::new(&[]).unwrap(), requested)
            .is_err()
    );
    let saved = manifest(root, id);
    assert_eq!((saved.text, saved.audio), (None, Some(OneHour)));
}
