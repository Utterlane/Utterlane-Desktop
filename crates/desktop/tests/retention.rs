use std::{
    fs,
    io::{self, Write},
    path::Path,
};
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
        audio_format: retention::AudioFormat::Wav,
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
    assert!(!retention::transcript_deleted(root, id).unwrap());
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
    retention::delete_transcript(root, id).unwrap();
    assert!(retention::transcript_deleted(root, id).unwrap());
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
    assert!(retention::delete_transcript(&root, id).is_err());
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
    assert!(retention::delete_transcript(&root, "file-linked").is_err());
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

#[test]
fn delete_transcript_removes_managed_text_and_labels_without_touching_audio() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let take_id = "meeting-delete";
    let id = "take-meeting-delete";
    let dir = job(root, id);
    let managed = dir.join("retention-v1");
    let captures = capture_store::Store::open(root).unwrap();
    let mut take = captures
        .start(
            take_id,
            capture_store::PcmFormat {
                sample_rate: 16000,
                channels: 1,
            },
        )
        .unwrap();
    take.append_pcm(&[1, 2, 3]).unwrap();
    drop(take);
    let journal = root.join("capture-meeting-delete.ulc");
    let journal_before = fs::read(&journal).unwrap();
    let policy = Settings {
        keep_history: true,
        keep_audio: true,
        text_retention: RetentionWindow::Forever,
        audio_retention: RetentionWindow::OneHour,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 1, &result()).unwrap();
    let receipt_before = fs::read(managed.join("receipt.json")).unwrap();
    retention::archive_live_track(root, id, 0, 1, |out| out.write_all(b"primary")).unwrap();
    retention::archive_live_track(root, id, 1, 1, |out| out.write_all(b"auxiliary")).unwrap();
    let labels = [(0u32, 21u32, 1u32)];
    let worker = fs::File::create_new(dir.join("speaker.lock")).unwrap();
    worker.lock().unwrap();
    assert_eq!(
        retention::publish_speaker_labels(root, id, 1, &labels).unwrap(),
        ArchiveOutcome::Stored
    );
    drop(worker);
    fs::write(managed.join("text.part"), b"abandoned text bytes").unwrap();
    fs::write(managed.join("labels.part"), b"abandoned annotation bytes").unwrap();

    retention::delete_transcript(root, id).unwrap();
    retention::delete_transcript(root, id).unwrap();

    assert!(retention::transcript_deleted(root, id).unwrap());
    for path in [
        managed.join("text.json"),
        managed.join("text.part"),
        managed.join("labels.part"),
        dir.join("speaker-labels.json"),
    ] {
        assert_eq!(
            fs::symlink_metadata(path).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
    let (status, text_was_disabled) = retention::status_with_consent(root, id, 2)
        .unwrap()
        .unwrap();
    assert!(status.completed && !status.has_text && !text_was_disabled);
    assert_eq!(status.audio_tracks, [0, 1]);
    assert_eq!(status.next_expiry, Some(3601));
    assert_eq!(
        fs::read(managed.join("receipt.json")).unwrap(),
        receipt_before
    );
    assert_eq!(fs::read(managed.join("track-0.wav")).unwrap(), b"primary");
    assert_eq!(fs::read(managed.join("track-1.wav")).unwrap(), b"auxiliary");
    assert_eq!(fs::read(journal).unwrap(), journal_before);
    assert_eq!(captures.recover(take_id).unwrap().summary().frames, 3);

    retention::publish_result(root, id, policy, 3, &result()).unwrap();
    let worker = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("speaker.lock"))
        .unwrap();
    worker.lock().unwrap();
    assert_eq!(
        retention::publish_speaker_labels(root, id, 3, &labels).unwrap(),
        ArchiveOutcome::NotRetained
    );
    assert_eq!(retention::read_text(root, id, 0).unwrap(), None);
    assert!(!managed.join("text.json").exists());
    assert!(!dir.join("speaker-labels.json").exists());
}

