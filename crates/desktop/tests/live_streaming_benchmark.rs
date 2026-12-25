#![cfg(windows)]

//! Model-backed live streaming benchmark harness for the no-replay Mobile port.
//! It intentionally lives behind `#[ignore]`: ordinary tests need no model weights and never start a resident speech process.
//! The paced feed and summary markers mirror the previous Desktop live benchmark so the old and new paths can be compared on identical fixtures and hardware.

use capture_store::{Record, Store};
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use utterlane_desktop::{
    recording::{visit_segments, InputFormat, PcmSink},
    settings::{DecodeResources, LiveJoinMode},
    transcription::EngineSelection,
};

/// The resident worker is process-global. Shut it down on every exit path so a failed benchmark cannot contaminate the rest of the test process.
struct ResidentShutdown;

impl Drop for ResidentShutdown {
    fn drop(&mut self) {
        local_asr::resident::shutdown();
    }
}

fn public_speech_pcm(path: &Path) -> io::Result<(Vec<i16>, u32, String)> {
    let wav = fs::read(path)?;
    let data = wav
        .windows(4)
        .position(|bytes| bytes == b"data")
        .ok_or_else(|| io::Error::other("fixture has no RIFF data chunk"))?;
    let length = u32::from_le_bytes(wav[data + 4..data + 8].try_into().unwrap()) as usize;
    assert_eq!(&wav[..4], b"RIFF", "fixture must be RIFF WAVE");
    assert_eq!(&wav[8..16], b"WAVEfmt ", "fixture must contain fmt chunk");
    assert_eq!(
        &wav[20..24],
        &[1, 0, 1, 0],
        "fixture must be PCM16 mono before benchmark resampling"
    );
    assert_eq!(&wav[34..36], &[16, 0], "fixture must be 16-bit PCM");
    let rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
    let samples = wav[data + 8..data + 8 + length]
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    Ok((samples, rate, format!("{:x}", Sha256::digest(&wav))))
}

fn resample_to_rate(samples: &[i16], source_rate: u32, target_rate: u32) -> Vec<i16> {
    if source_rate == target_rate {
        return samples.to_vec();
    }
    (0..samples.len() * target_rate as usize / source_rate as usize)
        .map(|index| {
            let position = index as f64 * f64::from(source_rate) / f64::from(target_rate);
            let first = position.floor() as usize;
            let left = f64::from(samples[first]);
            let right = f64::from(samples[(first + 1).min(samples.len() - 1)]);
            (left + (right - left) * position.fract()).round() as i16
        })
        .collect()
}

