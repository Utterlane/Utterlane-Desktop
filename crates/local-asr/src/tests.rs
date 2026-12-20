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
fn accepts_cohere_v2_probe_only_with_local_exact_checked_model_and_rejects_legacy_or_other_backends()
 {
    let cohere = "model:\n  backend: cohere_v2\n  status: cached/local\n  path: /chosen\n";
    assert_eq!(
        speech_backend(cohere, Path::new("/chosen")).unwrap(),
        "cohere_v2"
    );
    let crlf =
        "model:\r\n  backend:   cohere_v2\r\n  status:    cached/local\r\n  path:      /chosen\r\n";
    assert_eq!(
        speech_backend(crlf, Path::new("/chosen")).unwrap(),
        "cohere_v2"
    );
    assert!(speech_backend(cohere, Path::new("/elsewhere")).is_err());
    for name in [
        "cohere",
        "cohere-transcribe",
        "cohere_v2_translate",
        "cohere-translate",
        "arbitrary",
        "confucius4-tts",
        "whisper",
        "auto",
    ] {
        let probe = format!("model:\n  backend: {name}\n  status: cached/local\n  path: /chosen\n");
        assert!(
            speech_backend(&probe, Path::new("/chosen")).is_err(),
            "{name}"
        );
    }
    for probe in [
        "model:\n  backend: cohere_v2\n  status: would download\n  path: /chosen\n",
        "model:\n  backend: cohere_v2\n  status: cached/local\n  path: /elsewhere\n",
        "model:\n  backend: cohere_v2\n  status: cached/local\n",
        "model:\n  backend: cohere_v2\n  status: cached/local\n  path: /chosen\ncompanion:\n  status: cached/local\n",
        "model:\n  status: cached/local\n  path: /chosen\n",
    ] {
        assert!(
            speech_backend(probe, Path::new("/chosen")).is_err(),
            "{probe:?}"
        );
    }
}