#[test]
fn delete_transcript_leaves_import_original_and_unowned_speaker_sidecar() {
    use utterlane_desktop::transcription::{EngineSelection, JobStatus, JobStore};

    let app = tempfile::tempdir().unwrap();
    let external = tempfile::tempdir().unwrap();
    let root = app.path();
    let original = wave(external.path());
    let original_before = fs::read(&original).unwrap();
    let store = JobStore::open(root).unwrap();
    let policy = Settings {
        keep_history: true,
        keep_audio: true,
        text_retention: RetentionWindow::Forever,
        ..Default::default()
    }
    .retention_policy();
    let job = store
        .enqueue_file_with_retention(
            &original,
            &EngineSelection {
                executable: root.join("absent.exe"),
                model: root.join("absent.gguf"),
                language: None,
                resources: Default::default(),
            },
            policy,
        )
        .unwrap();
    let dir = root.join("transcription-jobs").join(&job.id);
    let sidecar = dir.join("speaker-labels.json");
    fs::write(&sidecar, b"pre-existing metadata").unwrap();
    let unrelated_worker = fs::File::create_new(dir.join("speaker.lock")).unwrap();
    unrelated_worker.lock().unwrap();
    retention::publish_result(root, &job.id, policy, 1, &result()).unwrap();
    assert_eq!(store.result(&job.id).unwrap(), Some(result()));

    retention::delete_transcript(root, &job.id).unwrap();

    assert!(retention::transcript_deleted(root, &job.id).unwrap());
    let reopened = JobStore::open(root).unwrap();
    assert!(reopened.result(&job.id).unwrap().is_none());
    assert_eq!(reopened.get(&job.id).unwrap().status, JobStatus::Completed);
    assert!(reopened.pending_imports().unwrap().is_empty());
    let assets = retention::status(root, &job.id, 2).unwrap().unwrap();
    assert!(assets.completed && !assets.has_text && assets.audio_tracks.is_empty());
    assert!(!dir.join("retention-v1/text.json").exists());
    assert_eq!(fs::read(sidecar).unwrap(), b"pre-existing metadata");
    assert_eq!(fs::read(&original).unwrap(), original_before);
    assert!(
        reopened
            .import_reference(&job.id)
            .unwrap()
            .unwrap()
            .open_verified()
            .is_ok()
    );
}

#[test]
fn delete_transcript_tombstone_survives_busy_annotation_cleanup_and_allows_maintenance_retry() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let id = "take-meeting-busy";
    let dir = job(root, id);
    let policy = Settings {
        keep_history: true,
        text_retention: RetentionWindow::Forever,
        ..Default::default()
    }
    .retention_policy();
    let labels = [(0u32, 21u32, 1u32)];
    retention::publish_result(root, id, policy, 1, &result()).unwrap();
    let worker = fs::File::create_new(dir.join("speaker.lock")).unwrap();
    worker.lock().unwrap();
    retention::publish_speaker_labels(root, id, 1, &labels).unwrap();

    assert_eq!(
        retention::delete_transcript(root, id).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(retention::transcript_deleted(root, id).unwrap());
    assert_eq!(retention::read_text(root, id, 1).unwrap(), None);
    assert!(
        retention::read_speaker_labels::<Vec<(u32, u32, u32)>>(root, id, 1)
            .unwrap()
            .is_none()
    );
    assert!(dir.join("speaker-labels.json").is_file());
    assert_eq!(
        retention::publish_speaker_labels(root, id, 1, &labels).unwrap(),
        ArchiveOutcome::NotRetained
    );
    drop(worker);

    // Startup maintenance must finish the delete even with "Forever" text retention.
    retention::expire(root, id, 2).unwrap();
    assert!(!dir.join("speaker-labels.json").exists());
    retention::delete_transcript(root, id).unwrap();
}

