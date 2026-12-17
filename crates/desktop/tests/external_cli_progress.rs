use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use utterlane_desktop::finalization::{
    ESTIMATE_STALE_AFTER, SavedSpeechPass, SpeechPassKind, SpeechPassProgress,
};

#[test]
fn external_cli_progress_advances_shared_speech_pass_before_completion() {
    let root = tempfile::tempdir().unwrap();
    let exe = root.path().join(format!("fake-progress-cli{}", env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../local-asr/tests/fixtures/progress_cli.rs");
    assert!(
        Command::new("rustc")
            .current_dir(root.path())
            .args(["--edition=2024", "-C", "debuginfo=0"])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    let model = root.path().join("progress.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let wav = root.path().join("fixture.wav");
    fs::write(
        &wav,
        b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\0\0",
    )
    .unwrap();
    let engine = local_asr::CrispAsr::new(&exe, &model).unwrap();
    let progress = Arc::new(Mutex::new(SpeechPassProgress::new(SavedSpeechPass {
        kind: SpeechPassKind::UnsafeJoin,
        frames: 400,
        sample_rate: 100,
        measured_audio_per_wall: Some(2.0),
        reused_suffix_frames: 0,
    })));
    let origin = Instant::now();
    let (events_tx, events_rx) = mpsc::channel();
    let events_tx = Mutex::new(events_tx);
    let observed_progress = Arc::clone(&progress);
    let worker = thread::spawn(move || {
        let observer = move |event: local_asr::DecodeEvent| {
            if let local_asr::DecodeEvent::Progress(sample) = event {
                let at = origin
                    + Duration::from_millis(u64::from(sample.completed) * 1000 / u64::from(sample.total));
                observed_progress
                    .lock()
                    .unwrap()
                    .observe(sample.completed, sample.total, at);
                let _ = events_tx.lock().unwrap().send((sample.completed, sample.total));
            }
        };
        engine.transcribe_wav_with_events(&wav, &observer)
    });
    assert_eq!(
        events_rx.recv_timeout(Duration::from_secs(5)).expect("external progress before completion"),
        (1, 4)
    );
    assert!(events_rx.try_recv().is_err(), "the fixture must still be held before its terminal transcript");
    let at_quarter = origin + Duration::from_millis(250);
    {
        let pass = progress.lock().unwrap();
        let projection = pass.projection_at(at_quarter);
        assert_eq!(projection.fraction, 0.25);
        assert!(projection.remaining.is_some());
        assert!(!pass.estimate_unavailable_at(at_quarter + ESTIMATE_STALE_AFTER - Duration::from_nanos(1)));
    }
    fs::write(model.with_extension("release"), b"release").unwrap();
    assert_eq!(worker.join().unwrap().unwrap(), "external progress transcript");
    assert_eq!(events_rx.try_iter().collect::<Vec<_>>(), [(3, 4), (4, 4)]);
    let pass = progress.lock().unwrap();
    let complete = pass.projection_at(origin + Duration::from_secs(1));
    assert_eq!(complete.fraction, 1.0);
    assert_eq!(complete.remaining, Some(Duration::ZERO));
}
