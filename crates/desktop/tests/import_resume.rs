use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use utterlane_desktop::{
    retention::{self, RetentionPolicy, RetentionWindow},
    settings::Settings,
    transcription::{EngineSelection, ImportAttempt, JobProgress, JobStatus, JobStore, discover_imports},
    vocabulary::Vocabulary,
};

const CHILD: &str = "UTTERLANE_TEST_IMPORT_RESUME_ROOT";
const CRASH: &str = "UTTERLANE_TEST_IMPORT_EXIT_AFTER_COMMIT";
const FIRST: &str = "480000:1000:1001";
const TAIL: &str = "3:2000:2001";
const RAW: &str = "words from 1000 through 1001 words from 2000 through 2001";

#[test]
fn ordinary_pending_import_resumes_after_the_last_verified_window() {
    isolated(
        "ordinary_pending_import_resumes_after_the_last_verified_window",
        verify_rerun,
    );
}

#[test]
fn import_does_not_publish_when_the_codec_fails_at_eof() {
    isolated(
        "import_does_not_publish_when_the_codec_fails_at_eof",
        verify_failed_eof,
    );
}

#[test]
fn narrowed_retention_removes_the_prefix_before_more_recognition() {
    isolated(
        "narrowed_retention_removes_the_prefix_before_more_recognition",
        verify_text_off,
    );
}

#[test]
fn changed_decoded_pcm_cannot_be_combined_with_old_words() {
    isolated(
        "changed_decoded_pcm_cannot_be_combined_with_old_words",
        verify_changed_pcm,
    );
}

#[test]
fn expiry_sweep_removes_unpublished_text() {
    isolated("expiry_sweep_removes_unpublished_text", verify_expiry);
}

#[test]
fn idle_checkpoint_maintenance_obeys_the_exact_expiry_deadline() {
    isolated("idle_checkpoint_maintenance_obeys_the_exact_expiry_deadline", |root| {
        let fixture = Fixture::new(root, true);
        fixture.interrupt_at_tail(root);
        let bytes = fs::read(fixture.prefix()).unwrap();
        let size = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
        let header: serde_json::Value = serde_json::from_slice(&bytes[4..4 + size]).unwrap();
        let end = header["started"].as_u64().unwrap() + fixture.policy.text.unwrap().seconds().unwrap();
        let jobs = fixture.store();
        assert_eq!(jobs.maintain_import_recovery(&fixture.id, end - 1).unwrap(), Some(end));
        assert!(fixture.prefix().exists());
        assert_eq!(jobs.maintain_import_recovery(&fixture.id, end).unwrap(), None);
        assert!(!fixture.prefix().exists());
        assert_eq!(jobs.get(&fixture.id).unwrap().status, JobStatus::Pending);
    });
}

#[test]
fn cancelled_import_preserves_committed_progress_while_live_speech_holds_the_gate() {
    isolated(
        "cancelled_import_preserves_committed_progress_while_live_speech_holds_the_gate",
        verify_pause_and_cancel,
    );
}

#[test]
fn changed_selection_and_replaced_model_restart_recognition() {
    isolated(
        "changed_selection_and_replaced_model_restart_recognition",
        verify_changed_engine,
    );
}

#[test]
fn import_restart_after_abrupt_exit_keeps_the_synced_prefix() {
    isolated(
        "import_restart_after_abrupt_exit_keeps_the_synced_prefix",
        verify_abrupt_exit,
    );
}

#[test]
fn wav_without_the_codec_keeps_the_original_full_context_pass() {
    isolated(
        "wav_without_the_codec_keeps_the_original_full_context_pass",
        verify_wav_fallback,
    );
}

#[test]
fn pcm_wav_without_the_codec_resumes_at_a_verified_quiet_join() {
    isolated("pcm_wav_without_the_codec_resumes_at_a_verified_quiet_join", verify_wav_resume);
}

