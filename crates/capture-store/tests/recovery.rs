mod common;
use capture_store::{PcmFormat, Record, Recovered, State, Store, Tail};
use common::Sandbox;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const STEREO: PcmFormat = PcmFormat {
    sample_rate: 16_000,
    channels: 2,
};

#[test]
fn ordinary_capture_passes_thirty_seconds_and_first_part_rotation() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    let format = PcmFormat { sample_rate: 48_000, channels: 2 };
    let mut capture = store.start("long", format).unwrap();
    let mut block = vec![0i16; 48_000];
    for half_second in 0..150 {
        block.fill(half_second);
        assert_eq!(capture.append_pcm(&block).unwrap(), (half_second as u64 + 1) * 24_000);
    }
    capture.finish().unwrap();
    let mut saved = store.recover("long").unwrap();
    assert_eq!((saved.summary().frames, saved.summary().state), (3_600_000, State::Completed));
    let mut blocks = 0i16;
    saved.visit(|record| {
        if let Record::Pcm(bytes) = record {
            assert_eq!(bytes.len(), 96_000);
            assert!(bytes.chunks_exact(2).all(|pcm| pcm == blocks.to_le_bytes()));
            blocks += 1;
        }
        Ok(())
    }).unwrap();
    assert_eq!(blocks, 150);
}

#[test]
fn new_store_opens_in_existing_private_directory() {
    let root = Sandbox::new();
    Store::open(root.0.as_path()).unwrap();
}

#[test]
fn wav_parts_keep_the_audio_out_of_the_index_and_recover_a_damaged_last_part() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    let format = PcmFormat {
        sample_rate: 10,
        channels: 2,
    };
    let mut capture = store.start("parts", format).unwrap();
    let first: Vec<i16> = (0..1200).map(|n| n - 500).collect();
    capture.append_pcm(&first).unwrap();
    capture.commit_segment(0, 600, "first minute").unwrap();
    capture.append_pcm(&[-7, 8, 9, -10]).unwrap();
    drop(capture); // No Stop: both acknowledged blocks must already be durable.
    let dir = root.0.join("capture-parts.parts");
    let first_path = dir.join("part-0.wav");
    let last_path = dir.join("part-1.wav");
    let first_wav = fs::read(&first_path).expect("first minute is a regular WAV part");
    let pcm: Vec<u8> = first.iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(&first_wav[..4], b"RIFF");
    assert_eq!(&first_wav[40..44], &2400u32.to_le_bytes());
    assert_eq!(&first_wav[44..], &pcm);
    assert_eq!(
        &fs::read(&last_path).unwrap()[44..],
        &[249, 255, 8, 0, 9, 0, 246, 255]
    );
    assert!(
        fs::metadata(root.0.join("capture-parts.ulc"))
            .unwrap()
            .len()
            < pcm.len() as u64
    );
    // Recovery uses the committed clock even if an interrupted header update advertised zero frames.
    let mut damaged_header = first_wav;
    damaged_header[40..44].fill(0);
    fs::write(first_path, damaged_header).unwrap();
    assert_eq!(store.recover("parts").unwrap().summary().frames, 602);
    OpenOptions::new()
        .write(true)
        .open(last_path)
        .unwrap()
        .set_len(49)
        .unwrap();
    let mut recovered = store.recover("parts").unwrap();
    let summary = recovered.summary();
    assert_eq!(
        (summary.frames, summary.segments, summary.state),
        (600, 1, State::Interrupted)
    );
    assert!(matches!(summary.tail, Tail::Damaged(_)));
    let mut wav = Vec::new();
    recovered.write_wav(&mut wav).unwrap();
    assert_eq!(&wav[44..], &pcm);
    drop(recovered);
    store.discard("parts").unwrap();
    assert!(!dir.exists());
}

#[test]
fn committed_text_survives_a_missing_pcm_payload_but_not_an_invalid_index_record() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    drop(capture(&store));
    let part = root.0.join("capture-meeting-1.parts/part-0.wav");
    let index = root.0.join("capture-meeting-1.ulc");
    OpenOptions::new().write(true).open(part).unwrap().set_len(44).unwrap();
    let recovered = store.recover("meeting-1").unwrap();
    assert_eq!((recovered.summary().frames, recovered.summary().segments), (0, 0));
    assert!(matches!(recovered.summary().tail, Tail::Damaged(_)));
    drop(recovered);
    let read = || {
        let mut words = Vec::new();
        store.visit_committed_text("meeting-1", |start, end, value| {
            words.push((start, end, value.to_owned()));
            Ok(())
        }).unwrap();
        words
    };
    assert_eq!(read(), [(0, 2, "café\n一".to_owned()), (2, 3, "last".to_owned())]);

    // Break the second PCM checkpoint's kind byte in the index, rather than its WAV payload.
    let mut bytes = fs::read(&index).unwrap();
    let second_checkpoint = 18 + (5 + 12 + 4) + (5 + 16 + "café\n一".len() + 4);
    assert_eq!(bytes[second_checkpoint], 1);
    bytes[second_checkpoint] = 0xff;
    fs::write(&index, bytes).unwrap();
    assert_eq!(read(), [(0, 2, "café\n一".to_owned())]);
}