#[test]
fn cohere_architecture_is_speech_only_and_rejects_legacy_names() {
    assert!(supported_architecture(
        ModelKind::Speech,
        "cohere-transcribe-v2"
    ));
    assert!(supported_architecture(
        ModelKind::Speech,
        "  Cohere-Transcribe-V2 "
    ));
    assert!(!supported_architecture(
        ModelKind::Speaker,
        "cohere-transcribe-v2"
    ));
    for legacy in [
        "cohere",
        "cohere-transcribe",
        "cohere_v2",
        "cohere-translate-v2",
        "cohere-transcribe-2",
    ] {
        assert!(
            !supported_architecture(ModelKind::Speech, legacy),
            "{legacy}"
        );
        assert!(
            !supported_architecture(ModelKind::Speaker, legacy),
            "{legacy}"
        );
    }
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
fn existing_ram_recommendations_remain_available_and_unchanged() {
    let expected = [
        ("parakeet-ultra-q8_0", 1_155),
        ("parakeet-ultra-q4_k", 896),
        ("parakeet-ultra-f16", 1_709),
        ("parakeet-redux-q2_0", 719),
        ("parakeet-redux-q4_k", 896),
        ("parakeet-redux-q8_0", 1_155),
        ("parakeet-redux-f16", 1_709),
        ("r2t2-q4_k", 1_934),
        ("r2t2-q8_0", 2_903),
        ("r2t2-f16", 4_998),
        ("nemotron-3-diarization-q8_0", 126),
        ("nemotron-3-diarization-q3_k", 72),
        ("nemotron-3-diarization-iq4_xs", 81),
        ("nemotron-3-diarization-iq4_nl", 82),
        ("nemotron-3-diarization-q4_0", 82),
        ("nemotron-3-diarization-q4_k", 85),
        ("nemotron-3-diarization-q4_1", 88),
        ("nemotron-3-diarization-q5_0", 93),
        ("nemotron-3-diarization-q5_1", 100),
        ("nemotron-3-diarization-q5_k", 96),
        ("nemotron-3-diarization-q6_k", 108),
    ];
    for (id, ram) in expected {
        let model = MODEL_CATALOG
            .iter()
            .find(|model| model.id == id)
            .unwrap_or_else(|| panic!("missing catalog entry {id}"));
        assert_eq!(model.ram_mib, Some(ram), "{id}");
        assert_eq!(model.guidance, None, "{id}");
    }
}

#[test]
fn cohere_catalog_entries_match_pinned_publishers_in_family_order() {
    let families = [
        (
            "cohere-transcribe-2",
            "Cohere Transcribe 2",
            "cstr/cohere-transcribe-2.0-GGUF",
            "22225efed010d41d55c7b6e188111088fab07be4",
            [
                (
                    "q4_k",
                    "cohere-transcribe-2-q4_k.gguf",
                    1_251_917_792_u64,
                    "1d20179c4e6a1025b88be8b688e0fd3889064d81e78ba035c5dc9d1e1a722960",
                ),
                (
                    "q5_k",
                    "cohere-transcribe-2-q5_k.gguf",
                    1_517_371_360,
                    "f13ebce25f139a2cff7055b185a54238bc63f47f849ca41cedc5592a9761bb41",
                ),
                (
                    "q6_k",
                    "cohere-transcribe-2-q6_k.gguf",
                    1_799_415_776,
                    "ec82474c15aaa0b071b58fdb94fb989224fd4d44b1916dbcd0038b8d11a35fc9",
                ),
                (
                    "q8_0",
                    "cohere-transcribe-2-q8_0.gguf",
                    2_313_732_064,
                    "4f9e7fa9b5af1f4f993d6984f2218ffa38502a8578dc821f99aecefbea561820",
                ),
            ],
        ),
        (
            "cohere-transcribe-2-nano",
            "Cohere Transcribe 2 Nano",
            "cstr/cohere-transcribe-2.0-nano-GGUF",
            "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
            [
                (
                    "q4_k",
                    "cohere-transcribe-2-nano-q4_k.gguf",
                    283_641_920,
                    "8371a9b6f043166d2775094de78bf070f949959abb5739be247c5300b8deb3b6",
                ),
                (
                    "q5_k",
                    "cohere-transcribe-2-nano-q5_k.gguf",
                    338_856_000,
                    "3382370e11f8bc6bf69e98873af20fc8fdb04f30bdc57521640f740405f5acbe",
                ),
                (
                    "q6_k",
                    "cohere-transcribe-2-nano-q6_k.gguf",
                    397_520_960,
                    "77919e89a45e898e34c73c91a2cecf1d7376ff7aed42422776596a3b3753a968",
                ),
                (
                    "q8_0",
                    "cohere-transcribe-2-nano-q8_0.gguf",
                    504_498_240,
                    "190d17c4cc5eb57cea55d4b8dae41ec1c033c6f7e8a7bd1efcd526d0cc4e9037",
                ),
            ],
        ),
    ];
    let is_cohere =
        |family: &str| family == "cohere-transcribe-2" || family == "cohere-transcribe-2-nano";
    let positions: Vec<_> = MODEL_CATALOG
        .iter()
        .enumerate()
        .filter(|(_, model)| is_cohere(model.family))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        positions.len(),
        8,
        "both Cohere families must offer four quants"
    );
    assert!(
        positions.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "Cohere entries must be contiguous"
    );
    let r2t2_end = MODEL_CATALOG
        .iter()
        .rposition(|model| model.family == "r2t2")
        .expect("existing r2t2 speech entries");
    let speaker_start = MODEL_CATALOG
        .iter()
        .position(|model| model.kind == ModelKind::Speaker)
        .expect("existing speaker entries");
    assert_eq!(
        positions[0],
        r2t2_end + 1,
        "Cohere follows existing speech entries"
    );
    assert_eq!(
        positions[positions.len() - 1] + 1,
        speaker_start,
        "Cohere precedes speaker entries"
    );
    let ids: Vec<_> = MODEL_CATALOG
        .iter()
        .filter(|model| is_cohere(model.family))
        .map(|model| model.id)
        .collect();
    let mut expected_ids = Vec::new();
    for (family, family_name, repo_id, revision, quants) in families {
        for (quant, filename, bytes, sha256) in quants {
            let id = filename.strip_suffix(".gguf").unwrap();
            expected_ids.push(id);
            let model = MODEL_CATALOG
                .iter()
                .find(|model| model.id == id)
                .unwrap_or_else(|| panic!("missing Cohere catalog entry {id}"));
            assert_eq!(
                model.name,
                format!("{family_name} {}", quant.to_ascii_uppercase())
            );
            assert_eq!(model.family, family);
            assert_eq!(model.family_name, family_name);
            assert_eq!(model.quant, quant);
            assert_eq!(model.kind, ModelKind::Speech);
            assert_eq!(model.filename, filename);
            assert_eq!(model.repo_id, repo_id);
            assert_eq!(model.revision, revision);
            assert_eq!(
                model.url,
                format!("https://huggingface.co/{repo_id}/resolve/{revision}/{filename}")
            );
            assert_eq!(model.bytes, bytes);
            assert_eq!(model.sha256, sha256);
            assert_eq!(model.license, "Apache-2.0");
            assert!(!model.ram_measured);
            assert_eq!(
                model.ram_mib, None,
                "{id} must not invent a measured RAM figure"
            );
            let guidance = model
                .guidance
                .expect("each Cohere entry must carry one family guidance line");
            assert!(
                !guidance.contains("GB") && !guidance.to_ascii_lowercase().contains("roughly"),
                "{id} must not claim an unsupported numeric memory range"
            );
        }
    }
    assert_eq!(ids, expected_ids);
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
        assert!(!model.url.is_empty() && !model.license.is_empty());
        assert!(model.ram_mib.is_none_or(|mib| mib > 0));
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
        ram_mib: Some(1),
        ram_measured: false,
        guidance: None,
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
