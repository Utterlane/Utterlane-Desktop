use capture_store::{PcmFormat, Store};
use std::{fs, io, path::Path, process::Command, time::SystemTime};
use utterlane_desktop::{
    retention,
    settings::Settings,
    transcription::{EngineSelection, JobResult, JobStatus, JobStore},
    vocabulary::Vocabulary,
};

fn missing_engine(root: &Path) -> EngineSelection {
    EngineSelection {
        executable: root.join(format!("fixture{}", std::env::consts::EXE_SUFFIX)),
        model: root.join("fixture.gguf"),
        language: None,
        resources: Default::default(),
    }
}

fn damaged_copies(dir: &Path) -> Vec<Vec<u8>> {
    let mut copies: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("result.damaged-")
        })
        .map(|entry| fs::read(entry.path()).unwrap())
        .collect();
    copies.sort();
    copies
}

#[test]
fn only_successful_explicit_retries_preserve_then_replace_the_damaged_legacy_result() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = JobStore::open(&root).unwrap();
    let captures = Store::open(&root).unwrap();
    let mut recording = captures
        .start(
            "lost",
            PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
    recording.append_pcm(&[1, 2, 3]).unwrap();
    recording
        .commit_segment(0, 3, "committed live words")
        .unwrap();
    drop(recording);
    let journal = root.join("capture-lost.ulc");
    let original_audio = fs::read(&journal).unwrap();
    let cfg = missing_engine(&root);
    let job = store.enqueue_take("lost", &cfg).unwrap();
    let dir = root.join("transcription-jobs").join(&job.id);
    let path = dir.join("result.json");
    let vocab = Vocabulary::new(&[]).unwrap();
    let first = b"{first truncated";
    fs::write(&path, first).unwrap();
    let (damaged, visible) = store.read_job(&job.id).unwrap();
    assert_eq!(damaged.status, JobStatus::DamagedResult);
    assert!(visible.is_none());
    assert_eq!(
        store.result(&job.id).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(store.scan().unwrap().jobs.len(), 1);
    assert!(damaged_copies(&dir).is_empty());
    let err = store.run(&job.id, &vocab).unwrap_err();
    assert!(err.to_string().contains("Locate selected file"), "{err}");
    assert!(damaged_copies(&dir).is_empty());
    assert_eq!(fs::read(&path).unwrap(), first);
    fs::write(&cfg.model, b"GGUF").unwrap();
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "--crate-name", "damage_fixture"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/speaker/fixture_cli.rs"))
            .arg("-o")
            .arg(&cfg.executable)
            .status()
            .unwrap()
            .success()
    );
    let second = br#"{"raw":" ","corrected":"older","recovery_warning":null}"#;
    for damage in [first.as_slice(), second] {
        fs::write(&path, damage).unwrap();
        // This sidecar has the right job ID and byte lengths but described the *previous* voice assignment.
        fs::write(dir.join("speaker-labels.json"), format!(r#"{{"job_id":"{}","spans":[{{"start_ms":0,"end_ms":100,"speaker":2,"text_bytes":18}}]}}"#,job.id)).unwrap();
        let result = store
            .run_with_retention(&job.id, &vocab, Settings::default().retention_policy())
            .unwrap();
        assert_eq!(result.raw, "Bonjour. 世界。");
        assert_eq!(store.get(&job.id).unwrap().status, JobStatus::Completed);
        assert_eq!(store.result(&job.id).unwrap(), Some(result.clone()));
        assert!(store.speaker_labels(&job.id, &result).unwrap().is_none());
    }
    fs::remove_file(&cfg.executable).unwrap();
    assert_eq!(store.run(&job.id, &vocab).unwrap().raw, "Bonjour. 世界。");
    let mut expected = vec![first.to_vec(), second.to_vec()];
    expected.sort();
    assert_eq!(damaged_copies(&dir), expected);
    assert_eq!(fs::read(journal).unwrap(), original_audio);
    assert_eq!(captures.recover("lost").unwrap().summary().segments, 1);
}

#[test]
fn malformed_managed_text_is_visible_as_damage_only_while_eligible_and_is_never_resurrected() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cfg = missing_engine(root);
    let store = JobStore::open(root).unwrap();
    let policy = Settings::default().retention_policy();
    let job = store
        .enqueue_take_with_retention("meeting", &cfg, policy)
        .unwrap();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let plain = JobResult {
        raw: "initial".into(),
        corrected: "Initial".into(),
        recovery_warning: None,
    };
    retention::publish_result(root, &job.id, policy, now, &plain).unwrap();
    let dir = root.join("transcription-jobs").join(&job.id);
    let payload = dir.join("retention-v1/text.json");
    fs::write(dir.join("result.json"), serde_json::to_vec(&plain).unwrap()).unwrap();
    for corrupt in [b"{".as_slice(), br#"{"raw":"","corrected":"x"}"#] {
        fs::write(&payload, corrupt).unwrap();
        assert_eq!(store.get(&job.id).unwrap().status, JobStatus::DamagedResult);
        assert_eq!(
            store.result(&job.id).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let err = store
            .run_with_retention(&job.id, &Vocabulary::new(&[]).unwrap(), policy)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&payload).unwrap(), corrupt);
        assert!(damaged_copies(&dir).is_empty());
    }
    retention::expire(root, &job.id, u64::MAX).unwrap();
    assert_eq!(store.get(&job.id).unwrap().status, JobStatus::Completed);
    assert!(store.result(&job.id).unwrap().is_none());
    assert_eq!(
        store
            .run(&job.id, &Vocabulary::new(&[]).unwrap())
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(!payload.exists());
}

#[test]
fn imported_results_restore_the_source_path_without_trusting_a_substitute_or_unverified_legacy_file() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let captures = Store::open(&root).unwrap();
    let mut take = captures
        .start(
            "fixture",
            PcmFormat {
                sample_rate: 8000,
                channels: 1,
            },
        )
        .unwrap();
    take.append_pcm(&[1, 2, 3]).unwrap();
    take.finish().unwrap();
    let wav = root.join("import.wav");
    captures
        .recover("fixture")
        .unwrap()
        .write_wav(&mut fs::File::create(&wav).unwrap())
        .unwrap();
    let original = fs::read(&wav).unwrap();
    let policy = Settings {
        keep_audio: true,
        ..Settings::default()
    }
    .retention_policy();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let jobs = JobStore::open(&root).unwrap();
    let config = missing_engine(&root);
    let plain = JobResult {
        raw: "saved".into(),
        corrected: "saved".into(),
        recovery_warning: None,
    };
    let enqueue = || {
        let job = jobs
            .enqueue_file_with_retention(&wav, &config, policy)
            .unwrap();
        retention::publish_result(&root, &job.id, policy, now, &plain).unwrap();
        job
    };
    let stable = enqueue();
    let changed = enqueue();
    let legacy = enqueue();
    let manifest_path = root
        .join("transcription-jobs")
        .join(&legacy.id)
        .join("job.json");
    let mut old: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("import_version");
    fs::write(manifest_path, serde_json::to_vec(&old).unwrap()).unwrap();
    let reopened = JobStore::open(&root).unwrap();
    let reference = |id| reopened.import_reference(id).unwrap().unwrap();
    assert_eq!(reference(&legacy.id).path(), wav);
    assert!(reference(&legacy.id).with_file(|_| Ok(())).is_err());
    reference(&stable.id).with_file(|_| Ok(())).unwrap();
    let moved = root.join("moved.wav");
    fs::rename(&wav, &moved).unwrap();
    assert_eq!(reference(&stable.id).path(), wav);
    assert!(reference(&stable.id).with_file(|_| Ok(())).is_err());
    let mut replaced = original.clone();
    replaced[44] = 99;
    fs::write(&wav, &replaced).unwrap();
    // Set a deterministic, different modification time even on filesystems with coarse timestamps.
    fs::OpenOptions::new()
        .write(true)
        .open(&wav)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100000))
        .unwrap();
    assert!(reference(&changed.id).with_file(|_| Ok(())).is_err());
    assert_eq!(jobs.archive_import_audio(&changed.id, now).unwrap(), retention::ArchiveOutcome::NotRetained);
    assert!(
        retention::open_audio(&root, &changed.id, 0, now)
            .unwrap()
            .is_none()
    );
    assert_eq!(jobs.result(&changed.id).unwrap(), Some(plain));
    assert_eq!(fs::read(&wav).unwrap(), replaced);
    retention::expire(&root, &stable.id, u64::MAX).unwrap();
    assert_eq!(fs::read(moved).unwrap(), original);
    assert_eq!(fs::read(wav).unwrap(), replaced);
}

#[test]
fn cli_snapshots_language_without_inventing_legacy_take_consent() {
    use utterlane_desktop::transcription::run_command;
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let cfg = missing_engine(&root);
    let mut settings = Settings {
        recognition_language: Some("fr".into()),
        engine: Some(cfg.executable),
        model: Some(cfg.model),
        ..Settings::default()
    };
    let take = "lecture-example";
    settings.keep_history = false;
    assert!(run_command(&root, &settings, "transcribe", &[take.into()]).is_err());
    assert!(!root.join("transcription-jobs").exists());
    settings.keep_history = true;
    assert!(run_command(&root, &settings, "transcribe", &[take.into()]).is_err());
    let store = JobStore::open(&root).unwrap();
    let id = format!("take-{take}");
    let job = store.get(&id).unwrap();
    assert_eq!(job.selection.language.as_deref(), Some("fr"));
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join("transcription-jobs").join(id).join("job.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        manifest["retention"],
        serde_json::json!({
            "text": null, "audio": null, "import_max_seconds": null, "import_max_mb": null,
        })
    );
}
