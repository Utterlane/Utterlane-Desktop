use std::{fs, io::Write, path::Path};
use utterlane_desktop::{
    retention::{self, ArchiveOutcome, RetentionWindow},
    settings::Settings,
    transcription::JobResult,
};

fn job(root: &Path, id: &str) -> std::path::PathBuf {
    let dir = root.join("transcription-jobs").join(id);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn result() -> JobResult {
    JobResult {
        raw: "raw synthetic text".into(),
        corrected: "Synthetic\ntext.".into(),
        recovery_warning: None,
    }
}

#[test]
fn wav_receipt_never_adopts_or_expires_compressed_names() {
    let root = tempfile::tempdir().unwrap();
    let id = "take-older";
    let dir = job(root.path(), id).join("retention-v1");
    let policy = Settings {
        audio_retention: RetentionWindow::OneHour,
        ..Default::default()
    }.retention_policy();
    retention::publish_result(root.path(), id, policy, 1, &result()).unwrap();
    let receipt: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("receipt.json")).unwrap()).unwrap();
    for field in ["audio_published", "awaiting_text"] {
        assert!(receipt.get(field).is_none(), "0.5.0 cannot read a WAV receipt containing {field}");
    }
    assert!(receipt["policy"].get("audio_format").is_none());
    fs::write(dir.join("track-0.m4a"), b"not receipt-owned").unwrap();
    fs::write(dir.join("track-0.aac.json"), b"not a descriptor").unwrap();
    assert!(retention::status(root.path(), id, 2).unwrap().unwrap().audio_tracks.is_empty());
    retention::expire(root.path(), id, 3601).unwrap();
    assert!(dir.join("audio-expired").is_file());
    assert_eq!(fs::read(dir.join("track-0.m4a")).unwrap(), b"not receipt-owned");
    assert_eq!(fs::read(dir.join("track-0.aac.json")).unwrap(), b"not a descriptor");
}

fn wave(root: &Path) -> std::path::PathBuf {
    // Two seconds of mono, 8-bit PCM at 8 kHz; whole-file size is 16,044 bytes.
    let path = root.join("original.wav");
    let mut bytes = Vec::from(*b"RIFF");
    bytes.extend(16036u32.to_le_bytes());
    bytes.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(b"\x01\0\x08\0data");
    bytes.extend(16000u32.to_le_bytes());
    bytes.resize(16044, 128);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn one_hour_text_policy_expires_without_touching_recovery_or_legacy() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let captures = capture_store::Store::open(root).unwrap();
    let mut take = captures
        .start(
            "dictation-new",
            capture_store::PcmFormat {
                sample_rate: 16000,
                channels: 1,
            },
        )
        .unwrap();
    take.append_pcm(&[1, 2, 3]).unwrap();
    drop(take);
    let journal = root.join("capture-dictation-new.ulc");
    let before = fs::read(&journal).unwrap();
    let legacy = job(root, "take-legacy").join("result.json");
    fs::write(&legacy, b"legacy result").unwrap();
    let id = "take-dictation-new";
    let dir = job(root, id);
    let policy = Settings {
        text_retention: RetentionWindow::OneHour,
        keep_audio: false,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 100, &result()).unwrap();
    assert_eq!(
        retention::read_text(root, id, 3699).unwrap(),
        Some(result())
    );
    assert_eq!(retention::read_text(root, id, 3700).unwrap(), None);
    assert_eq!(
        retention::archive_live_track(root, id, 0, 100, |_| panic!("audio off")).unwrap(),
        ArchiveOutcome::NotRetained
    );
    retention::expire(root, id, 3700).unwrap();
    assert!(!dir.join("retention-v1/text.json").exists());
    assert!(!dir.join("result.json").exists());
    assert!(!dir.join("speaker.lock").exists());
    assert_eq!(retention::read_text(root, id, 101).unwrap(), None);
    assert!(
        retention::status(root, id, 3700)
            .unwrap()
            .unwrap()
            .completed
    );
    assert!(
        retention::status(root, "take-legacy", 4000)
            .unwrap()
            .is_none()
    );
    retention::expire(root, "take-legacy", 4000).unwrap();
    assert!(retention::publish_result(root, "take-legacy", policy, 0, &result()).is_err());
    assert_eq!(fs::read(legacy).unwrap(), b"legacy result");
    assert_eq!(fs::read(journal).unwrap(), before);
    assert_eq!(
        captures.recover("dictation-new").unwrap().summary().frames,
        3
    );
}