#[test]
fn delete_transcript_requires_completed_managed_ownership() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let legacy = job(root, "file-legacy-delete");
    fs::write(legacy.join("result.json"), b"legacy transcript").unwrap();
    fs::write(legacy.join("speaker-labels.json"), b"legacy metadata").unwrap();
    assert_eq!(
        retention::delete_transcript(root, "file-legacy-delete")
            .unwrap_err()
            .kind(),
        io::ErrorKind::Unsupported
    );
    assert_eq!(
        fs::read(legacy.join("result.json")).unwrap(),
        b"legacy transcript"
    );
    assert_eq!(
        fs::read(legacy.join("speaker-labels.json")).unwrap(),
        b"legacy metadata"
    );

    let id = "file-incomplete-delete";
    let managed = job(root, id).join("retention-v1");
    let policy = Settings {
        keep_history: true,
        text_retention: RetentionWindow::Forever,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 1, &result()).unwrap();
    fs::remove_file(managed.join("completed")).unwrap();
    assert_eq!(
        retention::delete_transcript(root, id).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(managed.join("text.json").is_file());
    retention::publish_result(root, id, policy, 2, &result()).unwrap();
    assert_eq!(retention::read_text(root, id, 2).unwrap(), Some(result()));
}

#[test]
fn delete_transcript_marks_a_completed_job_without_a_saved_text_payload() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let id = "take-session-only";
    let dir = job(root, id).join("retention-v1");
    let policy = Settings {
        keep_history: false,
        keep_audio: false,
        ..Default::default()
    }
    .retention_policy();
    assert!(!retention::transcript_deleted(root, "take-unsubmitted").unwrap());
    retention::publish_result(root, id, policy, 1, &result()).unwrap();
    assert!(!dir.join("text.json").exists());
    assert!(!retention::transcript_deleted(root, id).unwrap());

    retention::delete_transcript(root, id).unwrap();
    retention::delete_transcript(root, id).unwrap();

    assert!(retention::transcript_deleted(root, id).unwrap());
    assert!(retention::status(root, id, 2).unwrap().unwrap().completed);
    assert!(!dir.join("text.json").exists());
}

#[test]
fn pinned_assets_survive_expiry_and_unpinning_restarts_the_countdown_now() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let id = "take-pinned-assets";
    job(root, id);
    let policy = Settings {
        keep_history: true,
        keep_audio: true,
        text_retention: RetentionWindow::OneHour,
        audio_retention: RetentionWindow::OneHour,
        audio_format: retention::AudioFormat::Wav,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 100, &result()).unwrap();
    retention::archive_live_track(root, id, 0, 100, |out| out.write_all(b"pinned"))
        .unwrap();
    let status = retention::status(root, id, 100).unwrap().unwrap();
    assert!(status.has_text && status.audio_tracks == [0]);
    assert!(!status.text_pinned && !status.audio_pinned);
    assert_eq!(status.next_expiry, Some(3700));

    retention::set_text_pinned(root, id, true, 200).unwrap();
    retention::set_audio_pinned(root, id, true, 200).unwrap();
    let status = retention::status(root, id, 5000).unwrap().unwrap();
    assert!(status.has_text && status.text_pinned && status.audio_pinned);
    assert_eq!(status.audio_tracks, [0]);
    assert_eq!(status.next_expiry, None);
    retention::expire(root, id, 5000).unwrap();
    assert_eq!(retention::read_text(root, id, 5000).unwrap(), Some(result()));
    assert!(
        retention::open_audio(root, id, 0, 5000)
            .unwrap()
            .is_some()
    );

    // A repeated pin is idempotent; unpinning after the old deadline creates a fresh one-hour countdown.
    retention::set_text_pinned(root, id, true, 5000).unwrap();
    retention::set_audio_pinned(root, id, true, 5000).unwrap();
    let unpinned_at = 10_000;
    retention::set_text_pinned(root, id, false, unpinned_at).unwrap();
    retention::set_audio_pinned(root, id, false, unpinned_at).unwrap();
    let status = retention::status(root, id, unpinned_at).unwrap().unwrap();
    assert!(!status.text_pinned && !status.audio_pinned);
    assert_eq!(status.next_expiry, Some(unpinned_at + 3600));
    retention::expire(root, id, unpinned_at + 3599).unwrap();
    assert_eq!(
        retention::read_text(root, id, unpinned_at + 3599).unwrap(),
        Some(result())
    );
    assert!(
        retention::open_audio(root, id, 0, unpinned_at + 3599)
            .unwrap()
            .is_some()
    );
    retention::expire(root, id, unpinned_at + 3600).unwrap();
    assert_eq!(retention::read_text(root, id, unpinned_at + 3600).unwrap(), None);
    let status = retention::status(root, id, unpinned_at + 3600).unwrap().unwrap();
    assert!(!status.has_text && status.audio_tracks.is_empty());
    assert_eq!(status.next_expiry, None);
}

