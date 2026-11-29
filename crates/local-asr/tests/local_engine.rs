use local_asr::CrispAsr;
use std::{env, fs, path::PathBuf};

fn setting(name: &str) -> PathBuf {
    env::var_os(name)
        .unwrap_or_else(|| panic!("{name} must explicitly point to a local test artifact"))
        .into()
}

/// Run only with a local CrispASR CLI, selected GGUF, and the public CrispASR samples/jfk.wav fixture.
#[test]
#[ignore = "requires explicit local engine, GGUF, and public JFK fixture paths"]
fn recognizes_public_speech_from_wav_and_pcm_and_preserves_input() {
    let fixture = setting("UTTERLANE_TEST_JFK_WAV");
    let original = fs::read(&fixture).unwrap();
    let mut engine = CrispAsr::new(
        setting("UTTERLANE_TEST_CRISPASR"),
        setting("UTTERLANE_TEST_GGUF"),
    )
    .unwrap();
    // Optional, explicit hint for this known-English fixture; unset exercises the caller's normal automatic-language default.
    if let Ok(language) = env::var("UTTERLANE_TEST_LANGUAGE") {
        engine = engine.with_language(&language).unwrap();
    }
    let text = engine.transcribe_wav(&fixture).unwrap();
    let words = text.to_lowercase();
    assert!(
        words.contains("fellow americans") && words.contains("your country"),
        "{text}"
    );

    // This is an independent decoder for the single known 16-kHz mono PCM16 test fixture.
    let start = original.windows(4).position(|w| w == b"data").unwrap();
    let bytes = u32::from_le_bytes(original[start + 4..start + 8].try_into().unwrap()) as usize;
    let samples: Vec<_> = original[start + 8..start + 8 + bytes]
        .chunks_exact(2)
        .map(|s| i16::from_le_bytes([s[0], s[1]]))
        .collect();
    let from_pcm = engine.transcribe_pcm16(&samples, 16_000, 1).unwrap();
    assert_eq!(from_pcm, text);
    assert_eq!(fs::read(fixture).unwrap(), original);
}

#[test]
#[ignore = "requires explicit local engine, speech GGUF, and public JFK fixture paths"]
fn speaker_absence_and_wrong_model_leave_recognized_speech_and_audio_intact() {
    let fixture = setting("UTTERLANE_TEST_JFK_WAV");
    let speech_model = setting("UTTERLANE_TEST_GGUF");
    let original = fs::read(&fixture).unwrap();
    let engine = CrispAsr::new(setting("UTTERLANE_TEST_CRISPASR"), &speech_model)
        .unwrap()
        .with_language("en")
        .unwrap();
    let plain = engine.transcribe_wav(&fixture).unwrap();
    assert!(plain.to_lowercase().contains("fellow americans"));
    let missing = fixture.with_file_name("absent-sortformer-for-test.gguf");
    assert!(!missing.exists());
    for invalid in [missing.as_path(), speech_model.as_path()] {
        assert!(engine.label_wav(&fixture, invalid, &plain).is_err());
    }
    assert!(plain.to_lowercase().contains("your country"));
    assert_eq!(fs::read(&fixture).unwrap(), original);
}

#[test]
#[ignore = "requires explicit local engine, speech and speaker GGUFs, and public multispeaker fixture"]
fn recognizes_multiple_recording_local_speakers_on_the_public_conversation() {
    let fixture = setting("UTTERLANE_TEST_MULTISPEAKER_WAV");
    let engine = CrispAsr::new(
        setting("UTTERLANE_TEST_CRISPASR"),
        setting("UTTERLANE_TEST_GGUF"),
    )
    .unwrap()
    .with_language("en")
    .unwrap();
    let plain = engine.transcribe_wav(&fixture).unwrap();
    let segments = engine
        .label_wav(&fixture, setting("UTTERLANE_TEST_SPEAKER_GGUF"), &plain)
        .unwrap();
    let speakers: std::collections::BTreeSet<_> =
        segments.iter().filter_map(|s| s.speaker).collect();
    assert!(speakers.len() >= 2, "{segments:?}");
    assert!(segments.iter().all(|s| s.start_ms < s.end_ms));
}