#[test]
fn importing_with_live_audio_retention_never_publishes_or_deletes_audio() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let original = wave(root);
    let bytes = fs::read(&original).unwrap();
    let id = "file-reference";
    let dir = job(root, id);
    let policy = Settings {
        keep_audio: true,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 10, &result()).unwrap();
    assert_eq!(
        retention::archive_import(root, id, 10, &original).unwrap(),
        ArchiveOutcome::NotRetained
    );
    assert_eq!(retention::read_text(root, id, 11).unwrap(), Some(result()));
    assert!(
        retention::status(root, id, 11)
            .unwrap()
            .unwrap()
            .audio_tracks
            .is_empty()
    );
    assert!(!dir.join("retention-v1/track-0.wav").exists());
    assert!(!dir.join("retention-v1/audio.part").exists());
    retention::expire(root, id, u64::MAX).unwrap();
    assert!(retention::read_text(root, id, 11).unwrap().is_none());
    assert_eq!(fs::read(&original).unwrap(), bytes);
}

#[test]
fn preexisting_import_tracks_remain_readable_until_their_original_deadline() {
    use std::io::Read;
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let external = tempfile::tempdir().unwrap();
    let original = wave(external.path());
    let bytes = fs::read(&original).unwrap();
    let id = "file-legacy";
    let dir = job(root, id).join("retention-v1");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("receipt.json"), br#"{"version":1,"id":"file-legacy","published":10,"policy":{"text":null,"audio":"OneHour","import_max_seconds":null,"import_max_mb":null}}"#).unwrap();
    for name in ["completed", "audio.lock", "text.lock"] {
        fs::write(dir.join(name), []).unwrap();
    }
    fs::write(dir.join("track-0.wav"), &bytes).unwrap();
    let mut retained = Vec::new();
    retention::open_audio(root, id, 0, 3609)
        .unwrap()
        .unwrap()
        .read_to_end(&mut retained)
        .unwrap();
    assert_eq!(retained, bytes);
    retention::expire(root, id, 3610).unwrap();
    assert!(!dir.join("track-0.wav").exists());
    assert_eq!(fs::read(original).unwrap(), bytes);
}

#[test]
fn retry_rejects_a_replacement_before_starting_recognition() {
    use utterlane_desktop::{
        transcription::{EngineSelection, JobStore},
        vocabulary::Vocabulary,
    };
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let original = wave(external.path());
    let jobs = JobStore::open(root.path()).unwrap();
    let job = jobs
        .enqueue_file(
            &original,
            &EngineSelection {
                executable: root.path().join("absent.exe"),
                model: root.path().join("absent.gguf"),
                language: None,
                resources: Default::default(),
            },
        )
        .unwrap();
    fs::rename(&original, external.path().join("moved.wav")).unwrap();
    let voc = Vocabulary::new(&[]).unwrap();
    assert!(jobs.run(&job.id, &voc).is_err());
    wave(external.path());
    fs::OpenOptions::new()
        .append(true)
        .open(&original)
        .unwrap()
        .write_all(b"other")
        .unwrap();
    let err = jobs.run(&job.id, &voc).unwrap_err();
    assert!(err.to_string().contains("changed"), "{err}");
    assert!(jobs.result(&job.id).unwrap().is_none());
}

#[test]
fn cli_import_retry_honors_the_shorter_text_window_without_archiving_audio() {
    use std::process::Command;
    use utterlane_desktop::recording::{self, InputFormat, PcmSink};
    use utterlane_desktop::transcription::JobStore;

    let app = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let mut sink = PcmSink::new(external.path(), "fixture").unwrap();
    sink.accept(InputFormat { sample_rate: 16000, channels: 1 }, &[1, 2, 3]).unwrap();
    sink.finish().unwrap();
    let original = external.path().join("voice.wav");
    recording::export_wav(external.path(), "fixture", &original).unwrap();
    let bytes = fs::read(&original).unwrap();
    let fixture = external.path().join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
    let model = external.path().join("fixture.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let mut settings = Settings {
        engine: Some(fixture.clone()), model: Some(model), keep_audio: true,
        text_retention: RetentionWindow::Forever, ..Settings::default()
    };
    settings.save(app.path()).unwrap();
    let import = || Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
        .arg("--data-dir").arg(app.path()).arg("import").arg(&original).output().unwrap();
    assert!(!import().status.success());
    settings.text_retention = RetentionWindow::OneHour;
    settings.save(app.path()).unwrap();
    assert!(Command::new("rustc").args(["--edition=2024", "-o"]).arg(fixture)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/speaker/fixture_cli.rs"))
        .status().unwrap().success());
    let retry = import();
    assert!(retry.status.success(), "{}", String::from_utf8_lossy(&retry.stderr));
    assert!(String::from_utf8(retry.stdout).unwrap().contains("Bonjour."));
    let store = JobStore::open(app.path()).unwrap();
    let jobs = store.list().unwrap();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    assert_eq!(job.retention.unwrap().text, Some(RetentionWindow::OneHour));
    assert_eq!(job.retention.unwrap().audio, None);
    assert!(retention::status(app.path(), &job.id, 0).unwrap().unwrap().audio_tracks.is_empty());
    assert_eq!(fs::read(original).unwrap(), bytes);
}

