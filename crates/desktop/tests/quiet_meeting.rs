#![cfg(windows)]

use capture_store::{Record, State, Store, Tail};
use local_asr::DecodeProgress;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env, fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Instant,
};
use utterlane_desktop::{
    live_speakers::CaptureSpeakers,
    recording::{InputFormat, PcmSink},
    settings::Settings,
    transcription::{EngineSelection, JobProgress, JobResult, JobStore},
    vocabulary::Vocabulary,
};

const FORMAT: InputFormat = InputFormat {
    sample_rate: 16_000,
    channels: 1,
};
const CLIP_SHA256: &str = "89df66bf07244cdb967d5dea8c944f0920bc0ade2bb429a9c602947ea102784c";

fn input(key: &str) -> PathBuf {
    env::var_os(key)
        .unwrap_or_else(|| panic!("set {key} to the approved local asset"))
        .into()
}

fn quiet_clip() -> io::Result<Vec<i16>> {
    let wav = fs::read(input("UTTERLANE_TEST_MULTISPEAKER_WAV"))?;
    assert_eq!(format!("{:x}", Sha256::digest(&wav)), CLIP_SHA256);
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(&wav[20..24], &[1, 0, 1, 0], "expected PCM16 mono");
    assert_eq!(&wav[24..28], &FORMAT.sample_rate.to_le_bytes());
    assert_eq!(&wav[34..36], &[16, 0]);
    let data = wav.windows(4).position(|bytes| bytes == b"data").unwrap();
    let length = u32::from_le_bytes(wav[data + 4..data + 8].try_into().unwrap()) as usize;
    let source: Vec<i16> = wav[data + 8..data + 8 + length]
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    assert_eq!(source.len(), 504_000);
    // Repeat the two isolated voice excerpts already used by the paced Meeting witness, with a 1.7 s quiet interval after each excerpt.
    let mut pair = source[260_000..332_000].to_vec();
    pair.extend([0; 27_200]);
    pair.extend_from_slice(&source[440_000..]);
    pair.extend([0; 27_200]);
    Ok(pair.repeat(3))
}

