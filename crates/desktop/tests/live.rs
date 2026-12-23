use capture_store::{Record, Store};
use sha2::{Digest, Sha256};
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

fn jfk_pcm(path: PathBuf) -> io::Result<Vec<i16>> {
    let (samples, rate, _) = public_speech_pcm(path)?;
    assert_eq!(rate, FORMAT.sample_rate);
    Ok(samples)
}

fn public_speech_pcm(path: PathBuf) -> io::Result<(Vec<i16>, u32, String)> {
    let wav = fs::read(path)?;
    let data = wav.windows(4).position(|b| b == b"data").unwrap();
    let n = u32::from_le_bytes(wav[data + 4..data + 8].try_into().unwrap()) as usize;
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(&wav[20..24], &[1, 0, 1, 0], "PCM16 mono fixture required");
    assert_eq!(&wav[34..36], &[16, 0]);
    let rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
    Ok((wav[data + 8..data + 8 + n]
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect(), rate, format!("{:x}", Sha256::digest(&wav))))
}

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
    let mut pcm = jfk_pcm(path("UTTERLANE_TEST_JFK_WAV"))?;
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
    if resident && !monitor.follows_saved_audio() {
        assert!(
            first_draft.is_some(),
            "an older resident worker must still show a useful live draft",
        );
        eprintln!("Public JFK first useful draft: {first_draft:.2?}");
    }
    if env::var_os("UTTERLANE_BENCH_EXPECT_FALLBACK").is_some() {
        assert!(!monitor.follows_saved_audio(), "an older worker must keep untimed live captions");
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
    if resident && monitor.follows_saved_audio() {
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

#[cfg(windows)]
#[test]
#[ignore = "requires packaged CrispASR worker, vetted GGUF and public JFK fixture"]
fn resident_stop_keeps_the_spoken_tail_without_reprocessing_the_take() -> io::Result<()> {
    use std::sync::{Arc, Mutex};
    use local_asr::DecodeProgress;

    let path = |key| PathBuf::from(env::var_os(key).unwrap());
    let selection = EngineSelection {
        executable: path("UTTERLANE_TEST_CRISPASR"),
        model: path("UTTERLANE_TEST_GGUF"),
        language: None,
        resources: Default::default(),
    };
    local_asr::resident::enable();
    assert!(local_asr::resident::available());
    let speech = jfk_pcm(path("UTTERLANE_TEST_JFK_WAV"))?;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut sink = PcmSink::new_with_live(root, "fast", selection.clone())?;
    let monitor = sink.live_monitor().unwrap();
    let mut prefix = speech.clone();
    prefix.extend([0; 10_000]);
    sink.accept(FORMAT, &prefix)?;
    sink.accept(FORMAT, &speech)?;
    let stop = Instant::now();
    let summary = sink.finish()?.summary.unwrap();
    let sealed = stop.elapsed();
    let proof = StoppedLiveCoverage::from_stop(root, "fast", &selection, &monitor, summary)
        .expect("verified saved transcript through the spoken tail");
    let policy = Settings::default().retention_policy();
    let jobs = JobStore::open(root)?;
    let fast = jobs.enqueue_stopped_take("fast", &selection, policy, Some(proof))?;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let progress = Arc::clone(&seen);
    let vocabulary = Vocabulary::new(&[]).unwrap();
    let fast_text = jobs.spawn_with_progress(&fast.id, Vocabulary::new(&[]).unwrap(), None, move |sample| {
        progress.lock().unwrap().push(sample);
    })?.join().unwrap()?.raw.to_lowercase();
    let finished = stop.elapsed();
    let seen = seen.lock().unwrap();
    assert!(!seen.contains(&DecodeProgress::RESET), "the fast path did not restart from frame zero");
    assert_eq!(seen.last(), Some(&DecodeProgress { completed: 1, total: 1 }));
    drop(seen);

    let mut sink = PcmSink::new(root, "full")?;
    sink.accept(FORMAT, &prefix)?;
    sink.accept(FORMAT, &speech)?;
    sink.finish()?;
    let full = jobs.enqueue_stopped_take("full", &selection, policy, None)?;
    let baseline = Instant::now();
    let full_text = jobs.run(&full.id, &vocabulary)?.raw.to_lowercase();
    let full_elapsed = baseline.elapsed();
    let mut sink = PcmSink::new(root, "streamed")?;
    for _ in 0..4 {
        sink.accept(FORMAT, &prefix)?;
    }
    sink.finish()?;
    let streamed = jobs.enqueue_streamed_take("streamed", &selection, policy, None, true)?;
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = events.clone();
    let started = Instant::now();
    let streamed_text = jobs.spawn_with_job_progress(&streamed.id, vocabulary, None, move |event| {
        observed.lock().unwrap().push((started.elapsed(), event));
    })?.join().unwrap()?.raw.to_lowercase();
    let streamed_elapsed = started.elapsed();
    let events = events.lock().unwrap();
    let first = events.iter().find_map(|(at, event)| match event {
        utterlane_desktop::transcription::JobProgress::Caption(text) if text.to_lowercase().contains("fellow americans") => Some(*at),
        _ => None,
    }).expect("completed sections reach the caption stream");
    assert!(events.iter().any(|(_, event)| matches!(event,
        utterlane_desktop::transcription::JobProgress::Decoder(progress)
        if progress.completed > 0 && progress.completed < progress.total
    )));
    for text in [&fast_text, &full_text] {
        assert_eq!(text.matches("fellow americans").count(), 2, "{text}");
        assert_eq!(text.matches("your country").count(), 4, "{text}");
    }
    assert_eq!(streamed_text.matches("fellow americans").count(), 4, "{streamed_text}");
    assert_eq!(streamed_text.matches("your country").count(), 8, "{streamed_text}");
    eprintln!("Public JFK twice: seal {sealed:.2?}; optimized Stop to final {finished:.2?}; warm complete-source recognition and publication {full_elapsed:.2?}. JFK four times: streaming first words {first:.2?}, final {streamed_elapsed:.2?}");
    local_asr::resident::shutdown();
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "paced public-speech benchmark; requires the local Windows CrispASR bundle and model"]
fn measure_live_backlog_and_stop_replay() -> io::Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use utterlane_desktop::finalization::SpeechPassUpdate;

    struct ResidentShutdown;
    impl Drop for ResidentShutdown {
        fn drop(&mut self) {
            local_asr::resident::shutdown();
        }
    }
    let path = |key| PathBuf::from(env::var_os(key).unwrap());
    let number = |key, default| env::var(key).ok().map_or(default, |s| s.parse::<u64>().unwrap());
    let mobile_join = match env::var("UTTERLANE_BENCH_LIVE_JOIN_MODE") {
        Ok(mode) if mode == "mobile" => true,
        Ok(mode) if mode == "boundary" => false,
        Ok(other) => panic!("UTTERLANE_BENCH_LIVE_JOIN_MODE must be boundary or mobile, got {other:?}"),
        Err(std::env::VarError::NotPresent) => false,
        Err(error) => return Err(io::Error::other(error.to_string())),
    };
    let fixture_override = env::var_os("UTTERLANE_TEST_JFK_WAV");
    let standard = fixture_override.is_none();
    let fixture = fixture_override.map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jfk-inaugural-1961-ask-what.wav"),
        PathBuf::from,
    );
    let repetitions = number("UTTERLANE_BENCH_REPEATS", if standard { 100 } else { 4 });
    let gap_ms = number("UTTERLANE_BENCH_GAP_MS", if standard { 0 } else { 650 });
    let lead_ms = number("UTTERLANE_BENCH_LEAD_MS", 0);
    let rate = number("UTTERLANE_BENCH_HZ", 48_000) as u32;
    let channels = env::var("UTTERLANE_BENCH_CHANNELS").ok().map_or(1, |s| s.parse::<usize>().unwrap());
    assert!(matches!(channels, 1 | 2));
    let paced = env::var_os("UTTERLANE_BENCH_UNPACED").is_none();
    assert!(matches!(rate, 16_000 | 48_000));
    let selection = EngineSelection {
        executable: path("UTTERLANE_TEST_CRISPASR"),
        model: path("UTTERLANE_TEST_GGUF"),
        language: None,
        resources: utterlane_desktop::settings::DecodeResources {
            threads: env::var("UTTERLANE_BENCH_THREADS").ok().map(|s| s.parse().unwrap()),
            ..Default::default()
        },
    };
    local_asr::resident::enable();
    let _resident_shutdown = ResidentShutdown;
    assert!(local_asr::resident::available());
    let (speech, source_rate, digest) = public_speech_pcm(fixture)?;
    let archived_english = digest == "5cbd82f9d584fbdd22d7ef9ad6d308dcb28228e5c05ecd571dce3fc75b248945";
    assert!(!standard || archived_english, "the archived benchmark fixture has changed");
    let mobile_english = digest == "148b936b43ce7c546a866e64da059f0458aee2d65e617f16e9d94f06e8d99ed6";
    let mobile_bilingual = digest == "d07376025bfae4d744909b20d4538f91cec8485fa462ceb5498717f7e46d5365";
    let public_text_output = env::var_os("UTTERLANE_BENCH_PUBLIC_TEXT_OUT");
    assert!(public_text_output.is_none() || archived_english || mobile_english || mobile_bilingual,
        "only verified public fixtures may export benchmark transcript text");
    let synthetic_text_output = env::var_os("UTTERLANE_BENCH_SYNTHETIC_TEXT_OUT");
    let speech: Vec<i16> = (0..speech.len() * rate as usize / source_rate as usize)
        .map(|i| {
            let position = i as f64 * f64::from(source_rate) / f64::from(rate);
            let first = position.floor() as usize;
            let a = f64::from(speech[first]);
            let b = f64::from(speech[(first + 1).min(speech.len() - 1)]);
            (a + (b - a) * position.fract()).round() as i16
        }).collect();
    let mut pcm = vec![0_i16; (lead_ms * u64::from(rate) / 1000) as usize * channels];
    for repeat in 0..repetitions {
        for sample in &speech {
            pcm.extend(std::iter::repeat_n(*sample, channels));
        }
        if repeat + 1 < repetitions {
            pcm.resize(pcm.len() + (gap_ms * u64::from(rate) / 1000) as usize * channels, 0);
        }
    }
    let total_frames = (pcm.len() / channels) as u64;

    let root = tempfile::tempdir()?;
    let mut sink = PcmSink::new_with_live(root.path(), "benchmark", selection.clone())?
        .with_pre_normalized_live_audio(env::var_os("UTTERLANE_BENCH_PRE_NORMALIZE").is_some());
    if mobile_join {
        sink = sink.with_live_join_mode(utterlane_desktop::settings::LiveJoinMode::MobileTimestamp);
    }
    let monitor = sink.live_monitor().unwrap();
    eprintln!(
        "live_join_mode={} timestamp_owned={} resident_available={} channels={}",
        if mobile_join { "mobile" } else { "boundary" },
        monitor.follows_saved_audio(),
        local_asr::resident::available(),
        channels,
    );
    let cancel_saved = env::var_os("UTTERLANE_BENCH_CANCEL_SAVED").is_some();
    let expect_fallback = cancel_saved || env::var_os("UTTERLANE_BENCH_EXPECT_FALLBACK").is_some();
    let require_reuse = (standard && !expect_fallback) || env::var_os("UTTERLANE_BENCH_REQUIRE_REUSE").is_some();
    if require_reuse {
        assert!(monitor.follows_saved_audio(), "the default bundled route did not follow saved audio");
    }
    let to_seconds = |frames| frames as f64 / f64::from(rate);
    let start = Instant::now();
    let mut fed = 0;
    let mut next_report = 10.0;
    let mut first_draft = None;
    let mut first_commit = None;
    let mut skipped = 0;
    let block_frames = (rate / 25) as usize;
    for block in pcm.chunks(block_frames * channels) {
        fed += (block.len() / channels) as u64;
        if paced {
            thread::sleep(Duration::from_secs_f64(to_seconds(fed)).saturating_sub(start.elapsed()));
        }
        sink.accept(InputFormat { sample_rate: rate, channels: channels as u16 }, block)?;
        let state = monitor.snapshot();
        if !expect_fallback {
            assert!(state.error.is_none(), "{state:?}");
        }
        if state.skipped_frames != skipped {
            if let Some(range) = &state.last_skipped {
                eprintln!("skipped [{:.2}s..{:.2}s): {}", to_seconds(range.start_frame), to_seconds(range.end_frame), range.reason);
            }
            skipped = state.skipped_frames;
        }
        if first_draft.is_none() && state.tentative.is_some() {
            first_draft = Some(start.elapsed());
        }
        if first_commit.is_none() && state.latest.is_some() {
            first_commit = Some(start.elapsed());
        }
        if to_seconds(fed) >= next_report || fed == total_frames {
            let reusable = monitor.stop_estimate().map_or(0, |(work, _)| work.completed);
            eprintln!("captured={:.2}s committed={:.2}s pending={:.2}s skipped={:.2}s reusable={:.2}s",
                to_seconds(fed), to_seconds(state.committed_frames), to_seconds(state.pending_frames),
                to_seconds(state.skipped_frames), to_seconds(reusable));
            next_report += 10.0;
        }
    }
    let stop = Instant::now();
    if cancel_saved {
        monitor.cancel_saved_audio_drain();
    }
    let summary = sink.finish()?.summary.unwrap();
    assert_eq!(summary.frames, total_frames);
    let sealed = stop.elapsed();
    let coverage = StoppedLiveCoverage::from_stop(root.path(), "benchmark", &selection, &monitor, summary);
    let offered_coverage = coverage.is_some();
    let monitor_after_stop = monitor.snapshot();
    let join_diagnostics = monitor.diagnostics();
    eprintln!(
        "stop_monitor phase={:?} error={:?} captured_frames={} committed_frames={} skipped_frames={} committed_segments={} timestamp_owned={} coverage={} join_diag={:?}",
        monitor_after_stop.phase,
        monitor_after_stop.error,
        monitor_after_stop.captured_frames,
        monitor_after_stop.committed_frames,
        monitor_after_stop.skipped_frames,
        monitor_after_stop.committed_segments,
        monitor.follows_saved_audio(),
        offered_coverage,
        join_diagnostics,
    );
    if expect_fallback {
        assert!(!offered_coverage, "a cancelled or unsupported route must not offer a reuse proof");
    }
    if cancel_saved {
        assert!(sealed < Duration::from_secs(3), "cancellation waited for the saved ASR backlog: {sealed:?}");
    }
    let jobs = JobStore::open(root.path())?;
    let job = jobs.enqueue_streamed_take("benchmark", &selection, Settings::default().retention_policy(), coverage, true)?;
    let replay = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&replay);
    let result = jobs.spawn_with_live_progress(
        &job.id,
        Vocabulary::new(&[]).unwrap(),
        None,
        monitor.speech_context(false),
        move |event| match &event.update {
            SpeechPassUpdate::Started(pass) => {
                if pass.kind.is_replay() {
                    observed.store(true, Ordering::Relaxed);
                }
                eprintln!(
                    "speech_pass_started attempt={} kind={:?} frames={} sample_rate={} reused_suffix_frames={}",
                    event.attempt, pass.kind, pass.frames, pass.sample_rate, pass.reused_suffix_frames
                );
            }
            SpeechPassUpdate::Reused => {
                eprintln!("speech_reused attempt={} no_saved_audio_decoder_pass", event.attempt);
            }
            SpeechPassUpdate::Diagnostics(diagnostics) => {
                eprintln!(
                    "finalization_diagnostics full_pass={:?} proof={:?} rejection={:?} gap_count={} gap_frames={} gap_samples={} joins={:?}",
                    diagnostics.full_pass,
                    diagnostics.proof,
                    diagnostics.rejection,
                    diagnostics.gap_count,
                    diagnostics.gap_frames,
                    diagnostics.gap_samples,
                    diagnostics.joins,
                );
            }
            SpeechPassUpdate::Decoder { completed, total } => {
                eprintln!("speech_decoder {completed}/{total}");
            }
            SpeechPassUpdate::Active => {}
        },
        |_| {},
    )?.join().unwrap()?;
    let finalized = stop.elapsed();
    if let Some(output) = public_text_output {
        fs::write(output, &result.raw)?;
    }
    if let Some(output) = synthetic_text_output {
        fs::write(output, &result.raw)?;
    }
    let mut verified_samples = 0usize;
    Store::open(root.path())?.recover("benchmark")?.visit(|record| {
        if let Record::Pcm(bytes) = record {
            let end = verified_samples + bytes.len() / 2;
            assert!(bytes.chunks_exact(2).zip(&pcm[verified_samples..end])
                .all(|(stored, &original)| stored == original.to_le_bytes()));
            verified_samples = end;
        }
        Ok(())
    })?;
    assert_eq!(verified_samples, pcm.len());
    let text = result.raw.to_lowercase();
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphabetic() && c != '\'')
        .filter(|word| !word.is_empty())
        .collect();
    let mobile_phrase = ["ask", "not", "what", "your", "country", "can", "do", "for", "you",
        "ask", "what", "you", "can", "do", "for", "your", "country"];
    let archived_phrase = ["ask", "what", "you", "can", "do", "for", "your", "country"];
    let expected_phrase: &[&str] = if archived_english { &archived_phrase } else { &mobile_phrase };
    let complete_phrases = words.windows(expected_phrase.len())
        .filter(|window| *window == expected_phrase).count();
    let replay_value = replay.load(Ordering::Relaxed);
    eprintln!(
        "first_draft={first_draft:.2?} first_commit={first_commit:.2?} seal={sealed:.2?} stop_to_final={:.2?} coverage={offered_coverage} replay={replay_value} words={} complete_phrases={}/{} your_country={}",
        finalized, words.len(), complete_phrases, repetitions,
        text.matches("your country").count()
    );
    assert!(!text.is_empty());
    if expect_fallback {
        assert!(replay_value, "the fallback must read the original saved audio");
    }
    if require_reuse {
        assert!(
            offered_coverage && !replay_value,
            "the saved transcript must avoid a replay: {:?} {:?}",
            monitor.snapshot().error,
            monitor.diagnostics()
        );
    }
    if archived_english || mobile_english {
        let expected = expected_phrase.repeat(repetitions as usize);
        assert_eq!(words.len(), expected.len(), "wrong total word count for the repeated English fixture");
        assert!(words.iter().zip(&expected).all(|(actual, expected)| actual == expected),
            "the normalized English phrase sequence changed");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "requires bundled timed speech and speaker workers, local catalog weights and the public CrispASR multispeaker fixture"]
