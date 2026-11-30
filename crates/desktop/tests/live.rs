use capture_store::{Record, Store};
use std::{
    env, fs, io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use utterlane_desktop::{
    live::{LivePhase, StoppedLiveCoverage},
    recording::{InputFormat, PcmSink},
    settings::Settings,
    transcription::{EngineSelection, JobStore},
    vocabulary::Vocabulary,
};

const FORMAT: InputFormat = InputFormat {
    sample_rate: 16_000,
    channels: 1,
};

fn await_state(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(80);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "live worker did not reach the requested state"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn disabled_and_failed_live_recognition_leave_every_pcm_frame_recoverable() {
    let dir = tempfile::tempdir().unwrap();
    let off = PcmSink::new(dir.path(), "off").unwrap();
    assert!(off.live_monitor().is_none());
    let config = EngineSelection {
        executable: dir.path().join("missing.exe"),
        model: dir.path().join("missing.gguf"),
        language: None,
        resources: Default::default(),
    };
    let mut sink = PcmSink::new_with_live(dir.path(), "unavailable", config).unwrap();
    let monitor = sink.live_monitor().unwrap();
    let pcm = vec![200i16; 8_000];
    sink.accept(FORMAT, &pcm).unwrap();
    await_state(|| {
        sink.poll_live();
        monitor.snapshot().phase == LivePhase::Failed
    });
    sink.accept(FORMAT, &pcm).unwrap();
    drop(sink); // No implicit Stop record on unexpected interruption.
    let status = monitor.snapshot();
    assert!(
        status
            .error
            .as_deref()
            .is_some_and(|message| message.contains("Locate selected file"))
    );
    assert!(status.latest.is_none());
    assert_eq!(
        (
            status.captured_frames,
            status.skipped_frames,
            status.pending_frames
        ),
        (16_000, 16_000, 0)
    );
    let mut recovered = Store::open(dir.path())
        .unwrap()
        .recover("unavailable")
        .unwrap();
    assert_eq!(recovered.summary().state, capture_store::State::Interrupted);
    assert_eq!(recovered.summary().segments, 0);
    let mut bytes = Vec::new();
    recovered
        .visit(|r| {
            if let Record::Pcm(b) = r {
                bytes.extend_from_slice(b);
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(bytes, 200i16.to_le_bytes().repeat(16_000));
}

#[test]
#[ignore = "requires explicitly selected local CrispASR CPU CLI, GGUF and public JFK fixture"]
fn actual_live_captions_commit_on_the_original_frame_clock_before_finish() -> io::Result<()> {
    let path = |k| PathBuf::from(env::var_os(k).unwrap());
    let config = EngineSelection {
        executable: path("UTTERLANE_TEST_CRISPASR"),
        model: path("UTTERLANE_TEST_GGUF"),
        language: None,
        resources: Default::default(),
    };
    #[cfg(windows)]
    let resident = env::var_os("UTTERLANE_TEST_RESIDENT_ASR").is_some();
    #[cfg(not(windows))]
    let resident = false;
    #[cfg(windows)]
    if resident {
        local_asr::resident::enable();
        assert!(local_asr::resident::available(), "run this fixture beside the packaged worker and engine");
    }
    let wav = fs::read(path("UTTERLANE_TEST_JFK_WAV"))?;
    let data = wav.windows(4).position(|b| b == b"data").unwrap();
    let n = u32::from_le_bytes(wav[data + 4..data + 8].try_into().unwrap()) as usize;
    let mut pcm: Vec<_> = wav[data + 8..data + 8 + n]
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    pcm.extend(std::iter::repeat_n(0, 16_000)); // A genuine quiet boundary, supplied to the same sink a microphone uses.
    pcm.extend_from_within(..); // Keep dictating a second utterance while the first is recognized.
    let dir = tempfile::tempdir()?;
    let mut sink = PcmSink::new_with_live(dir.path(), "speaker", config.clone())?;
    let monitor = sink.live_monitor().unwrap();
    let start = Instant::now();
    let mut fed = 0;
    let mut first_commit = None;
    let mut first_draft = None;
    for chunk in pcm.chunks(512) {
        fed += chunk.len();
        let due = Duration::from_secs_f64(fed as f64 / 16_000.0);
        thread::sleep(due.saturating_sub(start.elapsed()));
        sink.accept(FORMAT, chunk)?;
        let snapshot = monitor.snapshot();
        if first_commit.is_none() && snapshot.latest.is_some() {
            first_commit = Some(start.elapsed());
        }
        if first_draft.is_none() && snapshot.tentative.as_ref().is_some_and(|caption| {
            let text = caption.text.to_lowercase();
            text.contains("so") || text.contains("fellow")
        }) {
            first_draft = Some(start.elapsed());
        }
    }
    // Continue ordinary callbacks, rather than requesting a special test-only commit or ending the take to flush results.
    await_state(|| {
        sink.accept(FORMAT, &[0; 160]).unwrap();
        pcm.extend_from_slice(&[0; 160]);
        let state = monitor.snapshot();
        assert!(state.error.is_none(), "{state:?}");
        state.latest.as_ref().is_some_and(|s| {
            let text = s.text.to_lowercase();
            text.contains("americans") || text.contains("country")
        })
    });
    let live = monitor.snapshot();
    assert!(live.committed_segments > 0);
    let latest = live.latest.unwrap();
    assert!(latest.start_frame < latest.end_frame && latest.end_frame <= pcm.len() as u64);
    let first_commit = first_commit.unwrap_or_else(|| start.elapsed());
    if resident {
        assert!(
            first_draft.is_some_and(|at| at < Duration::from_secs(6)),
            "no intelligible one-second-cadence preview before the old commit boundary: {first_draft:?}",
        );
        eprintln!("Public JFK first useful draft: {first_draft:.2?}");
    }
    let stop = Instant::now();
    let take = sink.finish()?;
    assert_eq!(take.summary.unwrap().frames, pcm.len() as u64);
    let stopped = monitor.snapshot();
    assert_eq!(stopped.phase, LivePhase::Stopped);
    assert_eq!(stopped.pending_frames, 0);
    eprintln!(
        "Public JFK, paced at recording speed: first commit {first_commit:.2?}; latest raw [{}..{}): {}; phase before Stop {:?}, Stop {:.2?}, skipped {} frames.",
        latest.start_frame,
        latest.end_frame,
        latest.text,
        live.phase,
        stop.elapsed(),
        stopped.skipped_frames
    );
    assert_eq!(
        stopped.committed_frames + stopped.skipped_frames,
        pcm.len() as u64
    );
    // Wait here in the test, not in Stop. Even if a native inference was outstanding, its eventual completion cannot revive capture or publish another caption.
    await_state(|| !monitor.snapshot().worker_running);
    let settled = monitor.snapshot();
    assert_eq!(settled.phase, LivePhase::Stopped);
    assert_eq!(settled.committed_segments, stopped.committed_segments);
    let mut last_end = 0;
    let mut segments = Vec::new();
    let mut recovered_pcm = Vec::new();
    Store::open(dir.path())?.recover("speaker")?.visit(|r| {
        match r {
            Record::Pcm(bytes) => recovered_pcm.extend_from_slice(bytes),
            Record::Segment {
                start_frame,
                end_frame,
                text,
            } => {
                assert!(start_frame >= last_end && end_frame > start_frame);
                last_end = end_frame;
                segments.push((start_frame, end_frame, text.to_owned()));
            }
        }
        Ok(())
    })?;
    assert!(segments.contains(&(latest.start_frame, latest.end_frame, latest.text)));
    assert_eq!(segments.len() as u64, stopped.committed_segments);
    assert_eq!(
        recovered_pcm,
        pcm.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>()
    );
    let jobs = JobStore::open(dir.path())?;
    let coverage = StoppedLiveCoverage::from_stop(
        dir.path(), "speaker", &config, &monitor, take.summary.unwrap(),
    );
    if resident {
        assert!(coverage.is_some(), "a queued durable window accounts for all remaining speech");
    }
    let job = jobs.enqueue_stopped_take("speaker", &config, Settings::default().retention_policy(), coverage)?;
    let final_text = jobs.run(&job.id, &Vocabulary::new(&[]).unwrap())?.raw.to_lowercase();
    assert_eq!(final_text.matches("fellow americans").count(), 2, "{final_text}");
    assert_eq!(final_text.matches("your country").count(), 4, "{final_text}");
    eprintln!("Public JFK Stop to persisted final transcript: {:.2?}", stop.elapsed());
    #[cfg(windows)]
    if resident {
        local_asr::resident::shutdown();
    }
    Ok(())
}