#[test]
fn lecture_tracks_follow_global_audio_retention_and_ignore_import_caps() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut settings = Settings {
        keep_history: false,
        keep_audio: false,
        audio_retention: RetentionWindow::OneHour,
        import_max_seconds: Some(0.0),
        import_max_mb: Some(0.0),
        ..Default::default()
    };
    let id = "take-lecture-private";
    job(root, id);
    retention::publish_result(root, id, settings.retention_policy(), 20, &result()).unwrap();
    assert_eq!(retention::read_text(root, id, 20).unwrap(), None);
    assert_eq!(
        retention::archive_live_track(root, id, 0, 20, |_| panic!("lecture audio off")).unwrap(),
        ArchiveOutcome::NotRetained
    );
    settings.keep_audio = true;
    let id = "take-lecture-tracks";
    job(root, id);
    retention::publish_result(root, id, settings.retention_policy(), 20, &result()).unwrap();
    for i in [0, 1] {
        retention::archive_live_track(root, id, i, 20, |out| out.write_all(&[i as u8])).unwrap();
    }
    assert_eq!(
        retention::status(root, id, 20)
            .unwrap()
            .unwrap()
            .audio_tracks,
        [0, 1]
    );
    retention::expire(root, id, 3620).unwrap();
    assert!(
        retention::status(root, id, 20)
            .unwrap()
            .unwrap()
            .audio_tracks
            .is_empty()
    );
    assert!(retention::expire(root, "take-../../outside", u64::MAX).is_err());
}

#[test]
fn speaker_ranges_share_the_managed_text_deadline_and_cannot_be_republished() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let id = "take-meeting-timed";
    let dir = job(root, id);
    let policy = Settings {
        keep_audio: true,
        audio_retention: RetentionWindow::Forever,
        text_retention: RetentionWindow::OneHour,
        ..Default::default()
    }
    .retention_policy();
    let labels = vec![(0u32, 21u32, 1u32)];
    retention::publish_result(root, id, policy, 1, &result()).unwrap();
    let worker = fs::File::create_new(dir.join("speaker.lock")).unwrap();
    worker.lock().unwrap();
    assert_eq!(
        retention::publish_speaker_labels(root, id, 4, &labels).unwrap(),
        ArchiveOutcome::Stored
    );
    assert_eq!(
        serde_json::from_slice::<Vec<(u32, u32, u32)>>(
            &fs::read(dir.join("speaker-labels.json")).unwrap()
        )
        .unwrap(),
        labels
    );
    retention::archive_live_track(root, id, 0, 4, |out| out.write_all(b"live")).unwrap();
    assert!(
        retention::read_speaker_labels::<Vec<(u32, u32, u32)>>(root, id, 3601)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        retention::expire(root, id, 3601).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(dir.join("speaker-labels.json").is_file());
    assert!(!dir.join("retention-v1/text.json").exists());
    drop(worker);
    retention::expire(root, id, 3601).unwrap();
    assert!(!dir.join("speaker-labels.json").exists());
    assert_eq!(
        retention::publish_speaker_labels(root, id, 4, &labels).unwrap(),
        ArchiveOutcome::NotRetained
    );
    retention::publish_result(root, id, policy, 4, &result()).unwrap();
    assert!(retention::read_text(root, id, 4).unwrap().is_none());
    assert!(retention::open_audio(root, id, 0, 3601).unwrap().is_some());
}

#[test]
fn audio_expires_first_and_pending_consent_can_only_narrow() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let id = "take-notes-narrowed";
    job(root, id);
    let mut settings = Settings {
        keep_audio: true,
        text_retention: RetentionWindow::Forever,
        audio_retention: RetentionWindow::NinetyDays,
        ..Default::default()
    };
    let mut snapshot = settings.retention_policy();
    settings.audio_retention = RetentionWindow::OneHour;
    snapshot.restrict(settings.retention_policy());
    settings.audio_retention = RetentionWindow::Forever;
    snapshot.restrict(settings.retention_policy());
    retention::publish_result(root, id, snapshot, 8, &result()).unwrap();
    retention::archive_live_track(root, id, 0, 12, |out| out.write_all(b"audio")).unwrap();
    retention::expire(root, id, 3608).unwrap();
    assert_eq!(
        retention::read_text(root, id, 1000000).unwrap(),
        Some(result())
    );
    assert_eq!(
        retention::archive_live_track(root, id, 0, 12, |_| panic!("expired")).unwrap(),
        ArchiveOutcome::NotRetained
    );
}