fn streaming_speakers_attach_to_the_committed_meeting_without_another_decode() -> io::Result<()> {
    streaming_meeting_labels(false, 1)
}

#[cfg(windows)]
#[test]
#[ignore = "requires bundled timed speech and speaker workers, local catalog weights and the public CrispASR multispeaker fixture"]
fn streaming_speakers_attach_to_the_replayed_meeting_without_another_decode() -> io::Result<()> {
    streaming_meeting_labels(true, 1)
}

#[cfg(windows)]
#[test]
#[ignore = "paces six repetitions of independently selected voices from the approved public multi-speaker fixture"]
fn streaming_meeting_tracks_returning_speakers() -> io::Result<()> {
    streaming_meeting_labels(false, 6)
}

#[cfg(windows)]
fn streaming_meeting_labels(replay: bool, repetitions: usize) -> io::Result<()> {
    let path = |key| PathBuf::from(env::var_os(key).unwrap());
    let (source, rate, digest) = public_speech_pcm(path("UTTERLANE_TEST_MULTISPEAKER_WAV"))?;
    assert_eq!(digest, "89df66bf07244cdb967d5dea8c944f0920bc0ade2bb429a9c602947ea102784c");
    assert_eq!(rate, FORMAT.sample_rate);
    // Two disjoint voices from the public sample, with an explicit quiet boundary.
    let mut pcm = if replay {
        source
    } else {
        let mut excerpts = source[260_000..332_000].to_vec();
        excerpts.extend([0; 27_200]);
        excerpts.extend_from_slice(&source[440_000..]);
        excerpts
    };
    let period = if repetitions > 1 {
        pcm.extend([0; 25_600]);
        let period = pcm.len() as u64 * 1000 / u64::from(rate);
        pcm = pcm.repeat(repetitions);
        period
    } else {
        0
    };
    let engine = EngineSelection {
        executable: path("UTTERLANE_TEST_CRISPASR"),
        model: path("UTTERLANE_TEST_GGUF"),
        language: Some("en".into()),
        resources: Default::default(),
    };
    local_asr::resident::enable();
    let root = tempfile::tempdir()?;
    let mut sink = PcmSink::new_with_live(root.path(), "meeting", engine.clone())?;
    let monitor = sink.live_monitor().unwrap();
    let (stream, speakers) = utterlane_desktop::live_speakers::CaptureSpeakers::start("meeting", path("UTTERLANE_TEST_SPEAKER_GGUF"))
        .expect("matching speaker worker beside the engine");
    sink.attach_live_speakers(stream);
    let start = Instant::now();
    let mut fed = 0;
    let mut first_plain = None;
    let mut first_label = None;
    let mut first_activity = None;
    let mut first_provisional = None;
    let mut accepted_excerpt = None;
    let mut last_provisional = None;
    let mut provisional_updates = 0;
    for block in pcm.chunks(640) {
        fed += block.len();
        if !replay {
            thread::sleep(Duration::from_secs_f64(fed as f64 / f64::from(rate)).saturating_sub(start.elapsed()));
        }
        sink.accept(FORMAT, block)?;
        if first_plain.is_none() {
            let view = monitor.snapshot();
            if view.latest.is_some() || view.tentative.is_some() {
                first_plain = Some(start.elapsed());
            }
        }
        if matches!(speakers.activity(), utterlane_desktop::live_speakers::SpeakerActivity::Speaking(_)) {
            first_activity.get_or_insert_with(|| start.elapsed());
        }
        if let Some(caption) = speakers.caption().filter(|caption| caption.speaker.is_some()) {
            first_label.get_or_insert_with(|| start.elapsed());
            if caption.provisional {
                first_provisional.get_or_insert_with(|| start.elapsed());
                if last_provisional.as_ref() != Some(&caption.text) {
                    provisional_updates += 1;
                    last_provisional = Some(caption.text);
                }
            } else {
                accepted_excerpt.get_or_insert(caption.text);
            }
        }
    }
    let stopped = Instant::now();
    let summary = sink.finish()?.summary.unwrap();
    let coverage = StoppedLiveCoverage::from_stop(root.path(), "meeting", &engine, &monitor, summary);
    assert_eq!(coverage.is_none(), replay, "{:?}", monitor.snapshot());
    let jobs = JobStore::open(root.path())?.with_live_speaker_proof(speakers.proof());
    let job = jobs.enqueue_streamed_take("meeting", &engine, Settings::default().retention_policy(), coverage, true)?;
    let (progress_tx, progress_rx) = std::sync::mpsc::channel();
    let plain = jobs.spawn_with_job_progress(&job.id, Vocabulary::new(&[]).unwrap(), None, move |event| {
        let _ = progress_tx.send(event);
    })?.join().expect("speech job panicked")?;
    let plain_time = stopped.elapsed();
    assert_eq!(progress_rx.try_iter().any(|event| matches!(
        event,
        utterlane_desktop::transcription::JobProgress::Decoder(local_asr::DecodeProgress::RESET),
    )), replay);
    assert_eq!(jobs.result(&job.id)?.unwrap().raw, plain.raw);
    // Publication cannot silently pass via the legacy CLI path: only the worker started with the verified catalog file.
    let model = root.path().join("no-legacy-model.gguf");
    let labels = jobs.run_speaker_labels_with_live(&job.id, &model, &plain, Some(speakers))?;
    let labels_time = stopped.elapsed();
    assert_eq!(jobs.result(&job.id)?.unwrap().raw, plain.raw);
    assert_eq!(jobs.speaker_labels(&job.id, &plain)?.unwrap(), labels);
    let distinct: std::collections::BTreeSet<_> = labels.iter().filter_map(|s| s.speaker).collect();
    let turns: Vec<_> = labels.iter().map(|span| (span.start_ms, span.end_ms, span.speaker)).collect();
    if replay {
        let voices_in = |start, end| {
            labels.iter().filter(|span| span.start_ms < end && span.end_ms > start)
                .filter_map(|span| span.speaker).collect::<std::collections::BTreeSet<_>>()
        };
        // The two voice excerpts used by the paced witness originate in these
        // disjoint intervals of the uncut reference.
        let first = voices_in(16_400, 20_600);
        let last = voices_in(27_900, 31_200);
        assert!(first.len() == 1 && last.len() == 1 && first != last, "{turns:?}");
    } else if repetitions == 1 {
        assert_eq!(distinct.len(), 2, "{turns:?}");
        assert!(labels.iter().any(|span| span.speaker == Some(1) && span.start_ms < 4500 && span.end_ms < 6200), "{turns:?}");
        // Mobile's onset fallback can backfill up to one second before the second
        // voice starts. It must not place this voice in the first source excerpt.
        assert!(labels.iter().any(|span| span.speaker == Some(2) && span.start_ms >= 5200 && span.end_ms > 6500), "{turns:?}");
    } else {
        let mut durations = [[0_u64; 9]; 2];
        let mut interval_durations = [0; 2];
        let mut returns = Vec::new();
        for repetition in 0..repetitions {
            let offset = repetition as u64 * period;
            // These cores are inside the two separately identified source excerpts. They do not use ASR words or model output to define the reference.
            for (voice, (start, end)) in [(800, 3900), (6800, 9500)].into_iter().enumerate() {
                let (start, end) = (offset + start, offset + end);
                interval_durations[voice] += end - start;
                let mut channels = [0; 9];
                for span in &labels {
                    let covered = end.min(span.end_ms).saturating_sub(start.max(span.start_ms));
                    channels[usize::from(span.speaker.unwrap_or(0))] += covered;
                }
                for (total, observed) in durations[voice].iter_mut().zip(channels) {
                    *total += observed;
                }
                returns.push((voice, start..end, channels));
            }
        }
        let stable = durations.map(|counts| (1..=8).max_by_key(|&channel| counts[channel]).unwrap());
        eprintln!("Returning voices: core ms={interval_durations:?}, label ms by channel (0 = unclear)={durations:?}, mapping={stable:?}");
        assert_ne!(stable[0], stable[1], "{turns:?}");
        for (voice, interval, channels) in returns {
            assert!(channels[stable[voice]] * 2 > interval.end - interval.start,
                "voice {voice} did not retain the same label in {interval:?}: {turns:?}");
        }
        assert!(first_plain.is_some() && first_label.is_some(), "no recognized text or labels during capture");
        assert!(provisional_updates >= 2, "no progressive provisional updates on repeated speech");
        if let Some(accepted_excerpt) = &accepted_excerpt {
            assert!(plain.raw.contains(accepted_excerpt), "settled live words must belong to this transcript");
        }
    }
    let mut frames = 0;
    Store::open(root.path())?.recover("meeting")?.visit(|record| {
        if let Record::Pcm(data) = record {
            let end = frames + data.len() / 2;
            assert!(data.chunks_exact(2).zip(&pcm[frames..end]).all(|(stored, &sample)| stored == sample.to_le_bytes()));
            frames = end;
        }
        Ok(())
    })?;
    assert_eq!(frames, pcm.len());
    if !replay {
        assert!(first_activity.is_some() && first_provisional.is_some(), "activity and provisional attribution must appear before Stop");
    }
    eprintln!("meeting first plain {first_plain:.2?}, first label {first_label:.2?}; feed-end to plain {plain_time:.2?}, labels {labels_time:.2?}; {} spans, {} speakers, sample-exact PCM", labels.len(), distinct.len());
    eprintln!("meeting first activity {first_activity:.2?}; first provisional {first_provisional:.2?}; {provisional_updates} changed provisional excerpts during feed");
    #[cfg(feature = "speaker-cli-oracle")]
    {
        let started = Instant::now();
        let reference = jobs.run_legacy_speaker_oracle(&job.id, &path("UTTERLANE_TEST_SPEAKER_GGUF"), &plain);
        eprintln!("legacy post-hoc Meeting oracle: {:.3?}; {:?}", started.elapsed(), reference.as_ref().map(Vec::len));
        assert_eq!(jobs.speaker_labels(&job.id, &plain)?, Some(labels));
    }
    local_asr::resident::shutdown();
    Ok(())
}
