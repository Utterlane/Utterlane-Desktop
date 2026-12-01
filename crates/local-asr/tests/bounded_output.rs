use local_asr::{AsrError, CrispAsr};
use std::{env, fs, path::Path, process::Command};

#[test]
fn noisy_native_child_is_drained_without_publishing_partial_live_captions() {
    let root = env::temp_dir().join(format!("utterlane-noisy-cli-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let exe = root.join(format!("fake-cli{}", env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/noisy_cli.rs");
    assert!(
        Command::new("rustc")
            .current_dir(&root)
            .args(["--edition=2024", "-C", "debuginfo=0"])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    let engine = |role: &str| {
        let model = root.join(format!("{role}.gguf"));
        fs::write(&model, b"GGUF").unwrap();
        CrispAsr::new(&exe, model).unwrap()
    };
    // Larger than a pipe: stdin cannot finish until both child output pipes have been drained.
    let pcm = vec![0i16; 128 * 1024];
    let unexpected_event = |_| panic!("an external CLI must not synthesize recognition events from its output");
    assert_eq!(
        engine("exact")
            .transcribe_pcm16_with_events(&pcm, 16_000, 1, &unexpected_event)
            .unwrap(),
        "x".repeat(8192)
    );
    for role in ["one-over", "noisy"] {
        assert!(
            matches!(
                engine(role).transcribe_pcm16(&pcm, 16_000, 1),
                Err(AsrError::InvalidOutput(_))
            ),
            "{role} published an oversized response or failed before consuming stdin"
        );
    }
    match engine("failed").transcribe_pcm16(&pcm, 16_000, 1) {
        Err(AsrError::Engine {
            status, diagnostic, ..
        }) => {
            assert_eq!(status.code(), Some(17));
            assert_eq!(diagnostic.len(), 16 * 1024);
            assert!(diagnostic.ends_with("diagnostic end"));
        }
        _ => {
            panic!("a noisy failing engine must retain its exit status and bounded diagnostic tail")
        }
    }
    // The public file entry point must still deliver everything a legitimate long recording produced.
    let wav = root.join("fixture.wav");
    fs::write(&wav, b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\0\0").unwrap();
    let text = engine("noisy").transcribe_wav_with_events(&wav, &unexpected_event).unwrap();
    assert_eq!(text, "x".repeat(1024 * 1024) + "transcript end");
    for file in fs::read_dir(&root).unwrap() {
        fs::remove_file(file.unwrap().path()).unwrap();
    }
    fs::remove_dir(root).unwrap();
}