#[test]
fn original_v1_inline_pcm_and_explicit_stop_still_open_without_conversion() {
    let root = Sandbox::new();
    let path = root.0.join("capture-legacy.ulc");
    // Independent fixture: recording at 8 kHz, mono, with one signed sample followed by Stop.
    fn crc(bytes: &[u8]) -> [u8; 4] {
        let mut value = u32::MAX;
        for &b in bytes {
            value ^= u32::from(b);
            for _ in 0..8 {
                value = (value >> 1) ^ if value & 1 != 0 { 0xedb88320 } else { 0 };
            }
        }
        (!value).to_le_bytes()
    }
    let mut bytes = Vec::new();
    for block in [
        &b"ULCS16L1\x40\x1f\0\0\x01\0"[..],
        &[1, 2, 0, 0, 0, 255, 255],
        &[3, 0, 0, 0, 0],
    ] {
        bytes.extend_from_slice(block);
        bytes.extend_from_slice(&crc(block));
    }
    fs::write(&path, &bytes).unwrap();
    let store = Store::open(&root.0).unwrap();
    let mut old = store.recover("legacy").unwrap();
    assert_eq!(
        (old.summary().frames, old.summary().state),
        (1, State::Completed)
    );
    let mut wav = Vec::new();
    old.write_wav(&mut wav).unwrap();
    assert_eq!(&wav[44..], &[255, 255]);
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(!root.0.join("capture-legacy.parts").exists());
}

#[test]
fn unknown_entry_preserves_verified_export_but_blocks_discard() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    capture(&store).finish().unwrap();
    let dir = root.0.join("capture-meeting-1.parts");
    let unknown = dir.join(".DS_Store");
    fs::write(&unknown, b"not a capture part").unwrap();

    assert_content(&mut store.recover("meeting-1").unwrap());
    assert!(store.discard("meeting-1").is_err());
    assert_eq!(fs::read(unknown).unwrap(), b"not a capture part");
    assert!(dir.join("part-0.wav").is_file());
    assert!(root.0.join("capture-meeting-1.ulc").is_file());
    assert_content(&mut store.recover("meeting-1").unwrap());
}

#[test]
fn extra_numbered_part_does_not_inherit_the_stop_or_enter_the_export() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    capture(&store).finish().unwrap();
    let dir = root.0.join("capture-meeting-1.parts");
    fs::copy(dir.join("part-0.wav"), dir.join("part-9.wav")).unwrap();
    let mut recovered = store.recover("meeting-1").unwrap();
    assert_eq!(recovered.summary().state, State::Interrupted);
    assert!(matches!(recovered.summary().tail, Tail::Damaged(_)));
    assert_content(&mut recovered);
}

#[test]
fn extra_audio_after_an_otherwise_clean_stop_is_not_a_complete_recording() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    capture(&store).finish().unwrap();
    let part = root.0.join("capture-meeting-1.parts/part-0.wav");
    OpenOptions::new()
        .append(true)
        .open(part)
        .unwrap()
        .write_all(&[55; 4])
        .unwrap();
    let mut recovered = store.recover("meeting-1").unwrap();
    assert!(matches!(recovered.summary().tail, Tail::Damaged(_)));
    assert_ne!(recovered.summary().state, State::Completed);
    assert_content(&mut recovered);
}

fn capture(store: &Store) -> capture_store::Recorder {
    let mut recorder = store.start("meeting-1", STEREO).unwrap();
    assert_eq!(recorder.append_pcm(&[1, -2, 256, -32768]).unwrap(), 2);
    recorder.commit_segment(0, 2, "café\n一").unwrap();
    assert_eq!(recorder.append_pcm(&[32767, 0]).unwrap(), 3);
    recorder.commit_segment(2, 3, "last").unwrap();
    recorder
}