#[test]
fn explicit_audio_deletion_overrides_its_pin_and_keeps_the_transcript_pinned() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let id = "take-delete-pinned-audio";
    let dir = job(root, id);
    let policy = Settings {
        keep_history: true,
        keep_audio: true,
        text_retention: RetentionWindow::OneHour,
        audio_retention: RetentionWindow::OneHour,
        audio_format: retention::AudioFormat::Wav,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 100, &result()).unwrap();
    retention::archive_live_track(root, id, 0, 100, |out| out.write_all(b"audio"))
        .unwrap();
    retention::set_text_pinned(root, id, true, 101).unwrap();
    retention::set_audio_pinned(root, id, true, 101).unwrap();

    retention::delete_audio(root, id).unwrap();
    assert!(retention::delete_audio(root, id).is_err());
    assert!(!dir.join("retention-v1/track-0.wav").exists());
    assert!(dir.join("retention-v1/audio-expired").is_file());
    let status = retention::status(root, id, 102).unwrap().unwrap();
    assert!(status.has_text && status.text_pinned);
    assert!(status.audio_tracks.is_empty() && !status.audio_pinned);
    assert_eq!(status.next_expiry, None);
    retention::expire(root, id, u64::MAX).unwrap();
    assert_eq!(retention::read_text(root, id, u64::MAX).unwrap(), Some(result()));
    assert!(
        retention::open_audio(root, id, 0, u64::MAX)
            .unwrap()
            .is_none()
    );
}

#[test]
fn audio_deletion_resumes_an_interrupted_expired_cleanup() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let id = "take-resume-audio-delete";
    let dir = job(root, id);
    let policy = Settings {
        keep_history: true,
        keep_audio: true,
        text_retention: RetentionWindow::OneHour,
        audio_retention: RetentionWindow::OneHour,
        audio_format: retention::AudioFormat::Wav,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 100, &result()).unwrap();
    retention::archive_live_track(root, id, 0, 100, |out| out.write_all(b"audio"))
        .unwrap();
    let track = dir.join("retention-v1/track-0.wav");
    // An interrupted cleanup can leave the authorization marker beside the file.
    fs::write(dir.join("retention-v1/audio-expired"), b"").unwrap();
    assert!(track.is_file());
    retention::delete_audio(root, id).unwrap();
    assert!(!track.exists());
    assert!(retention::delete_audio(root, id).is_err());
    let status = retention::status(root, id, 101).unwrap().unwrap();
    assert!(status.audio_tracks.is_empty() && status.has_text);
}