#[test]
#[ignore = "paced real-model live streaming benchmark; requires a local CrispASR bundle, Parakeet Ultra weights and approved TTS/JFK fixtures"]
fn measure_live_streaming_no_replay() -> io::Result<()> {
    let path = |key: &str| PathBuf::from(env::var_os(key).unwrap());
    let number = |key: &str, default: u64| {
        env::var(key)
            .ok()
            .map_or(default, |value| value.parse::<u64>().unwrap())
    };
    let mode = match env::var("UTTERLANE_BENCH_LIVE_JOIN_MODE") {
        Ok(mode) if mode == "boundary" => LiveJoinMode::DesktopBoundarySafe,
        Ok(mode) if mode == "mobile" => LiveJoinMode::MobileTimestamp,
        Ok(other) => panic!("UTTERLANE_BENCH_LIVE_JOIN_MODE must be boundary or mobile, got {other:?}"),
        Err(env::VarError::NotPresent) => LiveJoinMode::DesktopBoundarySafe,
        Err(error) => return Err(io::Error::other(error.to_string())),
    };
    let fixture = PathBuf::from(env::var_os("UTTERLANE_TEST_JFK_WAV").unwrap());
    let repetitions = number("UTTERLANE_BENCH_REPEATS", 1);
    let gap_ms = number("UTTERLANE_BENCH_GAP_MS", 0);
    let lead_ms = number("UTTERLANE_BENCH_LEAD_MS", 0);
    let rate = number("UTTERLANE_BENCH_HZ", 48_000) as u32;
    let channels = env::var("UTTERLANE_BENCH_CHANNELS")
        .ok()
        .map_or(1usize, |value| value.parse::<usize>().unwrap());
    let paced = env::var_os("UTTERLANE_BENCH_UNPACED").is_none();
    assert!(matches!(rate, 16_000 | 48_000));
    assert!(matches!(channels, 1 | 2));
    let selection = EngineSelection {
        executable: path("UTTERLANE_TEST_CRISPASR"),
        model: path("UTTERLANE_TEST_GGUF"),
        language: None,
        resources: DecodeResources {
            threads: env::var("UTTERLANE_BENCH_THREADS")
                .ok()
                .map(|value| value.parse().unwrap()),
            ..Default::default()
        },
    };
    local_asr::resident::enable();
    let _resident_shutdown = ResidentShutdown;
    assert!(local_asr::resident::available());
    let (source, source_rate, digest) = public_speech_pcm(&fixture)?;
    let synthetic = matches!(
        digest.as_str(),
        "9cb696e1c729da8aaebadaf2891a1a75b42a2317accbff44b87a7fb79a32061c"
            | "1fa7fb5488651ebb85b25aa8b54d574f10495c79be228cdc199a86d4198931d4"
    );
    let archived_jfk = digest == "5cbd82f9d584fbdd22d7ef9ad6d308dcb28228e5c05ecd571dce3fc75b248945";
    assert!(
        synthetic || archived_jfk,
        "benchmark fixture is not one of the verified synthetic or public fixtures: {digest}"
    );
    let speech = resample_to_rate(&source, source_rate, rate);
    let mut pcm = vec![0_i16; (lead_ms * u64::from(rate) / 1000) as usize * channels];
    for repeat in 0..repetitions {
        for sample in &speech {
            pcm.extend(std::iter::repeat_n(*sample, channels));
        }
        if repeat + 1 < repetitions {
            pcm.resize(
                pcm.len() + (gap_ms * u64::from(rate) / 1000) as usize * channels,
                0,
            );
        }
    }
    let total_frames = (pcm.len() / channels) as u64;
    let root = tempfile::tempdir()?;
    let mut sink = PcmSink::new_with_live(root.path(), "benchmark", selection.clone())?
        .with_live_join_mode(mode);
    let monitor = sink.live_monitor().unwrap();
    eprintln!(
        "live_join_mode={} channels={} rate={} threads={:?} fixture_sha256={digest}",
        if mode == LiveJoinMode::MobileTimestamp { "mobile" } else { "boundary" },
        channels,
        rate,
        selection.resources.threads,
    );
    let start = Instant::now();
    let mut fed = 0_u64;
    let mut next_report = 10.0;
    let mut first_commit = None;
    let mut skipped = 0_u64;
    let block_frames = (rate / 25) as usize;
    for block in pcm.chunks(block_frames * channels) {
        fed += (block.len() / channels) as u64;
        if paced {
            let target = Duration::from_secs_f64(fed as f64 / f64::from(rate));
            if let Some(delay) = target.checked_sub(start.elapsed()) {
                thread::sleep(delay);
            }
        }
        sink.accept(
            InputFormat {
                sample_rate: rate,
                channels: channels as u16,
            },
            block,
        )?;
        let state = monitor.snapshot();
        if let Some(error) = &state.error {
            return Err(io::Error::other(format!(
                "live recognition failed during benchmark: {error}"
            )));
        }
        if state.skipped_frames != skipped {
            if let Some(range) = &state.last_skipped {
                eprintln!(
                    "skipped [{:.2}s..{:.2}s): {}",
                    range.start_frame as f64 / 16_000.0,
                    range.end_frame as f64 / 16_000.0,
                    range.reason
                );
            }
            skipped = state.skipped_frames;
        }
        if first_commit.is_none() && state.latest.is_some() {
            first_commit = Some(start.elapsed());
        }
        let captured = fed as f64 / f64::from(rate);
        if captured >= next_report || fed == total_frames {
            eprintln!(
                "captured={captured:.2}s committed={:.2}s pending={:.2}s skipped={:.2}s",
                state.committed_frames as f64 / 16_000.0,
                state.pending_frames as f64 / 16_000.0,
                state.skipped_frames as f64 / 16_000.0,
            );
            next_report += 10.0;
        }
    }
    let stop = Instant::now();
    let take = sink.finish()?;
    let summary = take.summary.unwrap();
    assert_eq!(summary.frames, total_frames);
    let sealed = stop.elapsed();
    let after_stop = monitor.snapshot();
    let warning = monitor.warning();
    let mut transcript = String::new();
    let mut segments = 0usize;
    visit_segments(root.path(), "benchmark", |_start, _end, text| {
        if !text.trim().is_empty() {
            if !transcript.is_empty() {
                transcript.push(' ');
            }
            transcript.push_str(text.trim());
            segments += 1;
        }
        Ok(())
    })?;
    let finalized = stop.elapsed();
    if let Some(output) = env::var_os("UTTERLANE_BENCH_SYNTHETIC_TEXT_OUT") {
        assert!(synthetic, "refusing to export non-synthetic transcript text");
        fs::write(output, &transcript)?;
    }
    if let Some(output) = env::var_os("UTTERLANE_BENCH_PUBLIC_TEXT_OUT") {
        assert!(archived_jfk || synthetic, "unverified transcript export refused");
        fs::write(output, &transcript)?;
    }
    let mut verified_samples = 0_usize;
    Store::open(root.path())?.recover("benchmark")?.visit(|record| {
        if let Record::Pcm(bytes) = record {
            let end = verified_samples + bytes.len() / 2;
            assert!(
                bytes
                    .chunks_exact(2)
                    .zip(&pcm[verified_samples..end])
                    .all(|(stored, &original)| stored == original.to_le_bytes()),
                "stored PCM differs from the paced benchmark source"
            );
            verified_samples = end;
        }
        Ok(())
    })?;
    assert_eq!(verified_samples, pcm.len());
    let lowered = transcript.to_lowercase();
    let words: Vec<_> = lowered
        .split(|character: char| !character.is_alphabetic() && character != '\'')
        .filter(|word| !word.is_empty())
        .collect();
    let phrase = ["ask", "what", "you", "can", "do", "for", "your", "country"];
    let complete_phrases = words.windows(phrase.len()).filter(|window| *window == phrase).count();
    let coverage = !transcript.is_empty() && summary.frames == total_frames;
    let replay = 0;
    eprintln!(
        "first_draft={:?} first_commit={first_commit:?} seal={sealed:.2?} stop_to_final={finalized:.2?} coverage={coverage} replay={replay} words={} complete_phrases={complete_phrases}/{repetitions} your_country={} segments={segments} skipped_frames={} warning={warning:?}",
        Option::<Duration>::None,
        words.len(),
        lowered.matches("your country").count(),
        after_stop.skipped_frames,
    );
    assert!(!transcript.is_empty(), "the streamed benchmark produced no text");
    assert_eq!(after_stop.skipped_frames, 0, "unexpected skipped audio");
    Ok(())
}
