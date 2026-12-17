use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use utterlane_desktop::{
    settings::Settings,
    transcription::{EngineSelection, ImportAttempt, JobProgress, JobStore},
    vocabulary::Vocabulary,
};

fn compile_cli(root: &Path) -> PathBuf {
    let exe = root.join(format!("fake-progress-cli{}", env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../local-asr/tests/fixtures/progress_cli.rs");
    assert!(
        Command::new("rustc")
            .current_dir(root)
            .args(["--edition=2024", "-C", "debuginfo=0"])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    exe
}

struct Hold {
    model: PathBuf,
}

impl Hold {
    fn new(model: PathBuf) -> Self {
        Self { model }
    }
    fn begin(&self) {
        fs::write(self.model.with_extension("begin"), b"begin").unwrap();
    }
    fn release(&self) {
        fs::write(self.model.with_extension("release"), b"release").unwrap();
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = fs::write(self.model.with_extension("begin"), b"release");
        let _ = fs::write(self.model.with_extension("release"), b"release");
    }
}

fn wait_marker(path: &Path, worker: &thread::JoinHandle<io::Result<utterlane_desktop::transcription::JobResult>>) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !path.exists() {
        assert!(!worker.is_finished(), "import worker finished before the fixture marker appeared");
        assert!(Instant::now() < deadline, "fixture marker did not appear: {path:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_processed(
    attempt: &ImportAttempt,
    minimum: Duration,
    worker: &thread::JoinHandle<io::Result<utterlane_desktop::transcription::JobResult>>,
) -> utterlane_desktop::transcription::ImportAudioProgress {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let audio = attempt.audio_progress();
        if audio.processed.is_some_and(|processed| processed >= minimum) {
            return audio;
        }
        assert!(!worker.is_finished(), "import worker returned before progress advanced: {audio:?}");
        assert!(Instant::now() < deadline, "import progress did not advance before decode returned: {audio:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn write_wav(path: &Path, samples: &[i16]) {
    let length = (samples.len() * 2) as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(length + 36).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&32_000_u32.to_le_bytes());
    wav.extend_from_slice(b"\x02\0\x10\0data");
    wav.extend_from_slice(&length.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(path, wav).unwrap();
}

fn selection(root: &Path, exe: &Path) -> (EngineSelection, PathBuf) {
    let model = root.join("import.gguf");
    fs::write(&model, b"GGUF").unwrap();
    (
        EngineSelection {
            executable: exe.to_owned(),
            model: model.clone(),
            language: None,
            resources: Default::default(),
        },
        model,
    )
}

#[test]
fn held_open_external_wav_import_reports_start_progress_and_completion() {
    let root = tempfile::tempdir().unwrap();
    let exe = compile_cli(root.path());
    let app = root.path().join("app");
    fs::create_dir(&app).unwrap();
    let wav = root.path().join("import-fallback.wav");
    write_wav(&wav, &vec![1000_i16; 4 * 16_000]);
    let original = fs::read(&wav).unwrap();
    let (config, model) = selection(root.path(), &exe);
    let hold = Hold::new(model.clone());
    let store = JobStore::open(&app).unwrap();
    let policy = Settings::default().retention_policy();
    let job = store.enqueue_file_with_retention(&wav, &config, policy).unwrap();
    assert_eq!(job.import_duration, Some(Duration::from_secs(4)));
    let attempt = ImportAttempt::new(job.import_duration);
    let jobs = store.with_import_attempt(attempt.clone());
    let worker = thread::spawn(move || {
        jobs.run_with_retention(&job.id, &Vocabulary::new(&[]).unwrap(), policy)
    });

    wait_marker(&model.with_extension("entered"), &worker);
    let started = attempt.audio_progress();
    assert_eq!(started.processed, Some(Duration::ZERO), "decode start must be visible before progress: {started:?}");
    assert_eq!(started.percent(), Some(0));
    assert!(started.last_observation.is_some(), "decode start must record a real observation: {started:?}");
    assert!(!started.decoded);

    hold.begin();
    let observed = wait_processed(&attempt, Duration::from_secs(1), &worker);
    assert_eq!(observed.percent(), Some(25));
    assert!(!observed.decoded);
    assert!(observed.last_observation.is_some());
    assert!(observed.eta_at(Instant::now()).is_some(), "fresh held progress must keep an ETA: {observed:?}");
    assert!(!observed.estimate_unavailable_at(Instant::now()));

    hold.release();
    let result = worker.join().unwrap().unwrap();
    assert_eq!(result.raw, "import progress transcript");
    let complete = attempt.audio_progress();
    assert!(complete.decoded);
    assert_eq!(complete.processed, Some(Duration::from_secs(4)));
    assert_eq!(complete.total, Some(Duration::from_secs(4)));
    assert_eq!(complete.percent(), Some(100));
    assert_eq!(complete.eta(), None);
    assert_eq!(complete.stale_at(), None);
    assert_eq!(fs::read(&wav).unwrap(), original);
}

#[test]
fn held_open_bounded_wav_window_import_reports_progress_and_preserves_text() {
    let root = tempfile::tempdir().unwrap();
    let exe = compile_cli(root.path());
    let app = root.path().join("app");
    fs::create_dir(&app).unwrap();
    let wav = root.path().join("import-window.wav");
    let mut samples = vec![1000_i16; 32 * 16_000];
    samples[12 * 16_000..14 * 16_000].fill(0);
    write_wav(&wav, &samples);
    let original = fs::read(&wav).unwrap();
    let (config, model) = selection(root.path(), &exe);
    let hold = Hold::new(model.clone());
    let store = JobStore::open(&app).unwrap();
    let policy = Settings::default().retention_policy();
    assert!(policy.text.is_some());
    let job = store.enqueue_file_with_retention(&wav, &config, policy).unwrap();
    assert_eq!(job.import_duration, Some(Duration::from_secs(32)));
    let attempt = ImportAttempt::new(job.import_duration);
    let jobs = store.with_import_attempt(attempt.clone());
    let worker = thread::spawn(move || {
        jobs.run_with_retention(&job.id, &Vocabulary::new(&[]).unwrap(), policy)
    });

    wait_marker(&model.with_extension("entered"), &worker);
    let started = attempt.audio_progress();
    assert_eq!(started.processed, Some(Duration::ZERO), "bounded window start must be visible: {started:?}");
    assert_eq!(started.percent(), Some(0));
    assert!(started.last_observation.is_some());
    assert!(!started.decoded);

    hold.begin();
    let observed = wait_processed(&attempt, Duration::from_millis(3_500), &worker);
    assert_eq!(observed.percent(), Some(10), "{observed:?}");
    assert_eq!(observed.processed, Some(Duration::from_millis(3_500)));
    assert!(!observed.decoded);
    assert!(observed.last_observation.is_some());
    assert!(!observed.estimate_unavailable_at(Instant::now()));

    hold.release();
    let result = worker.join().unwrap().unwrap();
    assert_eq!(result.raw, "import progress transcript import progress transcript");
    let complete = attempt.audio_progress();
    assert!(complete.decoded);
    assert_eq!(complete.processed, Some(Duration::from_secs(32)));
    assert_eq!(complete.percent(), Some(100));
    assert_eq!(fs::read(&wav).unwrap(), original);
}

const RESIDENT_CHILD: &str = "UTTERLANE_TEST_M5_RESIDENT_CHILD";

#[test]
fn resident_dropped_timing_prefix_reports_progress_inside_non_timing_window() {
    if let Some(root) = env::var_os(RESIDENT_CHILD) {
        dropped_timing_child(Path::new(&root));
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let bundle = root.path().join("crispasr");
    fs::create_dir(&bundle).unwrap();
    let worker = root.path().join(format!("timed-suffix-worker{}", env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../local-asr/tests/fixtures/timed_suffix_worker.rs");
    assert!(
        Command::new("rustc")
            .current_dir(root.path())
            .args(["--edition=2024", "-C", "debuginfo=0"])
            .arg(source)
            .arg("-o")
            .arg(&worker)
            .status()
            .unwrap()
            .success()
    );
    let engine_name = format!("crispasr{}", env::consts::EXE_SUFFIX);
    fs::copy(&worker, bundle.join(&engine_name)).unwrap();
    fs::copy(&worker, bundle.join(format!("utterlane-speech-worker{}", env::consts::EXE_SUFFIX))).unwrap();
    fs::write(bundle.join(if env::consts::OS == "windows" { "crispasr.dll" } else { "libcrispasr.so" }), b"fixture").unwrap();
    let runner = root.path().join(format!("import-progress-runner{}", env::consts::EXE_SUFFIX));
    fs::copy(env::current_exe().unwrap(), &runner).unwrap();
    let output = Command::new(&runner)
        .args([
            "--exact",
            "resident_dropped_timing_prefix_reports_progress_inside_non_timing_window",
            "--nocapture",
        ])
        .env(RESIDENT_CHILD, root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "resident child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn dropped_timing_child(root: &Path) {
    local_asr::resident::enable();
    let bundle = root.join("crispasr");
    let executable = bundle.join(format!("crispasr{}", env::consts::EXE_SUFFIX));
    let model = root.join("resident-dropped-timing.gguf");
    fs::write(&model, b"GGUFdroptiming").unwrap();
    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    let wav = root.join("dropped-timing.wav");
    let mut samples = vec![1000_i16; 32 * 16_000];
    samples[12 * 16_000..14 * 16_000].fill(0);
    write_wav(&wav, &samples);
    let selection = EngineSelection {
        executable,
        model: model.clone(),
        language: None,
        resources: Default::default(),
    };
    let store = JobStore::open(&app).unwrap();
    let policy = Settings::default().retention_policy();
    assert!(policy.text.is_some());
    let job = store.enqueue_file_with_retention(&wav, &selection, policy).unwrap();
    assert_eq!(job.import_duration, Some(Duration::from_secs(32)));
    let attempt = ImportAttempt::new(job.import_duration);
    let jobs = store.with_import_attempt(attempt.clone());
    let worker = thread::spawn(move || {
        jobs.run_with_retention(&job.id, &Vocabulary::new(&[]).unwrap(), policy)
    });
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let audio = attempt.audio_progress();
        if audio.processed.is_some_and(|processed| processed >= Duration::from_millis(18_500)) {
            break;
        }
        if worker.is_finished() {
            panic!("resident dropped-timing import returned before intra-window progress: {audio:?}");
        }
        assert!(Instant::now() < deadline, "resident dropped-timing progress did not arrive: {audio:?}");
        thread::sleep(Duration::from_millis(5));
    }
    let held = attempt.audio_progress();
    assert!(!held.decoded, "progress must arrive before the second decode finishes: {held:?}");
    fs::write(format!("{}.continue", model.display()), b"release").unwrap();
    let result = worker.join().unwrap().unwrap();
    assert_eq!(result.raw, "hello hello");
    let complete = attempt.audio_progress();
    assert!(complete.decoded);
    assert_eq!(complete.total, Some(Duration::from_secs(32)));
    assert_eq!(complete.percent(), Some(100));
    local_asr::resident::shutdown();
}

#[test]
fn malformed_external_progress_lines_leave_import_text_and_final_progress_safe() {
    let root = tempfile::tempdir().unwrap();
    let exe = compile_cli(root.path());
    let app = root.path().join("app");
    fs::create_dir(&app).unwrap();
    let wav = root.path().join("malformed-import.wav");
    write_wav(&wav, &vec![1000_i16; 4 * 16_000]);
    let original = fs::read(&wav).unwrap();
    let model = root.path().join("malformed.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let config = EngineSelection {
        executable: exe,
        model,
        language: None,
        resources: Default::default(),
    };
    let store = JobStore::open(&app).unwrap();
    let policy = Settings::default().retention_policy();
    let job = store.enqueue_file_with_retention(&wav, &config, policy).unwrap();
    let attempt = ImportAttempt::new(job.import_duration);
    let jobs = store.with_import_attempt(attempt.clone());
    let observed = Arc::new(Mutex::new(Vec::new()));
    let seen = observed.clone();
    let id = job.id.clone();
    let result = jobs
        .spawn_with_job_progress(&id, Vocabulary::new(&[]).unwrap(), Some(policy), move |event| {
            if let JobProgress::MediaProcessed(duration) = event {
                seen.lock().unwrap().push(duration);
            }
        })
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(result.raw, "safe malformed transcript");
    assert_eq!(
        observed.lock().unwrap().as_slice(),
        [Duration::from_secs(4)],
        "malformed lines must not invent intermediate progress; only actual completion advances"
    );
    let complete = attempt.audio_progress();
    assert!(complete.decoded);
    assert_eq!(complete.processed, Some(Duration::from_secs(4)));
    assert_eq!(complete.total, Some(Duration::from_secs(4)));
    assert_eq!(complete.percent(), Some(100));
    assert_eq!(complete.stale_at(), None);
    assert_eq!(fs::read(&wav).unwrap(), original);
}