fn assert_content(session: &mut Recovered) {
    let summary = session.summary();
    assert_eq!(
        (summary.format, summary.frames, summary.segments),
        (STEREO, 3, 2)
    );
    let mut audio = Vec::new();
    let mut segments = Vec::new();
    session
        .visit(|record| {
            match record {
                Record::Pcm(bytes) => audio.extend_from_slice(bytes),
                Record::Segment {
                    start_frame,
                    end_frame,
                    text,
                } => segments.push((start_frame, end_frame, text.to_owned())),
            }
            Ok(())
        })
        .unwrap();
    let pcm = [1, 0, 254, 255, 0, 1, 0, 128, 255, 127, 0, 0];
    assert_eq!(audio, pcm);
    assert_eq!(
        segments,
        [(0, 2, "café\n一".to_owned()), (2, 3, "last".to_owned())]
    );
    let mut wav = Vec::new();
    session.write_wav(&mut wav).unwrap();
    assert_eq!(wav[..44], *b"RIFF\x30\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\x3e\0\0\0\xfa\0\0\x04\0\x10\0data\x0c\0\0\0");
    assert_eq!(wav[44..], pcm);
}

#[test]
fn graceful_stop_is_persistent_and_deletion_requires_exclusive_discard() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    capture(&store).finish().unwrap();
    assert_eq!(store.discover().unwrap(), ["meeting-1"]);
    assert!(store.start("meeting-1", STEREO).is_err());
    let mut session = store.recover("meeting-1").unwrap();
    assert_eq!(
        (session.summary().state, session.summary().tail),
        (State::Completed, Tail::Clean)
    );
    assert_content(&mut session);
    assert_eq!(
        store.discard("meeting-1").unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(session);
    store.discard("meeting-1").unwrap();
    assert!(store.discover().unwrap().is_empty());
}

// The parent launches only this exact fixture in its own integration-test executable. The time limit also bounds its lifetime if the parent itself exits unexpectedly.
#[test]
#[ignore = "launched by restart_after_kill with a private test directory"]
fn child_fixture() {
    let root = PathBuf::from(std::env::var_os("UTTERLANE_TEST_RECORDER_ROOT").unwrap());
    let store = Store::open(&root).unwrap();
    match std::env::var("UTTERLANE_TEST_ROLE").unwrap().as_str() {
        "record-hour" => {
            let fmt = PcmFormat {
                sample_rate: 16_000,
                channels: 1,
            };
            let mut recorder = store.start("long-lecture", fmt).unwrap();
            let mut second = vec![0_i16; 16_000];
            let mut sync_times = Vec::with_capacity(3600);
            for index in 0..3600 {
                second.fill(index);
                let start = Instant::now();
                recorder.append_pcm(&second).unwrap();
                sync_times.push(start.elapsed());
            }
            recorder.commit_segment(0, 16_000, "first second").unwrap();
            sync_times.sort_unstable();
            let metrics = format!(
                "3600 one-second PCM commits: median {:?}, p95 {:?}",
                sync_times[1799], sync_times[3419]
            );
            // Publish the timing receipt only when complete; the parent kills us as soon as it sees the name.
            fs::write(root.join("timings"), metrics).unwrap();
            fs::rename(root.join("timings"), root.join("ready")).unwrap();
            std::thread::sleep(Duration::from_secs(30));
            drop(recorder);
        }
        "record" => {
            let recorder = capture(&store);
            fs::write(root.join("ready"), b"all four commits returned").unwrap();
            std::thread::sleep(Duration::from_secs(20));
            drop(recorder);
        }
        "recover" => {
            assert_eq!(store.discover().unwrap(), ["meeting-1"]);
            let mut recovered = store.recover("meeting-1").unwrap();
            assert_eq!(
                (recovered.summary().state, recovered.summary().tail),
                (State::Interrupted, Tail::Clean)
            );
            assert_content(&mut recovered);
        }
        "recover-mid-export" => {
            struct PauseAfterFirstPcm<'a> {
                file: fs::File,
                root: &'a std::path::Path,
            }
            impl Write for PauseAfterFirstPcm<'_> {
                fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                    self.file.write_all(data)?;
                    if data.len() == 8 {
                        assert_eq!(data, [1, 0, 254, 255, 0, 1, 0, 128]);
                        self.file.sync_all()?;
                        fs::write(self.root.join("export-ready"), b"header and first block")?;
                        loop {
                            std::thread::park();
                        }
                    }
                    Ok(data.len())
                }

                fn flush(&mut self) -> io::Result<()> {
                    self.file.flush()
                }
            }
            let mut reader = store.recover("meeting-1").unwrap();
            let mut staged = PauseAfterFirstPcm { file: fs::File::create(root.join("staged.wav")).unwrap(), root: &root };
            reader.write_wav(&mut staged).unwrap();
            panic!("export completed without hitting the kill boundary");
        }
        _ => panic!("unknown fixture role"),
    }
}

