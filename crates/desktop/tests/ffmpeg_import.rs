use std::{env, fs, path::PathBuf, process::Command};
use utterlane_desktop::{
    transcription::{EngineSelection, JobStore, discover},
    vocabulary::Vocabulary,
};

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

/// Run with the packaged codec worker beside this test executable and explicitly selected local test tools. AMR is stream-copied into a 3GP fixture: the test never needs an AMR encoder.
#[test]
#[ignore = "requires packaged FFmpeg worker, local CrispASR model and public JFK AMR"]
fn import_phone_video_by_reference_and_deliver_its_words() {
    let source = tempfile::tempdir().unwrap();
    let app = tempfile::tempdir().unwrap();
    let path = source.path().join("Phone recording.3GP");
    let status = Command::new(env::var_os("UTTERLANE_TEST_FFMPEG").unwrap())
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=size=32x32:rate=1",
        ])
        .arg("-i")
        .arg(env::var_os("UTTERLANE_TEST_JFK_AMR").unwrap())
        .args([
            "-map",
            "0:v:0",
            "-map",
            "1:a:0",
            "-c:v",
            "mpeg4",
            "-c:a",
            "copy",
            "-shortest",
            "-f",
            "3gp",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let original = fs::read(&path).unwrap();
    let video_only = source.path().join("no speech.3gp");
    assert!(
        Command::new(env::var_os("UTTERLANE_TEST_FFMPEG").unwrap())
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&path)
            .args(["-map", "0:v:0", "-c", "copy", "-f", "3gp"])
            .arg(&video_only)
            .status()
            .unwrap()
            .success()
    );

    let discovered = discover(source.path()).unwrap();
    assert_eq!(
        discovered.files,
        [path.clone()],
        "skipped: {:?}",
        discovered.skipped
    );
    assert_eq!(discovered.skipped.len(), 1);
    assert_eq!(discovered.skipped[0].0, video_only);
    let engine = EngineSelection {
        executable: PathBuf::from(env::var_os("UTTERLANE_TEST_CRISPASR").unwrap()),
        model: PathBuf::from(env::var_os("UTTERLANE_TEST_GGUF").unwrap()),
        language: Some("en".into()),
    };
    let store = JobStore::open(app.path()).unwrap();
    let job = store.enqueue_file(&path, &engine).unwrap();
    let result = store.run(&job.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert!(
        result.raw.to_lowercase().contains("fellow americans"),
        "{}",
        result.raw
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(
        store.import_reference(&job.id).unwrap().unwrap().path(),
        path
    );
    let mut directories = vec![app.path().to_owned()];
    while let Some(dir) = directories.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                directories.push(entry.path());
            } else {
                let p = entry.path();
                assert!(
                    !p.extension().is_some_and(|ext| ["wav", "m4a", "3gp", "pcm"]
                        .iter()
                        .any(|x| ext.eq_ignore_ascii_case(x))),
                    "Import created an owned audio file: {p:?}"
                );
            }
        }
    }
}