fn isolated(test: &str, run: fn(&Path)) {
    if let Some(root) = env::var_os(CHILD) {
        run(&PathBuf::from(root));
        return;
    }
    let space = tempfile::tempdir().unwrap();
    let root = space.path();
    let codec = binary(root, "utterlane-audio-codec");
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "-C", "debuginfo=0", "-o"])
            .arg(&codec)
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/import_resume_worker.rs")
            )
            .status()
            .unwrap()
            .success()
    );
    fs::copy(&codec, binary(root, "recognizer")).unwrap();
    // Isolate normal sibling-worker discovery without altering the Cargo output directory or production lookup.
    let runner = binary(root, "import-test");
    fs::copy(env::current_exe().unwrap(), &runner).unwrap();
    let output = Command::new(runner)
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn binary(root: &Path, name: &str) -> PathBuf {
    root.join(format!("{name}{}", env::consts::EXE_SUFFIX))
}

struct Fixture {
    app: PathBuf,
    source: PathBuf,
    selection: EngineSelection,
    policy: RetentionPolicy,
    vocabulary: Vocabulary,
    id: String,
}

impl Fixture {
    fn new(root: &Path, tail: bool) -> Self {
        let app = root.join("app");
        fs::create_dir(&app).unwrap();
        let source = root.join("original.flac");
        let mut audio = fs::File::create(&source).unwrap();
        audio
            .write_all(&1000_i16.to_le_bytes().repeat(479_999))
            .unwrap();
        audio.write_all(&1001_i16.to_le_bytes()).unwrap();
        if tail {
            for sample in [2000_i16, 2000, 2001] {
                audio.write_all(&sample.to_le_bytes()).unwrap();
            }
        }
        drop(audio);
        let model = root.join("fixture.gguf");
        fs::write(&model, b"GGUF").unwrap();
        let selection = EngineSelection {
            executable: binary(root, "recognizer"),
            model,
            language: Some("en".into()),
            resources: Default::default(),
        };
        let settings = Settings {
            text_retention: RetentionWindow::OneHour,
            ..Settings::default()
        };
        let policy = settings.retention_policy();
        let vocabulary = Vocabulary::new(&[]).unwrap();
        let store = JobStore::open(&app).unwrap();
        let source_ref = discover_imports(&source).unwrap().files.pop().unwrap();
        let job = store
            .enqueue_discovered_with_retention(&source_ref, &selection, policy)
            .unwrap();
        Self {
            app,
            source,
            selection,
            policy,
            vocabulary,
            id: job.id,
        }
    }

    fn store(&self) -> JobStore {
        JobStore::open(&self.app).unwrap()
    }

    fn prefix(&self) -> PathBuf {
        self.app
            .join("transcription-jobs")
            .join(&self.id)
            .join("import-prefix-v1")
    }

    fn interrupt_at_tail(&self, root: &Path) {
        let stop = root.join("fail-tail");
        fs::write(&stop, []).unwrap();
        let store = self.store();
        assert!(
            store
                .run_with_retention(&self.id, &self.vocabulary, self.policy)
                .is_err()
        );
        assert_eq!(store.get(&self.id).unwrap().status, JobStatus::Pending);
        assert!(store.result(&self.id).unwrap().is_none());
        fs::remove_file(stop).unwrap();
    }

    fn assert_recognitions(root: &Path, expected: &[&str]) {
        let lines = fs::read_to_string(root.join("recognitions")).unwrap();
        assert_eq!(lines.lines().collect::<Vec<_>>(), expected);
    }
}