#[test]
fn pinned_audio_cleanup_resumes_from_expired_marker_and_explicit_delete_overrides_pin() {
    for explicit in [false, true] {
        let app = tempfile::tempdir().unwrap();
        let root = app.path();
        let id = if explicit { "take-pinned-pending-delete" } else { "take-pinned-pending-expire" };
        let dir = job(root, id);
        let policy = Settings {
            keep_history: true,
            keep_audio: true,
            text_retention: RetentionWindow::OneHour,
            audio_retention: RetentionWindow::OneHour,
            audio_format: retention::AudioFormat::Wav,
            ..Default::default()
        }
        .retention_policy();
        retention::publish_result(root, id, policy, 100, &result()).unwrap();
        for track in [0u8, 1u8] {
            retention::archive_live_track(root, id, u16::from(track), 100, |out| {
                out.write_all(&[track])
            })
            .unwrap();
        }
        retention::set_audio_pinned(root, id, true, 101).unwrap();
        // Simulate an interrupted explicit cleanup that wrote the marker before unlinking.
        fs::write(dir.join("retention-v1/audio-expired"), b"").unwrap();
        let status = retention::status(root, id, 102).unwrap().unwrap();
        assert!(status.audio_tracks.is_empty() && !status.audio_pinned);
        assert!(status.audio_cleanup_pending, "leftover receipt-owned tracks are pending cleanup");
        if explicit {
            retention::delete_audio(root, id).unwrap();
            assert!(retention::delete_audio(root, id).is_err());
        } else {
            retention::expire(root, id, 102).unwrap();
        }
        for track in [0u8, 1u8] {
            assert!(!dir.join(format!("retention-v1/track-{track}.wav")).exists());
        }
        let status = retention::status(root, id, 103).unwrap().unwrap();
        assert!(!status.audio_cleanup_pending);
        assert!(status.has_text && status.audio_tracks.is_empty());
        assert!(dir.join("retention-v1/audio-expired").is_file());
    }
}

#[cfg(windows)]
#[test]
fn audio_deletion_waits_for_a_closing_playback_handle() {
    use std::os::windows::fs::OpenOptionsExt;
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let id = "take-closing-playback";
    let dir = job(root, id);
    let policy = Settings {
        keep_history: true,
        keep_audio: true,
        text_retention: RetentionWindow::OneHour,
        audio_retention: RetentionWindow::OneHour,
        audio_format: retention::AudioFormat::Wav,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, id, policy, 100, &result()).unwrap();
    retention::archive_live_track(root, id, 0, 100, |out| out.write_all(b"audio"))
        .unwrap();
    let track = dir.join("retention-v1/track-0.wav");
    // Share reads and writes but deny delete, like a playback file awaiting worker cleanup.
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(&track)
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(handle);
    });
    retention::delete_audio(root, id).unwrap();
    release.join().unwrap();
    assert!(!track.exists());
    let status = retention::status(root, id, 101).unwrap().unwrap();
    assert!(status.audio_tracks.is_empty() && status.has_text);
}

#[test]
fn assets_that_were_not_retained_cannot_be_pinned() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    let text_only = "take-text-only";
    job(root, text_only);
    let policy = Settings {
        keep_history: true,
        keep_audio: false,
        text_retention: RetentionWindow::OneHour,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, text_only, policy, 10, &result()).unwrap();
    assert!(retention::set_audio_pinned(root, text_only, true, 11).is_err());
    assert!(retention::delete_audio(root, text_only).is_err());
    assert!(retention::set_text_pinned(root, text_only, true, 11).is_ok());

    let audio_only = "take-audio-only";
    job(root, audio_only);
    let policy = Settings {
        keep_history: false,
        keep_audio: true,
        audio_retention: RetentionWindow::OneHour,
        audio_format: retention::AudioFormat::Wav,
        ..Default::default()
    }
    .retention_policy();
    retention::publish_result(root, audio_only, policy, 10, &result()).unwrap();
    retention::archive_live_track(root, audio_only, 0, 10, |out| out.write_all(b"only"))
        .unwrap();
    assert!(retention::set_text_pinned(root, audio_only, true, 11).is_err());
    assert!(retention::set_audio_pinned(root, audio_only, true, 11).is_ok());
}
