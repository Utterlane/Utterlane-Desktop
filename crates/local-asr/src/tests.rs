use super::speaker::speaker_segments;
use super::*;

#[test]
fn decoder_defaults_leave_cli_resource_selection_to_crispasr() {
    let engine = CrispAsr {
        executable: "fixture".into(),
        model: "fixture.gguf".into(),
        backend: "parakeet".into(),
        language: None,
        background_paused: None,
        live: false,
        threads: None,
        processors: None,
        cancellation: Cancellation::default(),
        progress_supported: false,
        #[cfg(windows)]
        resident: None,
    };
    let args = |engine: &CrispAsr| engine.inference_command()
        .get_args().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>();
    assert!(!args(&engine).iter().any(|arg| matches!(arg.as_str(), "--threads" | "--processors")));
    let configured = engine.with_resources(Some(3), Some(2));
    assert!(args(&configured).windows(2).any(|pair| pair == ["--threads", "3"]));
    assert!(args(&configured).windows(2).any(|pair| pair == ["--processors", "2"]));
}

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
        &Cancellation::default(),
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
fn speaker_labeling_rejects_a_truncated_wav_before_launching_the_engine() {
    let root = std::env::temp_dir().join(format!("utterlane-speaker-wav-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let wav = root.join("truncated.wav");
    fs::write(&wav, b"RIFF\x26\0\0\0WAVE").unwrap();
    let model = root.join("fixture.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let engine = CrispAsr {
        executable: root.join("absent-engine"),
        model: model.clone(),
        backend: "parakeet".into(),
        language: None,
        background_paused: None,
        live: false,
        threads: None,
        processors: None,
        cancellation: Cancellation::default(),
        progress_supported: false,
        #[cfg(windows)]
        resident: None,
    };
    let result = engine.label_wav(&wav, &model, "Prior transcript");
    fs::remove_file(wav).unwrap();
    fs::remove_file(model).unwrap();
    fs::remove_dir(root).unwrap();
    assert!(
        matches!(result, Err(AsrError::InvalidAudio(_))),
        "{result:?}"
    );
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

#[test]
fn sortformer_stdout_preserves_languages_and_unattributed_segments() {
    let output = "[00:00:00.210 --> 00:00:01.080]  (speaker 0) Bonjour.\r\n[00:00:01.080 --> 00:00:02.000]  你好！\r\n[00:00:02.000 --> 00:00:03.230]  (speaker 7) مرحبًا.\r\n";
    let segments = speaker_segments(output.as_bytes(), "Bonjour. 你好！ مرحبًا.").unwrap();
    assert_eq!(segments.len(), 3);
    assert_eq!((segments[0].start_ms, segments[0].end_ms), (210, 1080));
    assert_eq!(segments[0].speaker, Some(1));
    assert_eq!(segments[1].speaker, None);
    assert_eq!(segments[1].text, "你好！");
    assert_eq!(segments[2].speaker, Some(8));
    assert_eq!(segments[2].text, "مرحبًا.");
}

#[test]
fn declined_enrichment_never_publishes_partial_changed_or_invented_labels() {
    for (output, plain) in [
        ("[00:00:00.000 --> 00:00:01.000]  hello", "hello"),
        (
            "[00:00:00.000 --> 00:00:01.000]  (speaker 0) hello",
            "hello there",
        ),
        ("[00:00:00.000 --> 00:00:01.000]  (speaker 0) lost", "kept"),
        (
            "[00:00:00.000 --> 00:00:01.000]  (speaker 0) hello",
            "(speaker 0) hello",
        ),
        (
            "[00:00:01.000 --> 00:00:00.000]  (speaker 0) hello",
            "hello",
        ),
        (
            "[00:00:01.000 --> 00:00:01.000]  (speaker 0) hello",
            "hello",
        ),
        (
            "[00:00:00.000 --> 00:61:00.000]  (speaker 0) hello",
            "hello",
        ),
        (
            "[00:00:00.000 --> 00:00:01.000]  (speaker 8) hello",
            "hello",
        ),
        (
            "[00:00:00.000 --> 00:00:01.000]  (speaker ?) hello",
            "hello",
        ),
        (
            "[00:00:00.000 --> 00:00:01.000]  (speaker 0) hello\nunframed",
            "hello",
        ),
    ] {
        assert!(
            speaker_segments(output.as_bytes(), plain).is_err(),
            "{output}"
        );
    }
    assert!(speaker_segments(&[0xff], "text").is_err());
}

#[test]
fn labeled_output_requires_positive_confirmation_from_the_selected_diarizer() {
    let stdout = b"[00:00:00.000 --> 00:00:01.000]  (speaker 0) test";
    for diagnostic in [
        "",
        "crispasr[diarize]: foxnose global pass — 3 turn(s) over 1.0 s",
        "crispasr[diarize]: sortformer global pass — 0 turn(s) over 1.0 s",
        "crispasr[diarize]: sortformer global pass failed after 2 attempts",
    ] {
        assert!(super::speaker::confirmed_segments(stdout, diagnostic, "test").is_err());
    }
    let diagnostic = "crispasr[diarize]: sortformer global pass — 1 turn(s) over 1.0 s";
    assert_eq!(
        super::speaker::confirmed_segments(stdout, diagnostic, "test").unwrap()[0].speaker,
        Some(1)
    );
}

#[test]
fn suggested_speech_artifact_matches_the_chosen_ultra_publisher_pin() {
    let first = MODEL_CATALOG
        .iter()
        .find(|model| model.kind == ModelKind::Speech)
        .unwrap();
    assert_eq!(first.filename, "parakeet-ultra-q8_0.gguf");
    assert_eq!(first.bytes, 674_342_400);
    assert_eq!(
        first.sha256,
        "ebf1186c3dc7e77f71877a5380a73e39d5c0aaf5cb55e65e56b077b1b2aacef1"
    );
    assert_eq!(
        first.url,
        "https://huggingface.co/cstr/parakeet-ultra-GGUF/resolve/252cd632a21e98ba5edbdeb61c7274d01c54cb73/parakeet-ultra-q8_0.gguf"
    );
}

/// The compact Redux option is the standard Q2_0 conversion from CrispASR PR #624, not the
/// transcribe.cpp TQ1_G128 layout or an older Redux dequantisation. Pin the publisher bytes so
/// that a partially uploaded or differently converted file is rejected before it is selected.
#[test]
fn redux_q2_0_catalog_entry_pins_the_smaller_standard_quantization() {
    let model = MODEL_CATALOG
        .iter()
        .find(|model| model.id == "parakeet-redux-q2_0")
        .expect("the compact Moondream Parakeet Redux Q2_0 option is catalogued");
    assert_eq!(model.name, "Moondream Parakeet Redux Q2_0");
    assert_eq!(model.kind, ModelKind::Speech);
    assert_eq!(model.filename, "parakeet-redux-q2_0.gguf");
    assert_eq!(model.bytes, 217_248_256);
    assert_eq!(
        model.sha256,
        "227c2a59d5bb7f543edfe40fda44b380c8e7100f2409468029be99fc9b0caaf9"
    );
    assert_eq!(
        model.url,
        "https://huggingface.co/cstr/parakeet-redux-GGUF/resolve/da54375705b594a5b8bedc0d36b75f068bd66e12/parakeet-redux-q2_0.gguf"
    );
    let q4_k = MODEL_CATALOG
        .iter()
        .find(|model| model.id == "parakeet-redux-q4_k")
        .unwrap();
    assert!(
        model.bytes < q4_k.bytes,
        "Q2_0 must be the smaller Redux option"
    );
    assert_eq!(
        MODEL_CATALOG
            .iter()
            .filter(|model| model.id == "parakeet-redux-q2_0")
            .count(),
        1,
        "one stable id maps to one acquisition source"
    );
}

#[test]
fn catalog_ladders_cover_the_published_quant_sets() {
    let speaker: Vec<_> = MODEL_CATALOG
        .iter()
        .filter(|model| model.kind == ModelKind::Speaker)
        .collect();
    for quant in [
        "q3_k", "iq4_xs", "iq4_nl", "q4_0", "q4_k", "q4_1", "q5_0", "q5_1", "q5_k", "q6_k", "q8_0",
    ] {
        assert!(
            speaker.iter().any(|model| model.quant == quant),
            "missing speaker quant {quant}"
        );
    }
    assert!(!speaker.iter().any(|model| model.quant == "q2_k"));
    let q8 = speaker.iter().find(|model| model.quant == "q8_0").unwrap();
    assert_eq!(q8.repo_id, "nvidia/Nemotron-3-Diarization");
    assert_eq!(q8.bytes, 107_012_128);
    for (family, quants) in [
        ("parakeet-ultra", vec!["f16", "q4_k", "q8_0"]),
        ("parakeet-redux", vec!["f16", "q2_0", "q4_k", "q8_0"]),
        ("r2t2", vec!["f16", "q4_k", "q8_0"]),
    ] {
        for quant in quants {
            assert!(
                MODEL_CATALOG
                    .iter()
                    .any(|model| model.family == family && model.quant == quant),
                "{family} missing {quant}"
            );
        }
    }
    for model in MODEL_CATALOG {
        assert!(!model.url.is_empty() && !model.license.is_empty() && model.ram_mib > 0);
        assert_eq!(
            model.url,
            format!(
                "https://huggingface.co/{}/resolve/{}/{}",
                model.repo_id, model.revision, model.filename
            )
        );
    }
}

#[test]
fn catalog_verifies_all_bytes_including_after_the_first_buffer() {
    let root = std::env::temp_dir().join(format!("utterlane-catalog-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("renamed.gguf");
    let model = ModelArtifact {
        id: "fixture",
        name: "Fixture",
        family: "fixture",
        family_name: "Fixture",
        quant: "q4_k",
        kind: ModelKind::Speaker,
        filename: "original.gguf",
        url: "",
        repo_id: "fixture/repo",
        revision: "0123456789abcdef0123456789abcdef01234567",
        bytes: 130004,
        sha256: "e68ad29d28d4403db22913f19409be91d5adec2d13943cd892be5f05cbf093c5",
        license: "test",
        ram_mib: 1,
        ram_measured: false,
    };
    let mut bytes = b"GGUF".to_vec();
    bytes.resize(130004, b'a');
    fs::write(&path, &bytes).unwrap();
    assert_eq!(
        model.verify_local(&path).unwrap(),
        path.canonicalize().unwrap()
    );
    *bytes.last_mut().unwrap() = b'b';
    fs::write(&path, &bytes).unwrap();
    assert!(model.verify_local(&path).is_err());
    fs::write(&path, b"GGUF").unwrap();
    assert!(model.verify_local(&path).is_err());
    assert!(model.verify_local("auto").is_err());
    fs::remove_file(path).unwrap();
    fs::remove_dir(root).unwrap();
}
#[test]
fn slice_progress_survives_pipe_chunking_and_ignores_non_progress_diagnostics() {
    let sample = b"Starting model\r\ncrispasr: progress =  25% (1/4 slices)\r\n\
             crispasr: progress =  66% (2/4 slices)\ncrispasr: progress = 100% (4/4 slices)\n";
    let seen = std::sync::Mutex::new(Vec::new());
    let record = |event| seen.lock().unwrap().push(event);
    struct SevenBytes<'a>(&'a [u8]);
    impl io::Read for SevenBytes<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let limit = output.len().min(7);
            self.0.read(&mut output[..limit])
        }
    }
    let tail = diagnostic_tail(SevenBytes(sample), Some(&record)).unwrap();
    assert!(tail.contains("Starting model"));
    assert_eq!(
        seen.into_inner().unwrap(),
        [DecodeProgress { completed: 1, total: 4 }, DecodeProgress { completed: 4, total: 4 }],
    );
}