fn verify_rerun(root: &Path) {
    let fixture = Fixture::new(root, true);
    let original_bytes = fs::read(&fixture.source).unwrap();
    fixture.interrupt_at_tail(root);
    // Simulate process loss in the middle of the next durable append.
    fs::OpenOptions::new()
        .append(true)
        .open(fixture.prefix())
        .unwrap()
        .write_all(&[32, 0, 0, 0, b'{'])
        .unwrap();
    let reopened = fixture.store();
    let selected_again = discover_imports(&fixture.source)
        .unwrap()
        .files
        .pop()
        .unwrap();
    assert_eq!(
        reopened.pending_imports().unwrap()[&selected_again].id,
        fixture.id
    );
    let result = reopened.run(&fixture.id, &fixture.vocabulary).unwrap();
    assert_eq!(result.raw, RAW);
    assert_eq!(reopened.result(&fixture.id).unwrap(), Some(result));
    Fixture::assert_recognitions(root, &[FIRST, TAIL, TAIL]);
    assert_eq!(
        reopened
            .import_reference(&fixture.id)
            .unwrap()
            .unwrap()
            .path(),
        fixture.source
    );
    assert_eq!(fs::read(&fixture.source).unwrap(), original_bytes);
    assert!(!fixture.prefix().exists());
    retention::expire(&fixture.app, &fixture.id, u64::MAX).unwrap();
    assert!(reopened.result(&fixture.id).unwrap().is_none());
    assert_eq!(
        reopened
            .run(&fixture.id, &fixture.vocabulary)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    Fixture::assert_recognitions(root, &[FIRST, TAIL, TAIL]);
}

fn verify_failed_eof(root: &Path) {
    let fixture = Fixture::new(root, false);
    let failure = root.join("fail-codec-eof");
    fs::write(&failure, []).unwrap();
    for _ in 0..2 {
        let jobs = fixture.store();
        assert!(jobs.run(&fixture.id, &fixture.vocabulary).is_err());
        assert!(jobs.result(&fixture.id).unwrap().is_none());
        assert_eq!(jobs.get(&fixture.id).unwrap().status, JobStatus::Pending);
    }
    Fixture::assert_recognitions(root, &[FIRST]);
    fs::remove_file(failure).unwrap();
    assert_eq!(
        fixture
            .store()
            .run(&fixture.id, &fixture.vocabulary)
            .unwrap()
            .raw,
        "words from 1000 through 1001"
    );
    Fixture::assert_recognitions(root, &[FIRST]);
}

fn verify_text_off(root: &Path) {
    let fixture = Fixture::new(root, true);
    fixture.interrupt_at_tail(root);
    assert!(fixture.prefix().exists());
    let failure = root.join("fail-tail");
    fs::write(&failure, []).unwrap();
    let off = RetentionPolicy {
        text: None,
        ..fixture.policy
    };
    let jobs = fixture.store();
    assert!(
        jobs.run_with_retention(&fixture.id, &fixture.vocabulary, off)
            .is_err()
    );
    assert!(!fixture.prefix().exists());
    Fixture::assert_recognitions(root, &[FIRST, TAIL, FIRST, TAIL]);
    fs::remove_file(failure).unwrap();
    let result = jobs
        .run_with_retention(&fixture.id, &fixture.vocabulary, fixture.policy)
        .unwrap();
    assert_eq!(result.raw, RAW);
    assert!(jobs.result(&fixture.id).unwrap().is_none());
    assert!(!fixture.prefix().exists());
}

fn verify_changed_pcm(root: &Path) {
    let fixture = Fixture::new(root, true);
    fixture.interrupt_at_tail(root);
    fs::write(root.join("change-codec-pcm"), []).unwrap();
    let result = fixture
        .store()
        .run(&fixture.id, &fixture.vocabulary)
        .unwrap();
    assert_eq!(
        result.raw,
        "words from 3000 through 1001 words from 2000 through 2001"
    );
    Fixture::assert_recognitions(root, &[FIRST, TAIL, "480000:3000:1001", TAIL]);
}

fn verify_expiry(root: &Path) {
    let fixture = Fixture::new(root, true);
    fixture.interrupt_at_tail(root);
    let path = fixture.prefix();
    let old = fs::read(&path).unwrap();
    let len = u32::from_le_bytes(old[..4].try_into().unwrap()) as usize;
    let mut header: serde_json::Value = serde_json::from_slice(&old[4..4 + len]).unwrap();
    header["started"] = 1.into();
    let body = serde_json::to_vec(&header).unwrap();
    let len_bytes = (body.len() as u32).to_le_bytes();
    let hash = Sha256::new()
        .chain_update([0; 32])
        .chain_update(len_bytes)
        .chain_update(&body)
        .finalize();
    let window = &old[4 + len + 32..old.len() - 32];
    let window_hash = Sha256::new()
        .chain_update(hash)
        .chain_update(window)
        .finalize();
    let expired = [
        len_bytes.as_slice(),
        body.as_slice(),
        hash.as_slice(),
        window,
        window_hash.as_slice(),
    ]
    .concat();
    fs::write(&path, expired).unwrap();
    let listing = fixture.store().scan().unwrap();
    assert!(listing.unavailable.is_empty());
    assert_eq!(listing.jobs[0].status, JobStatus::Pending);
    assert!(!path.exists());
    fixture
        .store()
        .run(&fixture.id, &fixture.vocabulary)
        .unwrap();
    Fixture::assert_recognitions(root, &[FIRST, TAIL, FIRST, TAIL]);
}

fn verify_pause_and_cancel(root: &Path) {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;
    let fixture = Fixture::new(root, true);
    let cancel = local_asr::Cancellation::default();
    let pause = Arc::new(AtomicBool::new(false));
    let store = fixture
        .store()
        .with_cancellation(cancel.clone())
        .with_background_gate(pause.clone(), false);
    let (progress_tx, progress_rx) = std::sync::mpsc::channel();
    let worker = store
        .spawn_with_job_progress(
            &fixture.id,
            Vocabulary::new(&[]).unwrap(),
            Some(fixture.policy),
            move |progress| {
                if let JobProgress::MediaProcessed(elapsed) = progress {
                    pause.store(true, Ordering::Release);
                    let _ = progress_tx.send(elapsed);
                }
            },
        )
        .unwrap();
    assert_eq!(
        progress_rx.recv_timeout(Duration::from_secs(8)).unwrap(),
        Duration::from_secs(30)
    );
    assert!(fixture.prefix().exists());
    cancel.cancel();
    assert!(worker.join().unwrap().is_err());
    Fixture::assert_recognitions(root, &[FIRST]);
    assert_eq!(
        fixture
            .store()
            .run(&fixture.id, &fixture.vocabulary)
            .unwrap()
            .raw,
        RAW
    );
    Fixture::assert_recognitions(root, &[FIRST, TAIL]);
}

fn verify_changed_engine(root: &Path) {
    let fixture = Fixture::new(root, true);
    fixture.interrupt_at_tail(root);
    let mut selection = fixture.selection.clone();
    selection.language = Some("fr".into());
    let jobs = fixture.store();
    jobs.reselect(&fixture.id, &selection).unwrap();
    assert!(!fixture.prefix().exists());
    fixture.interrupt_at_tail(root);
    fs::write(&selection.model, b"GGUF replaced selection file").unwrap();
    assert_eq!(jobs.run(&fixture.id, &fixture.vocabulary).unwrap().raw, RAW);
    Fixture::assert_recognitions(root, &[FIRST, TAIL, FIRST, TAIL, FIRST, TAIL]);
}

fn verify_abrupt_exit(root: &Path) {
    if env::var_os(CRASH).is_some() {
        let jobs = JobStore::open(&root.join("app")).unwrap();
        let job = jobs.list().unwrap().pop().unwrap();
        let worker = jobs
            .spawn_with_job_progress(&job.id, Vocabulary::new(&[]).unwrap(), None, |progress| {
                if matches!(progress, JobProgress::MediaProcessed(_)) {
                    // Skip destructors, including the job store, to exercise recovery across a real process boundary.
                    std::process::exit(41);
                }
            })
            .unwrap();
        panic!("worker finished unexpectedly: {:?}", worker.join());
    }
    let fixture = Fixture::new(root, true);
    let child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "import_restart_after_abrupt_exit_keeps_the_synced_prefix",
        ])
        .env(CRASH, "1")
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(41),
        "{:?}",
        String::from_utf8_lossy(&child.stderr)
    );
    let jobs = fixture.store();
    assert_eq!(jobs.get(&fixture.id).unwrap().status, JobStatus::Pending);
    assert!(jobs.result(&fixture.id).unwrap().is_none());
    assert_eq!(jobs.run(&fixture.id, &fixture.vocabulary).unwrap().raw, RAW);
    Fixture::assert_recognitions(root, &[FIRST, TAIL]);
}

