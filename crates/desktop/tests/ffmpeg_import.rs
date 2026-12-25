use std::{env, process::Command};

#[test]
fn export_rejects_3gp_before_writing_even_when_pcm_is_available() {
    use utterlane_desktop::recording::{InputFormat, PcmSink};
    let app = tempfile::tempdir().unwrap();
    let mut sink = PcmSink::new(app.path(), "voice").unwrap();
    sink.accept(
        InputFormat {
            sample_rate: 16000,
            channels: 1,
        },
        &[100; 320],
    )
    .unwrap();
    sink.finish().unwrap();
    let destination = app.path().join("voice.3Gp");
    let output = Command::new(env!("CARGO_BIN_EXE_utterlane-desktop"))
        .arg("--data-dir")
        .arg(app.path())
        .args(["export", "voice"])
        .arg(&destination)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "WAV bytes must not be published as 3GP"
    );
    assert!(!destination.exists());
}
