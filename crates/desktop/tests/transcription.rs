use capture_store::{PcmFormat, Store};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use tempfile::tempdir;
use utterlane_desktop::{
    settings::Settings,
    transcription::{
        EngineSelection, JobStatus, JobStore, discover, discover_imports, run_command,
    },
    vocabulary::Vocabulary,
};

fn selection(root: &Path) -> EngineSelection {
    EngineSelection {
        executable: root.join("missing.exe"),
        model: root.join("missing.gguf"),
        language: None,
        resources: Default::default(),
    }
}

#[test]
fn corrupt_result_is_inspectable_and_retry_reaches_the_engine_without_losing_evidence() {
    let dir = tempdir().unwrap();
    let store = JobStore::open(dir.path()).unwrap();
    let job = store
        .enqueue_take("retained", &selection(dir.path()))
        .unwrap();
    let receipt = dir
        .path()
        .join("transcription-jobs")
        .join(&job.id)
        .join("result.json");
    for damaged in [
        b"{".as_slice(),
        br#"{"raw":"","corrected":"","recovery_warning":null}"#,
    ] {
        fs::write(&receipt, damaged).unwrap();
        let listing = store.scan().unwrap();
        assert_eq!(listing.jobs.len(), 1);
        assert_ne!(listing.jobs[0].status, JobStatus::Completed);
        assert!(store.result(&job.id).is_err());
        let err = store
            .run(&job.id, &Vocabulary::new(&[]).unwrap())
            .unwrap_err();
        assert!(err.to_string().contains("Locate selected file"), "{err}");
        assert_eq!(fs::read(&receipt).unwrap(), damaged);
    }
}

