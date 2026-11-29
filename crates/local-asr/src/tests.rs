use super::*;

#[test]
fn will_not_dispatch_a_download_a_companion_or_a_non_speech_backend() {
    for probe in [
        "model:\n  backend: parakeet\n  status: would download\n  path: /chosen\n",
        "model:\n  backend: confucius4-tts\n  status: cached/local\n  path: /chosen\n",
        "model:\n  backend: qwen3\n  status: cached/local\n  path: /chosen\ncompanion:\n  status: cached/local\n",
        "model:\n  status: cached/local\n  path: /chosen\n",
    ] {
        assert!(speech_backend(probe, Path::new("/chosen")).is_err());
    }
    let r2t2 =
        "model:\r\n  backend:   qwen3\r\n  status:    cached/local\r\n  path:      /chosen\r\n";
    assert_eq!(speech_backend(r2t2, Path::new("/chosen")).unwrap(), "qwen3");
    assert!(speech_backend(r2t2, Path::new("/elsewhere")).is_err());
}

#[test]
fn reports_failed_process_status_even_if_the_child_closes_the_pcm_pipe() {
    // The native Rust test harness rejects an unknown option with a diagnostic and nonzero exit. It never reads stdin, like a backend whose model failed to load.
    let mut cmd = command(&std::env::current_exe().unwrap());
    cmd.arg("--utterlane-invalid-test-option");
    let samples = vec![0; 128 * 1024];
    let header = pcm_header(samples.len(), 16_000, 1).unwrap();
    let error = run(
        cmd,
        Input::Pcm {
            header,
            samples: &samples,
        },
        "transcription",
    )
    .unwrap_err();
    match error {
        AsrError::Engine {
            status, diagnostic, ..
        } => {
            assert!(!status.success());
            assert!(diagnostic.contains("utterlane-invalid-test-option"));
        }
        other => panic!(
            "expected the engine failure rather than a partial transcript or broken pipe: {other}"
        ),
    }
}

#[test]
fn pcm_header_describes_frames_and_rejects_lossy_or_overflowing_shapes() {
    let header = pcm_header(6, 48_000, 2).unwrap();
    assert_eq!(&header[0..4], b"RIFF");
    assert_eq!(&header[4..8], &48u32.to_le_bytes());
    assert_eq!(&header[8..16], b"WAVEfmt ");
    assert_eq!(&header[20..24], &[1, 0, 2, 0]);
    assert_eq!(&header[24..28], &48_000u32.to_le_bytes());
    assert_eq!(&header[28..32], &192_000u32.to_le_bytes());
    assert_eq!(&header[32..36], &[4, 0, 16, 0]);
    assert_eq!(&header[36..44], b"data\x0c\0\0\0");
    for (samples, rate, channels) in [
        (0, 16_000, 1),
        (1, 0, 1),
        (1, 16_000, 0),
        (3, 16_000, 2),
        (1, u32::MAX, 1),
        (usize::MAX, 16_000, 1),
    ] {
        assert!(pcm_header(samples, rate, channels).is_err());
    }
}

#[test]
fn does_not_publish_empty_or_damaged_text() {
    assert!(transcript(b"\r\n").is_err());
    assert!(transcript(&[0xff]).is_err());
    assert_eq!(
        transcript(" bonjour\n世界\r\n".as_bytes()).unwrap(),
        "bonjour\n世界"
    );
}
