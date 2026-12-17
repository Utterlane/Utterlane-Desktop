use local_asr::{CrispAsr, DecodeEvent, DecodeProgress};
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

fn compile_fixture(root: &Path) -> std::path::PathBuf {
    let exe = root.join(format!("fake-progress-cli{}", env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/progress_cli.rs");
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

fn fixture_wav(root: &Path) -> std::path::PathBuf {
    let wav = root.join("fixture.wav");
    fs::write(
        &wav,
        b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\0\0",
    )
    .unwrap();
    wav
}

#[test]
fn external_cli_path_never_emits_a_resident_warm_up_decode() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let exe = compile_fixture(root);
    let wav = fixture_wav(root);
    let model = root.join("warmupguard.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let engine = CrispAsr::new(&exe, &model).unwrap();
    assert!(!engine.has_resident_session(), "external CLI must not create a resident warm-up worker");
    assert_eq!(engine.transcribe_wav(&wav).unwrap(), "external warmup guard transcript");
    let calls = fs::read_to_string(model.with_extension("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1, "one real external decode, no warm-up request");
}

#[test]
fn external_cli_progress_is_capability_gated_parsed_and_safe() {
    let root = env::temp_dir().join(format!("utterlane-progress-cli-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let exe = compile_fixture(&root);
    let wav = fixture_wav(&root);

    // A selected executable outside bundled_executable still receives --print-progress when the
    // lightweight resolver probe accepts it, and its documented lines reach the event observer.
    let model = root.join("progress.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let engine = CrispAsr::new(&exe, &model).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&events);
    let worker = {
        let wav = wav.clone();
        thread::spawn(move || {
            engine.transcribe_wav_with_events(&wav, &move |event| {
                observed.lock().unwrap().push(event.clone());
            })
        })
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while !events.lock().unwrap().iter().any(|event| matches!(event, DecodeEvent::Progress(_))) {
        assert!(Instant::now() < deadline, "first external progress line did not arrive");
        thread::sleep(Duration::from_millis(5));
    }
    // The fixture is still holding the process open until the release marker appears.
    assert!(matches!(
        events.lock().unwrap().first(),
        Some(DecodeEvent::Progress(DecodeProgress { completed: 1, total: 4 }))
    ));
    fs::write(model.with_extension("release"), b"release").unwrap();
    assert_eq!(worker.join().unwrap().unwrap(), "external progress transcript");
    let progress: Vec<_> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            DecodeEvent::Progress(sample) => Some((sample.completed, sample.total)),
            DecodeEvent::Caption(_) => None,
        })
        .collect();
    assert_eq!(progress, [(1, 4), (3, 4), (4, 4)]);

    // Invalid or misleading stderr lines never become decoder events and never panic.
    let malformed = root.join("malformed.gguf");
    fs::write(&malformed, b"GGUF").unwrap();
    let engine = CrispAsr::new(&exe, &malformed).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&events);
    let text = engine
        .transcribe_wav_with_events(&wav, &move |event| {
            observed.lock().unwrap().push(event.clone());
        })
        .unwrap();
    assert_eq!(text, "safe malformed transcript");
    assert!(events.lock().unwrap().is_empty());

    // An engine that rejects --print-progress must never receive it; plain recognition remains intact.
    let noflag = root.join("noflag.gguf");
    fs::write(&noflag, b"GGUF").unwrap();
    let engine = CrispAsr::new(&exe, &noflag).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&events);
    let text = engine
        .transcribe_wav_with_events(&wav, &move |event| {
            observed.lock().unwrap().push(event.clone());
        })
        .unwrap_or_else(|error| panic!("unsupported flag fallback failed: {error}"));
    assert_eq!(text, "plain external transcript");
    assert!(events.lock().unwrap().is_empty());

    // A probe that changes to a different valid supported backend is also not proof that the
    // selected engine/backend pair supports --print-progress. The flag stays off and plain
    // recognition succeeds using the originally probed backend.
    let swapped = root.join("swapped.gguf");
    fs::write(&swapped, b"GGUF").unwrap();
    let engine = CrispAsr::new(&exe, &swapped).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&events);
    let text = engine
        .transcribe_wav_with_events(&wav, &move |event| {
            observed.lock().unwrap().push(event.clone());
        })
        .unwrap_or_else(|error| panic!("swapped resolver fallback failed: {error}"));
    assert_eq!(text, "plain swapped transcript");
    assert!(events.lock().unwrap().is_empty());

    for entry in fs::read_dir(&root).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
    fs::remove_dir(root).unwrap();
}