#[test]
fn invalid_receipts_and_job_directory_links_do_not_grant_deletion_authority() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let id = "file-valid";
    let dir = job(&root, id);
    retention::publish_result(
        &root,
        id,
        Settings::default().retention_policy(),
        1,
        &result(),
    )
    .unwrap();
    let receipt = dir.join("retention-v1/receipt.json");
    let managed_text = dir.join("retention-v1/text.json");
    let text = fs::read(&managed_text).unwrap();
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    json["id"] = "file-other".into();
    fs::write(&receipt, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(retention::expire(&root, id, 5000).is_err());
    assert_eq!(fs::read(&managed_text).unwrap(), text);

    let linked = root.join("transcription-jobs/file-linked");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&dir, &linked).unwrap();
    #[cfg(windows)]
    {
        // A junction does not require the optional Windows symlink privilege.
        let result = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/j"])
            .arg(&linked)
            .arg(&dir)
            .output()
            .unwrap();
        assert!(result.status.success(), "{:?}", result.stderr);
    }
    assert!(retention::expire(&root, "file-linked", u64::MAX).is_err());
    assert_eq!(fs::read(&managed_text).unwrap(), text);
}

#[test]
fn archive_failure_is_retryable_and_does_not_expose_partial_audio_or_damage_text() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let id = "take-meeting-retry";
    let dir = job(root, id);
    let policy = Settings {
        keep_audio: true,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 10, &result()).unwrap();
    let failed = retention::archive_live_track(root, id, 1, 10, |out| {
        out.write_all(b"incomplete")?;
        Err(std::io::Error::other("synthetic write failure"))
    });
    assert!(failed.is_err());
    assert!(retention::open_audio(root, id, 1, 10).unwrap().is_none());
    assert!(!dir.join("retention-v1/audio.part").exists());
    assert_eq!(retention::read_text(root, id, 10).unwrap(), Some(result()));
    assert_eq!(
        retention::archive_live_track(root, id, 1, 11, |out| out.write_all(b"complete")).unwrap(),
        ArchiveOutcome::Stored
    );
    assert_eq!(
        retention::archive_live_track(root, id, 1, 12, |_| panic!("duplicate archive")).unwrap(),
        ArchiveOutcome::AlreadyStored
    );
}

#[test]
fn settings_round_trip_and_invalid_limits_preserve_the_last_saved_policy() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    fs::write(root.join("settings.json"), br#"{"keep_history":false}"#).unwrap();
    let mut settings = Settings::load(root).unwrap();
    assert_eq!(settings.retention_policy().text, None);
    assert_eq!(settings.retention_policy().audio, None);
    settings.keep_audio = true;
    settings.text_retention = RetentionWindow::ThirtyDays;
    settings.audio_retention = RetentionWindow::SevenDays;
    settings.import_max_mb = Some(0.5);
    settings.save(root).unwrap();
    let saved = Settings::load(root).unwrap();
    assert_eq!(saved, settings);
    settings.import_max_seconds = Some(-1.0);
    assert!(settings.save(root).is_err());
    assert_eq!(Settings::load(root).unwrap(), saved);
}

#[test]
fn interrupted_publication_retries_with_narrower_consent_and_preserves_an_unowned_sidecar() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path();
    let id = "take-meeting-interrupted";
    let dir = job(root, id);
    let sidecar = dir.join("speaker-labels.json");
    fs::write(&sidecar, b"pre-existing metadata").unwrap();
    let mut settings = Settings::default();
    retention::publish_result(root, id, settings.retention_policy(), 1, &result()).unwrap();
    // Model a process loss after text.json was durable but before the completed marker was published.
    let state = dir.join("retention-v1");
    fs::remove_file(state.join("completed")).unwrap();
    assert!(!retention::status(root, id, 2).unwrap().unwrap().completed);
    assert!(retention::read_text(root, id, 2).unwrap().is_none());
    settings.keep_history = false;
    retention::publish_result(root, id, settings.retention_policy(), 3, &result()).unwrap();
    assert!(!state.join("text.json").exists());
    let status = retention::status(root, id, 4).unwrap().unwrap();
    assert!(status.completed && !status.has_text && status.audio_tracks.is_empty());
    retention::expire(root, id, u64::MAX).unwrap();
    assert_eq!(fs::read(&sidecar).unwrap(), b"pre-existing metadata");
}
