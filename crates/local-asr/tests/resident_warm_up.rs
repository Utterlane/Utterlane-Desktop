#![cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

fn compile_fixture(root: &Path) -> PathBuf {
    let dll = root.join(format!("fake-crispasr.{}", env::consts::DLL_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/warmup_crispasr_dll.rs");
    let mut command = Command::new("rustc");
    command.current_dir(root).args(["--crate-type", "cdylib", "--edition=2024", "-C", "debuginfo=0"]);
    if cfg!(windows) {
        command.args(["-C", "target-feature=+crt-static"]);
    }
    assert!(
        command.arg(source).arg("-o").arg(&dll).status().unwrap().success(),
        "could not build the synthetic CrispASR library"
    );
    dll
}

fn request(samples: &[i16]) -> Vec<u8> {
    let mut bytes = (samples.len() as u32).to_le_bytes().to_vec();
    bytes.extend(16_000_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend([0_u8, 0_u8]);
    for sample in samples {
        bytes.extend(sample.to_le_bytes());
    }
    bytes
}

fn call_log_path(root: &Path) -> PathBuf {
    let entry = fs::read_dir(root)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| entry.file_name().to_string_lossy().ends_with(".warmup-calls"))
        .expect("worker never called the synthetic CrispASR library");
    entry.path()
}

struct RunningWorker {
    child: Child,
    ready: mpsc::Receiver<String>,
    rest: mpsc::Receiver<String>,
    reader: Option<thread::JoinHandle<()>>,
}

impl RunningWorker {
    fn start(dll: &Path, model: &Path) -> Self {
        Self::start_with_backend(dll, model, "parakeet")
    }

    fn start_with_backend(dll: &Path, model: &Path, backend: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_utterlane-speech-worker"))
            .arg(dll)
            .arg(model)
            .arg(backend)
            .env_remove("UTTERLANE_SPEECH_CAPTION_PROTOCOL")
            .env_remove("UTTERLANE_SPEECH_OWNERSHIP_PROTOCOL")
            .env_remove("UTTERLANE_SPEECH_WORD_ENDS")
            .env_remove("UTTERLANE_SPEECH_FULL_TIMING")
            .env_remove("UTTERLANE_SPEECH_PCM_TIMING")
            .env_remove("UTTERLANE_SPEECH_PCM_PROGRESS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (rest_tx, rest_rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let _ = ready_tx.send(line);
            let mut rest = String::new();
            let _ = reader.read_to_string(&mut rest);
            let _ = rest_tx.send(rest);
        });
        Self {
            child,
            ready: ready_rx,
            rest: rest_rx,
            reader: Some(reader),
        }
    }

    fn next_line(&self) -> String {
        self.ready
            .recv_timeout(Duration::from_secs(10))
            .expect("worker emitted neither readiness nor an error before the timeout")
    }

    fn write(&mut self, bytes: &[u8]) {
        let stdin = self.child.stdin.as_mut().expect("piped worker input");
        stdin.write_all(bytes).unwrap();
        stdin.flush().unwrap();
    }

    fn finish(mut self) -> (ExitStatus, String, String) {
        drop(self.child.stdin.take());
        let status = self.child.wait().unwrap();
        let rest = self
            .rest
            .recv_timeout(Duration::from_secs(10))
            .expect("worker output reader did not finish after exit");
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let mut stderr = String::new();
        if let Some(mut error) = self.child.stderr.take() {
            let _ = error.read_to_string(&mut stderr);
        }
        (status, rest, stderr)
    }
}

impl Drop for RunningWorker {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn resident_worker_warms_up_once_with_silent_pcm_before_ready_and_discards_output() {
    let root = tempfile::tempdir().unwrap();
    let dll = compile_fixture(root.path());
    let model = root.path().join("warmup.gguf");
    fs::write(&model, b"GGUFok").unwrap();
    let mut worker = RunningWorker::start(&dll, &model);

    let ready = worker.next_line();
    assert_eq!(ready, "READY 1\n");
    let log_path = call_log_path(root.path());
    let before_requests = fs::read_to_string(&log_path).unwrap();
    assert_eq!(
        before_requests.lines().collect::<Vec<_>>(),
        ["call 1 samples 16000 all_zero true"],
        "warm-up must run once with one second of zero PCM before READY"
    );

    let mut input = request(&[100, -200, 300, 0]);
    input.extend(request(&[1, 2]));
    worker.write(&input);
    let (status, rest, stderr) = worker.finish();
    assert!(status.success(), "worker failed: {stderr}");
    assert_eq!(ready + &rest, "READY 1\nTEXT 5\nhelloTEXT 5\nhello");
    assert_eq!(
        fs::read_to_string(&log_path).unwrap().lines().collect::<Vec<_>>(),
        [
            "call 1 samples 16000 all_zero true",
            "call 2 samples 4 all_zero false",
            "call 3 samples 2 all_zero false",
        ],
        "warm-up must not repeat for subsequent requests"
    );
    assert!(stderr.is_empty(), "unexpected worker stderr: {stderr}");
}

#[test]
fn resident_worker_accepts_cohere_v2_and_passes_it_to_session_open() {
    let root = tempfile::tempdir().unwrap();
    let dll = compile_fixture(root.path());
    let model = root.path().join("cohere.gguf");
    fs::write(&model, b"GGUFok").unwrap();
    let mut worker = RunningWorker::start_with_backend(&dll, &model, "cohere_v2");
    let ready = worker.next_line();
    assert_eq!(ready, "READY 1\n");
    let backend = fs::read_to_string(format!("{}.open-backend", model.display())).unwrap();
    assert_eq!(backend, "cohere_v2");
    worker.write(&request(&[100, -200, 300, 0]));
    let (status, rest, stderr) = worker.finish();
    assert!(status.success(), "worker failed: {stderr}");
    assert_eq!(ready + &rest, "READY 1\nTEXT 5\nhello");
    assert!(stderr.is_empty(), "unexpected worker stderr: {stderr}");
}

#[test]
fn resident_worker_rejects_unlisted_backends_before_loading_the_library() {
    let root = tempfile::tempdir().unwrap();
    let dll = compile_fixture(root.path());
    let model = root.path().join("rejected.gguf");
    fs::write(&model, b"GGUFok").unwrap();
    for backend in [
        "cohere",
        "cohere-transcribe",
        "cohere_translate",
        "arbitrary",
    ] {
        let worker = RunningWorker::start_with_backend(&dll, &model, backend);
        let ready = worker.next_line();
        assert_eq!(
            ready, "ERROR\n",
            "backend {backend} must be rejected before READY"
        );
        let (status, rest, stderr) = worker.finish();
        assert!(!status.success(), "backend {backend} must fail");
        assert_eq!(ready + &rest, "ERROR\n");
        assert!(
            stderr.contains("usage:")
                && stderr.contains("parakeet")
                && stderr.contains("cohere_v2"),
            "backend {backend} diagnostic: {stderr}"
        );
        assert!(
            !root.path().join("rejected.gguf.open-backend").exists(),
            "backend {backend} must not load the native library"
        );
    }
}

#[test]
fn resident_worker_warm_up_failure_reports_error_before_ready() {
    let root = tempfile::tempdir().unwrap();
    let dll = compile_fixture(root.path());
    let model = root.path().join("fail.gguf");
    fs::write(&model, b"GGUFwarmupfail").unwrap();
    let worker = RunningWorker::start(&dll, &model);

    let ready = worker.next_line();
    assert_eq!(ready, "ERROR\n", "warm-up failure must report readiness failure instead of READY");
    let (status, rest, stderr) = worker.finish();
    assert!(!status.success(), "warm-up failure must exit non-zero");
    assert_eq!(ready + &rest, "ERROR\n");
    assert!(stderr.contains("warm-up failed"), "worker diagnostic did not identify warm-up failure: {stderr}");
    let log_path = call_log_path(root.path());
    assert_eq!(
        fs::read_to_string(log_path).unwrap().lines().collect::<Vec<_>>(),
        ["call 1 samples 16000 all_zero true"]
    );
}