fn verify_wav_fallback(root: &Path) {
    let fixture = Fixture::new(root, true);
    fs::rename(
        binary(root, "utterlane-audio-codec"),
        binary(root, "codec-inactive"),
    )
    .unwrap();
    let pcm = fs::read(&fixture.source).unwrap();
    let (path, wav) = write_wav(root, &pcm);
    let jobs = fixture.store();
    let job = jobs
        .enqueue_file_with_retention(&path, &fixture.selection, fixture.policy)
        .unwrap();
    assert_eq!(
        jobs.run(&job.id, &fixture.vocabulary).unwrap().raw,
        "words from 1000 through 2001"
    );
    assert_eq!(fs::read(path).unwrap(), wav);
    Fixture::assert_recognitions(root, &["480003:1000:2001"]);
}

fn verify_wav_resume(root: &Path) {
    let fixture = Fixture::new(root, true);
    fs::rename(binary(root, "utterlane-audio-codec"), binary(root, "codec-inactive")).unwrap();
    let mut pcm = 1000_i16.to_le_bytes().repeat(17 * 16_000);
    pcm.extend([0_u8; 2].repeat(16_000));
    pcm.extend(2000_i16.to_le_bytes().repeat(18 * 16_000 - 1));
    pcm.extend(2001_i16.to_le_bytes());
    let (path, wav) = write_wav(root, &pcm);
    let jobs = fixture.store();
    let job = jobs.enqueue_file_with_retention(&path, &fixture.selection, fixture.policy).unwrap();
    assert_eq!(job.import_duration, Some(Duration::from_secs(36)));
    let active = ImportAttempt::new(job.import_duration);
    let stop = root.join("fail-tail");
    fs::write(&stop, []).unwrap();
    assert!(jobs.clone().with_import_attempt(active.clone())
        .run_with_retention(&job.id, &fixture.vocabulary, fixture.policy).is_err());
    let measured = active.audio_progress();
    assert_eq!(measured.processed, Some(Duration::from_secs(18)));
    assert_eq!(measured.percent(), Some(50));
    assert!(!measured.decoded);
    assert!(jobs.result(&job.id).unwrap().is_none());
    fs::remove_file(stop).unwrap();
    let text = jobs.run_with_retention(&job.id, &fixture.vocabulary, fixture.policy).unwrap();
    assert_eq!(text.raw, "words from 1000 through 0 words from 2000 through 2001");
    assert_eq!(fs::read(path).unwrap(), wav);
    Fixture::assert_recognitions(root, &["288000:1000:0", "288000:2000:2001", "288000:2000:2001"]);
}

fn write_wav(root: &Path, pcm: &[u8]) -> (PathBuf, Vec<u8>) {
    let length = pcm.len() as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(length + 36).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&32_000_u32.to_le_bytes());
    wav.extend_from_slice(b"\x02\0\x10\0data");
    wav.extend_from_slice(&length.to_le_bytes());
    wav.extend_from_slice(pcm);
    let path = root.join("original.wav");
    fs::write(&path, &wav).unwrap();
    (path, wav)
}