fn finalize(
    root: &Path,
    take: &str,
    pcm: &[i16],
    jobs: &JobStore,
    selection: &EngineSelection,
) -> io::Result<(String, JobResult)> {
    // The production sink writes the PCM, but never starts a live speech decoder or offers reusable text.
    let mut sink = PcmSink::new(root, take)?;
    for block in pcm.chunks(640) {
        sink.accept(FORMAT, block)?;
    }
    let summary = sink.finish()?.summary.unwrap();
    assert_eq!(
        (summary.state, summary.tail, summary.segments),
        (State::Completed, Tail::Clean, 0)
    );
    assert_eq!(summary.frames, pcm.len() as u64);

    let job = jobs.enqueue_streamed_take(
        take,
        selection,
        Settings::default().retention_policy(),
        None,
        true,
    )?;
    let (send, receive) = mpsc::channel();
    let start = Instant::now();
    let plain = jobs
        .spawn_with_job_progress(&job.id, Vocabulary::new(&[]).unwrap(), None, move |event| {
            let _ = send.send(event);
        })?
        .join()
        .expect("speech job panicked")?;
    let elapsed = start.elapsed();
    let mut captions = Vec::new();
    let mut completed = Vec::new();
    let mut resets = 0;
    for event in receive.try_iter() {
        match event {
            JobProgress::Decoder(DecodeProgress::RESET) => resets += 1,
            JobProgress::Decoder(sample) => {
                assert_eq!(
                    sample.total, summary.frames,
                    "progress must be on the sealed source frame clock"
                );
                completed.push(sample.completed);
            }
            JobProgress::Caption(caption) => captions.push(caption),
            JobProgress::MediaProcessed(_) => {
                panic!("a live take must not use the media import path")
            }
        }
    }
    eprintln!(
        "{take}: {:.2?} to plain, frame completions {completed:?}, resets {resets}",
        elapsed
    );
    assert_eq!(
        resets, 1,
        "no live reuse and no second reset to the WAV fallback"
    );
    assert!(completed.len() >= 2 && completed[0] < summary.frames);
    assert!(completed.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(completed.last(), Some(&summary.frames));
    assert_eq!(captions.len(), completed.len());
    assert_eq!(
        captions
            .iter()
            .map(|text| text.trim())
            .collect::<Vec<_>>()
            .join(" "),
        plain.raw
    );
    assert_eq!(jobs.result(&job.id)?, Some(plain.clone()));
    Ok((job.id, plain))
}

#[test]
#[ignore = "requires the local v6 Windows speech worker, released CrispASR and speaker companion, catalog models and approved public multispeaker.wav"]
fn quiet_meeting_replays_only_sortformer_after_segmented_plain_publication() -> io::Result<()> {
    local_asr::resident::enable();
    assert!(
        local_asr::resident::available(),
        "stage the workers beside the test executable"
    );
    // Keep this public-audio sandbox for inspection even if an oracle fails.
    let root = tempfile::Builder::new()
        .prefix("quiet-meeting-")
        .tempdir()?
        .keep();
    eprintln!("retained witness sandbox: {}", root.display());
    let pcm = quiet_clip()?;
    assert_eq!(pcm.len(), 571_200);
    let selection = EngineSelection {
        executable: input("UTTERLANE_TEST_CRISPASR"),
        model: input("UTTERLANE_TEST_GGUF"),
        language: Some("en".into()),
        resources: Default::default(),
    };
    let (live_audio, live_result) =
        CaptureSpeakers::start("timed", input("UTTERLANE_TEST_SPEAKER_GGUF"))
            .expect("matching speaker worker beside the engine");
    drop(live_audio); // No live audio or live word evidence can supply these labels.
    let jobs = JobStore::open(&root)?;
    let timed = jobs.clone().with_live_speaker_proof(live_result.proof());
    let (job, plain) = finalize(&root, "timed", &pcm, &timed, &selection)?;
    assert!(timed.speaker_labels(&job, &plain)?.is_none());
    let start = Instant::now();
    let labels = timed.run_speaker_labels_with_live(
        &job,
        &root.join("unavailable-legacy-model.gguf"),
        &plain,
        Some(live_result),
    );
    eprintln!(
        "Sortformer replay and publication: {:.2?}, success = {}",
        start.elapsed(),
        labels.is_ok()
    );
    let (_, control) = finalize(&root, "plain-only", &pcm, &jobs, &selection)?;
    assert_eq!(
        plain, control,
        "requesting word timing changed authoritative plain text"
    );
    let labels = labels?;
    let spans: Vec<_> = labels
        .iter()
        .map(|s| (s.start_ms, s.end_ms, s.speaker))
        .collect();
    eprintln!("Published spans: {spans:?}");
    let voices: BTreeSet<_> = labels.iter().filter_map(|s| s.speaker).collect();
    assert_eq!(voices, BTreeSet::from([1, 2]), "{spans:?}");
    let voices_in = |start, end| -> BTreeSet<_> {
        labels
            .iter()
            .filter(|s| s.start_ms < end && s.end_ms > start)
            .filter_map(|s| s.speaker)
            .collect()
    };
    let first = voices_in(500, 4000);
    let second = voices_in(6700, 9900);
    assert!(
        first.len() == 1 && second.len() == 1 && first != second,
        "{spans:?}"
    );
    assert_eq!(timed.result(&job)?, Some(plain.clone()));
    assert_eq!(timed.speaker_labels(&job, &plain)?, Some(labels));

    let mut frame = 0;
    Store::open(&root)?.recover("timed")?.visit(|record| {
        if let Record::Pcm(bytes) = record {
            for pair in bytes.chunks_exact(2) {
                assert_eq!(
                    pair,
                    pcm[frame].to_le_bytes(),
                    "saved PCM changed at frame {frame}"
                );
                frame += 1;
            }
        }
        Ok(())
    })?;
    assert_eq!(frame, pcm.len());
    local_asr::resident::shutdown();
    Ok(())
}
