use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use utterlane_audio_input::InputFormat;
use utterlane_desktop::recording::{self, Evidence, PcmSink};

const FORMAT: InputFormat = InputFormat {
    sample_rate: 44_100,
    channels: 2,
};
const PCM: &[u8] = &[0, 128, 52, 18, 255, 255, 255, 127, 1, 0, 0, 0];

fn write_take(root: &Path, id: &str) -> PcmSink {
    let mut sink = PcmSink::new(root, id).unwrap();
    sink.accept(FORMAT, &[-32768, 0x1234, -1, 32767]).unwrap();
    sink.commit_segment(0, 2, "Première ligne.").unwrap();
    sink.accept(FORMAT, &[1, 0]).unwrap();
    sink
}

fn assert_replay(root: &Path, id: &str, destination: &Path) {
    let mut segments = Vec::new();
    recording::visit_segments(root, id, |start, end, text| {
        segments.push((start, end, text.to_owned()));
        Ok(())
    })
    .unwrap();
    assert_eq!(segments, [(0, 2, "Première ligne.".to_owned())]);
    recording::export_wav(root, id, destination).unwrap();
    let wav = fs::read(destination).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[22..24], &2u16.to_le_bytes());
    assert_eq!(&wav[24..28], &44_100u32.to_le_bytes());
    assert_eq!(&wav[44..], PCM);
}

#[test]
fn normal_stop_and_no_clobber_export() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sink = write_take(root, "stopped");
    assert_eq!(
        recording::inspect(root, "stopped").unwrap().evidence,
        Evidence::Busy
    );
    assert!(recording::discard(root, "stopped").is_err());
    let take = sink.finish().unwrap();
    assert_eq!(
        (take.id.as_str(), take.evidence),
        ("stopped", Evidence::Completed)
    );
    assert_eq!(take.summary.unwrap().frames, 3);
    assert_replay(root, "stopped", &root.join("fresh.wav"));
    let dest = root.join("original.wav");
    fs::write(&dest, b"user file").unwrap();
    assert_eq!(
        recording::export_wav(root, "stopped", &dest)
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(dest).unwrap(), b"user file");
    recording::discard(root, "stopped").unwrap();
    assert!(recording::discover(root).unwrap().is_empty());
}

#[test]
fn invalid_or_changed_format_is_not_reported_as_saved() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut sink = PcmSink::new(root, "input-error").unwrap();
    sink.accept(FORMAT, &[1, 2]).unwrap();
    assert!(
        sink.accept(
            InputFormat {
                channels: 1,
                ..FORMAT
            },
            &[3]
        )
        .is_err()
    );
    assert!(sink.accept(FORMAT, &[4, 5]).is_err());
    assert!(sink.finish().is_err());
    let take = recording::inspect(root, "input-error").unwrap();
    assert_eq!(take.evidence, Evidence::Interrupted);
    assert_eq!(take.summary.unwrap().frames, 1);
}

#[test]
fn classify_empty_damaged_torn_and_clean_sessions_independently() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    drop(
        capture_store::Store::open(root)
            .unwrap()
            .start(
                "empty",
                capture_store::PcmFormat {
                    sample_rate: 16_000,
                    channels: 1,
                },
            )
            .unwrap(),
    );
    fs::write(root.join("capture-broken.ulc"), b"bad").unwrap();
    write_take(root, "clean").finish().unwrap();
    drop(write_take(root, "torn"));
    fs::OpenOptions::new()
        .append(true)
        .open(root.join("capture-torn.ulc"))
        .unwrap()
        .write_all(&[1, 0])
        .unwrap();
    let takes = recording::discover(root).unwrap();
    assert_eq!(
        takes
            .iter()
            .map(|t| (t.id.as_str(), t.evidence))
            .collect::<Vec<_>>(),
        [
            ("broken", Evidence::Damaged),
            ("clean", Evidence::Completed),
            ("empty", Evidence::Empty),
            ("torn", Evidence::Interrupted)
        ]
    );
    assert!(!takes[0].can_export() && takes[0].can_discard());
    assert!(takes[3].can_export());
    assert_eq!(
        takes[3].summary.unwrap().tail,
        capture_store::Tail::Short(2)
    );
    assert_replay(root, "torn", &root.join("torn.wav"));
    for id in ["empty", "broken"] {
        let dest = root.join(format!("{id}.wav"));
        assert!(recording::export_wav(root, id, &dest).is_err());
        assert!(!dest.exists());
    }
}

#[test]
#[ignore = "launched only by the forced-exit test"]
fn process_fixture() {
    let root = PathBuf::from(std::env::var_os("UTTERLANE_HOST_FIXTURE").unwrap());
    if std::env::var("UTTERLANE_HOST_ROLE").unwrap() == "writer" {
        let sink = write_take(&root, "crash");
        fs::write(root.join("acknowledged"), b"synced").unwrap();
        std::thread::sleep(Duration::from_secs(20));
        drop(sink);
    } else {
        let found = recording::discover(&root).unwrap();
        assert_eq!(found.len(), 1);
        let take = &found[0];
        assert_eq!(
            (take.id.as_str(), take.evidence),
            ("crash", Evidence::Interrupted)
        );
        assert_eq!(take.summary.unwrap().frames, 3);
        assert_replay(
            &root,
            "crash",
            &root.join(format!("restart-{}.wav", std::process::id())),
        );
    }
}

struct FixtureChild(Child);
impl FixtureChild {
    fn new(root: &Path, role: &str) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "process_fixture", "--ignored"])
                .env("UTTERLANE_HOST_FIXTURE", root)
                .env("UTTERLANE_HOST_ROLE", role)
                .spawn()
                .unwrap(),
        )
    }
}
impl Drop for FixtureChild {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        self.0.wait().unwrap();
    }
}

#[test]
fn host_restart_after_forced_exit_preserves_audio_and_committed_text_twice() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = FixtureChild::new(dir.path(), "writer");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.path().join("acknowledged").exists() {
        assert!(writer.0.try_wait().unwrap().is_none() && Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    writer.0.kill().unwrap();
    assert!(!writer.0.wait().unwrap().success());
    for _ in 0..2 {
        let mut reader = FixtureChild::new(dir.path(), "reader");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = reader.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