#[test]
fn interrupted_export_is_cleaned_only_after_its_worker_releases_the_lock() {
    let dir = tempdir().unwrap();
    let jobs = JobStore::open(dir.path()).unwrap();
    let take = jobs.enqueue_take("owned", &selection(dir.path())).unwrap();
    let private = dir.path().join("transcription-jobs").join(&take.id);
    let lock = fs::File::create(private.join("worker.lock")).unwrap();
    lock.try_lock().unwrap();
    let scratch = private.join("working.wav");
    fs::write(&scratch, b"synthetic partial export").unwrap();
    assert_eq!(
        jobs.run(&take.id, &Vocabulary::new(&[]).unwrap())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(jobs.list().unwrap().len(), 1);
    assert!(scratch.exists());
    drop(lock);
    let broken = dir.path().join("transcription-jobs").join("take-broken");
    fs::create_dir(&broken).unwrap();
    fs::write(broken.join("job.json"), b"{").unwrap();
    let listed = jobs.scan().unwrap();
    assert_eq!(listed.jobs.len(), 1);
    assert_eq!(listed.unavailable.len(), 1);
    assert_eq!(listed.unavailable[0].0, "take-broken");
    assert!(!scratch.exists());
}

fn wav(root: &Path, path: &Path) {
    let captures = Store::open(root).unwrap();
    let mut recorder = captures
        .start(
            "fixture",
            PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
    recorder.append_pcm(&[0; 128]).unwrap();
    recorder.finish().unwrap();
    captures
        .recover("fixture")
        .unwrap()
        .write_wav(&mut fs::File::create(path).unwrap())
        .unwrap();
}

#[test]
fn discovery_checks_contents_reports_skips_and_does_not_follow_links() {
    let dir = tempdir().unwrap();
    let input = dir.path().join("inputs");
    let nested = input.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let good = nested.join("voice.WAV");
    wav(dir.path(), &good);
    fs::write(input.join("wrong.wav"), b"not wave").unwrap();
    fs::write(input.join("not-an-import.mp3"), b"MPEG").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&input, nested.join("loop")).unwrap();
    let found = discover(&input).unwrap();
    assert_eq!(found.files.len(), 1);
    assert_eq!(
        found.files[0].canonicalize().unwrap(),
        good.canonicalize().unwrap()
    );
    assert_eq!(found.skipped.len(), if cfg!(unix) { 3 } else { 2 });
}

#[test]
fn discovery_does_not_authorize_a_replacement_at_enqueue() {
    let sandbox = tempdir().unwrap();
    let root = sandbox.path();
    let path = root.join("voice.wav");
    wav(root, &path);
    let selected = discover_imports(&path).unwrap().files.pop().unwrap();
    let moved = root.join("original.wav");
    fs::rename(&path, &moved).unwrap();
    fs::copy(moved, &path).unwrap();
    let jobs = JobStore::open(root).unwrap();
    let policy = Settings::default().retention_policy();
    let result = jobs.enqueue_discovered_with_retention(&selected, &selection(root), policy);
    assert!(
        result.is_err(),
        "discovery authorized a different file: {result:?}"
    );
    assert!(jobs.list().unwrap().is_empty());
}

#[test]
fn cli_import_reuses_only_the_selected_version_of_a_pending_file() {
    let sandbox = tempdir().unwrap();
    let root = sandbox.path();
    let path = root.join("voice.wav");
    wav(root, &path);
    let config = selection(root);
    let settings = Settings {
        engine: Some(config.executable),
        model: Some(config.model),
        ..Settings::default()
    };
    let import = || {
        assert!(run_command(root, &settings, "import", &[path.to_str().unwrap().into()]).is_err());
    };
    let jobs = JobStore::open(root).unwrap();
    import();
    let old = jobs.list().unwrap().pop().unwrap();
    let moved = root.join("original.wav");
    fs::rename(&path, &moved).unwrap();
    fs::copy(&moved, &path).unwrap();
    import();
    import();
    let pending = jobs.list().unwrap();
    assert_eq!(
        pending.len(),
        2,
        "reimport must reuse only the replacement job"
    );
    let new = pending.iter().find(|j| j.id != old.id).unwrap();
    jobs.import_reference(&new.id)
        .unwrap()
        .unwrap()
        .open_verified()
        .unwrap();
    let error = jobs
        .run(&old.id, &Vocabulary::new(&[]).unwrap())
        .unwrap_err();
    assert!(error.to_string().contains("changed"), "{error}");
}

#[test]
fn reselecting_a_legacy_damaged_import_requires_a_recorded_identity_to_reuse_it() {
    for has_identity in [true, false] {
        let sandbox = tempdir().unwrap();
        let root = sandbox.path();
        let path = root.join("voice.wav");
        wav(root, &path);
        let jobs = JobStore::open(root).unwrap();
        let cfg = selection(root);
        let old = jobs.enqueue_file(&path, &cfg).unwrap();
        let dir = root.join("transcription-jobs").join(&old.id);
        if !has_identity {
            let manifest = dir.join("job.json");
            let mut legacy: serde_json::Value =
                serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
            legacy.as_object_mut().unwrap().remove("import_version");
            fs::write(manifest, serde_json::to_vec(&legacy).unwrap()).unwrap();
        }
        fs::write(dir.join("result.json"), b"{").unwrap();
        let settings = Settings {
            engine: Some(cfg.executable),
            model: Some(cfg.model),
            ..Settings::default()
        };
        assert!(run_command(root, &settings, "import", &[path.to_str().unwrap().into()]).is_err());
        assert_eq!(jobs.list().unwrap().len(), if has_identity { 1 } else { 2 });
        assert_eq!(fs::read(dir.join("result.json")).unwrap(), b"{");
        if !has_identity {
            let original = jobs.import_reference(&old.id).unwrap().unwrap();
            assert!(
                original.open_verified().is_err(),
                "an unstamped job was rebound"
            );
        }
    }
}

#[test]
fn failed_jobs_remain_pending_with_selections_and_sources_after_restart() {
    let dir = tempdir().unwrap();
    let wav_path = dir.path().join("example.wav");
    wav(dir.path(), &wav_path);
    let original = fs::read(&wav_path).unwrap();
    let config = selection(dir.path());
    let jobs = JobStore::open(dir.path()).unwrap();
    let file = jobs.enqueue_file(&wav_path, &config).unwrap();
    let take = jobs.enqueue_take("fixture", &config).unwrap();
    let vocabulary = Vocabulary::new(&[]).unwrap();
    for job in [&file, &take] {
        assert!(jobs.run(&job.id, &vocabulary).is_err());
        assert!(jobs.result(&job.id).unwrap().is_none());
    }
    drop(jobs);
    let jobs = JobStore::open(dir.path()).unwrap();
    let pending = jobs.list().unwrap();
    assert_eq!(pending.len(), 2);
    assert!(
        pending
            .iter()
            .all(|j| j.status == JobStatus::Pending && j.selection == config)
    );
    assert_eq!(jobs.enqueue_take("fixture", &config).unwrap().id, take.id);
    assert_eq!(fs::read(wav_path).unwrap(), original);
    assert_eq!(
        Store::open(dir.path())
            .unwrap()
            .recover("fixture")
            .unwrap()
            .summary()
            .frames,
        128
    );
    assert!(jobs.get("../escape").is_err());
}

#[test]
#[ignore = "requires explicit local CrispASR, GGUF and public JFK fixture"]
fn recognizes_file_and_recovered_take_once_preserving_raw_and_corrected_results() {
    let dir = tempdir().unwrap();
    let var = |k| PathBuf::from(env::var_os(k).unwrap());
    let path = var("UTTERLANE_TEST_JFK_WAV");
    let config = EngineSelection {
        executable: var("UTTERLANE_TEST_CRISPASR"),
        model: var("UTTERLANE_TEST_GGUF"),
        language: None,
        resources: Default::default(),
    };
    let source = fs::read(&path).unwrap();
    let data = source.windows(4).position(|x| x == b"data").unwrap();
    let len = u32::from_le_bytes(source[data + 4..data + 8].try_into().unwrap()) as usize;
    let samples: Vec<_> = source[data + 8..data + 8 + len]
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    let captures = Store::open(dir.path()).unwrap();
    let mut take = captures
        .start(
            "speech",
            PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
    take.append_pcm(&samples).unwrap();
    drop(take); // An unexpected exit left the authoritative recording unfinished.
    let jobs = JobStore::open(dir.path()).unwrap();
    let imported = dir.path().join("folder");
    fs::create_dir(&imported).unwrap();
    let external = imported.join("public speech.wav");
    fs::copy(&path, &external).unwrap();
    fs::write(imported.join("unsupported.txt"), b"skip").unwrap();
    let preferences = Settings {
        engine: Some(config.executable.clone()),
        model: Some(config.model.clone()),
        vocabulary: vec![("Americans".into(), "Americans [reviewed]".into())],
        ..Settings::default()
    };
    // Retained text requires a policy at submission. A retry cannot add retention to a legacy pending import.
    let file = jobs
        .enqueue_file_with_retention(&external, &selection(dir.path()), preferences.retention_policy())
        .unwrap();
    let saved = jobs.enqueue_take("speech", &config).unwrap();
    let vocab = || Vocabulary::new(&[("Americans".into(), "Americans [reviewed]".into())]).unwrap();
    run_command(
        dir.path(),
        &preferences,
        "import",
        &[imported.to_str().unwrap().into()],
    )
    .unwrap();
    let recognized = jobs.result(&file.id).unwrap().unwrap();
    assert!(recognized.corrected.contains("[reviewed]"));
    let recovered = jobs
        .spawn(&saved.id, vocab())
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert!(recognized.raw.to_lowercase().contains("fellow americans"));
    assert!(recovered.corrected.contains("Americans [reviewed]"));
    assert_eq!(recognized.raw, recovered.raw);
    assert!(!recovered.raw.contains("[reviewed]"));
    assert!(recovered.recovery_warning.is_some());
    let no_models = Settings::default();
    run_command(dir.path(), &no_models, "jobs", &[]).unwrap();
    run_command(dir.path(), &no_models, "transcribe", &["speech".into()]).unwrap();
    run_command(
        dir.path(),
        &no_models,
        "result",
        std::slice::from_ref(&saved.id),
    )
    .unwrap();
    let reopened = JobStore::open(dir.path()).unwrap();
    let same = reopened
        .enqueue_take("speech", &selection(dir.path()))
        .unwrap();
    assert_eq!(same.id, saved.id);
    assert_eq!(same.status, JobStatus::Completed);
    assert_eq!(
        reopened
            .run(&same.id, &Vocabulary::new(&[]).unwrap())
            .unwrap(),
        recovered
    );
    assert_eq!(reopened.result(&same.id).unwrap().unwrap(), recovered);
    assert_eq!(reopened.list().unwrap().len(), 2);
    assert_eq!(fs::read(path).unwrap(), source);
    assert_eq!(
        captures.recover("speech").unwrap().summary().frames,
        samples.len() as u64
    );
}