struct OwnedChild(Child);
impl OwnedChild {
    fn start(root: &std::path::Path, role: &str) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child_fixture", "--ignored"])
                .env("UTTERLANE_TEST_RECORDER_ROOT", root)
                .env("UTTERLANE_TEST_ROLE", role)
                .spawn()
                .unwrap(),
        )
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        self.0.wait().unwrap();
    }
}

#[test]
fn restart_after_kill_retains_exact_committed_input_and_text() {
    let root = Sandbox::new();
    let mut child = OwnedChild::start(&root.0, "record");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.0.join("ready").exists() {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "recorder exited before acknowledgment"
        );
        assert!(Instant::now() < deadline, "no acknowledgment");
        std::thread::sleep(Duration::from_millis(10));
    }
    {
        let competitor = Store::open(&root.0).unwrap();
        assert!(competitor.start("meeting-1", STEREO).is_err());
        assert_eq!(
            competitor.recover("meeting-1").err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            competitor.discard("meeting-1").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());

    let journal = root.0.join("capture-meeting-1.ulc");
    let committed = fs::read(&journal).unwrap();
    let mut exporting = OwnedChild::start(&root.0, "recover-mid-export");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.0.join("export-ready").exists() {
        assert!(exporting.0.try_wait().unwrap().is_none(), "reader exited before writing the first block");
        assert!(Instant::now() < deadline, "reader never wrote the first block");
        std::thread::sleep(Duration::from_millis(10));
    }
    exporting.0.kill().unwrap();
    assert!(!exporting.0.wait().unwrap().success());
    assert_eq!(fs::read(journal).unwrap(), committed);
    let staged = fs::read(root.0.join("staged.wav")).unwrap();
    assert_eq!(&staged[44..], &[1, 0, 254, 255, 0, 1, 0, 128]);

    // Two independent app restarts: neither reader inherits the writer's or the previous reader's memory.
    for _ in 0..2 {
        let mut restarted = OwnedChild::start(&root.0, "recover");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = restarted.0.try_wait().unwrap() {
                assert!(status.success(), "fresh reader failed: {status}");
                break;
            }
            assert!(Instant::now() < deadline, "fresh reader stalled");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Accelerated duration, not a real-time microphone or power-cut test. The
/// writer is killed without ever emitting Stop or a finalized container.
#[test]
#[ignore = "writes 115 MB; run explicitly for the long-recording recovery milestone"]
fn recover_every_sample_of_one_hour_after_process_death() {
    let root = Sandbox::new();
    let mut child = OwnedChild::start(&root.0, "record-hour");
    let deadline = Instant::now() + Duration::from_secs(180);
    while !root.0.join("ready").exists() {
        assert!(child.0.try_wait().unwrap().is_none(), "writer exited early");
        assert!(
            Instant::now() < deadline,
            "writer did not acknowledge the hour"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    let store = Store::open(&root.0).unwrap();
    let start = Instant::now();
    let mut take = store.recover("long-lecture").unwrap();
    println!(
        "{}; validated {} journal bytes on reopen in {:?}",
        fs::read_to_string(root.0.join("ready")).unwrap(),
        fs::metadata(root.0.join("capture-long-lecture.ulc"))
            .unwrap()
            .len(),
        start.elapsed()
    );
    assert_eq!(take.summary().state, State::Interrupted);
    assert_eq!(take.summary().frames, 57_600_000);
    let mut frames = 0_u64;
    let mut segments = 0;
    take.visit(|record| {
        match record {
            Record::Pcm(bytes) => {
                for pair in bytes.chunks_exact(2) {
                    assert_eq!(
                        i16::from_le_bytes([pair[0], pair[1]]),
                        (frames / 16_000) as i16
                    );
                    frames += 1;
                }
            }
            Record::Segment {
                text,
                start_frame,
                end_frame,
            } => {
                assert_eq!((text, start_frame, end_frame), ("first second", 0, 16_000));
                segments += 1;
            }
        }
        Ok(())
    })
    .unwrap();
    assert_eq!((frames, segments), (57_600_000, 1));
}

#[test]
fn every_short_final_record_preserves_prefix_and_leaves_bytes_untouched() {
    for kind in ["pcm", "segment", "stop"] {
        let root = Sandbox::new();
        let store = Store::open(&root.0).unwrap();
        let mut recorder = capture(&store);
        let path = root.0.join("capture-meeting-1.ulc");
        let prefix = path.metadata().unwrap().len() as usize;
        match kind {
            "pcm" => {
                recorder.append_pcm(&[44, 55, 66, 77]).unwrap();
                drop(recorder);
            }
            "segment" => {
                recorder.commit_segment(1, 3, "短い").unwrap();
                drop(recorder);
            }
            "stop" => recorder.finish().unwrap(),
            _ => unreachable!(),
        }
        let entire = fs::read(&path).unwrap();
        for cut in 1..entire.len() - prefix {
            let torn = &entire[..prefix + cut];
            fs::write(&path, torn).unwrap();
            for _ in 0..2 {
                let mut recovered = store.recover("meeting-1").unwrap();
                assert_eq!(recovered.summary().tail, Tail::Short(cut as u64));
                assert_eq!(recovered.summary().state, State::Interrupted);
                assert_content(&mut recovered);
            }
            assert_eq!(fs::read(&path).unwrap(), torn);
        }
    }
}

#[test]
fn invalid_input_does_not_poison_capture_or_create_invalid_sessions() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    for id in ["../escape", "a/b", "", "song:stream", "CASE"] {
        assert_eq!(
            store.start(id, STEREO).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    for format in [
        PcmFormat {
            sample_rate: 0,
            ..STEREO
        },
        PcmFormat {
            channels: 0,
            ..STEREO
        },
        PcmFormat {
            sample_rate: u32::MAX,
            ..STEREO
        },
    ] {
        assert_eq!(
            store.start("valid", format).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    let mut recorder = store.start("valid", STEREO).unwrap();
    assert!(recorder.append_pcm(&[]).is_err());
    assert!(recorder.append_pcm(&[42]).is_err());
    recorder.append_pcm(&[-1, 1]).unwrap();
    for (start, end, text) in [(0, 2, "future"), (1, 1, "empty range"), (0, 1, "")] {
        assert!(recorder.commit_segment(start, end, text).is_err());
    }
    recorder.finish().unwrap();
    let summary = store.recover("valid").unwrap().summary();
    assert_eq!(
        (summary.frames, summary.segments, summary.state),
        (1, 0, State::Completed)
    );
}

#[test]
fn full_length_damaged_record_is_reported_never_exported_as_valid() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    let mut recorder = capture(&store);
    let path = root.0.join("capture-meeting-1.ulc");
    let prefix = path.metadata().unwrap().len();
    recorder.append_pcm(&[72, 73]).unwrap();
    drop(recorder);
    let mut data = fs::read(&path).unwrap();
    *data.last_mut().unwrap() ^= 1;
    fs::write(&path, &data).unwrap();
    let mut recovered = store.recover("meeting-1").unwrap();
    assert_eq!(
        recovered.summary().tail,
        Tail::Damaged(data.len() as u64 - prefix)
    );
    assert_content(&mut recovered);
}

#[test]
fn incomplete_initialization_is_discoverable_without_masking_other_sessions() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    capture(&store).finish().unwrap();
    let mut bad = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(root.0.join("capture-partial.ulc"))
        .unwrap();
    bad.write_all(b"UT").unwrap();
    drop(bad);
    assert_eq!(store.discover().unwrap(), ["meeting-1", "partial"]);
    assert!(store.recover("partial").is_err());
    assert_content(&mut store.recover("meeting-1").unwrap());
    assert!(root.0.join("capture-partial.ulc").exists());
}

#[test]
fn recovery_can_read_a_store_with_a_read_only_namespace_file() {
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    capture(&store).finish().unwrap();
    let lock = root.0.join(".capture-store.lock");
    let original = lock.metadata().unwrap().permissions();
    let mut protected = original.clone();
    protected.set_readonly(true);
    fs::set_permissions(&lock, protected).unwrap();
    let result = store.recover("meeting-1");
    fs::set_permissions(&lock, original).unwrap();
    assert_content(&mut result.unwrap());
}

#[test]
fn failed_export_flush_is_reported_and_does_not_consume_recovered_audio() {
    struct FullDestination;
    impl Write for FullDestination {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::StorageFull.into())
        }
    }
    let root = Sandbox::new();
    let store = Store::open(&root.0).unwrap();
    capture(&store).finish().unwrap();
    let mut session = store.recover("meeting-1").unwrap();
    assert_eq!(
        session.write_wav(&mut FullDestination).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    assert_content(&mut session);
}
