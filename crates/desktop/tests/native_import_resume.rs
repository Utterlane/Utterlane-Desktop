//! Opt-in Windows witness using the locally staged native codec and CrispASR bundles.
#![cfg(windows)]

use local_asr::Cancellation;
use sha2::{Digest, Sha256};
use std::{
    env, fs, io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc},
    time::{Duration, Instant},
};
use utterlane_desktop::{
    settings::Settings,
    transcription::{EngineSelection, JobProgress, JobStore},
    vocabulary::Vocabulary,
};

fn input(key: &str) -> PathBuf {
    env::var_os(key).unwrap_or_else(|| panic!("set {key} to the approved local asset")).into()
}

fn fixture(path: &Path) -> io::Result<Vec<u8>> {
    let clip = include_bytes!("fixtures/jfk-inaugural-1961-ask-what.wav");
    assert_eq!(format!("{:x}", Sha256::digest(clip)), "5cbd82f9d584fbdd22d7ef9ad6d308dcb28228e5c05ecd571dce3fc75b248945");
    assert_eq!(&clip[36..44], b"data\x00w\x01\x00");
    let pcm = clip[44..].repeat(11);
    let mut wav = clip[..44].to_vec();
    wav[4..8].copy_from_slice(&(pcm.len() as u32 + 36).to_le_bytes());
    wav[40..44].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend(pcm);
    fs::write(path, &wav)?;
    Ok(wav)
}

#[test]
#[ignore = "requires pinned native FFmpeg worker, bundled CrispASR, and selected local Ultra GGUF"]
fn resumes_a_native_decoded_import_without_recognizing_the_prefix_again() -> io::Result<()> {
    assert!(local_asr::media::worker_available()?);
    local_asr::resident::enable();
    let root = tempfile::tempdir()?;
    let source = root.path().join("public-fixture.wav");
    let original = fixture(&source)?;
    let app = root.path().join("workspace");
    fs::create_dir(&app)?;
    let store = JobStore::open(&app)?;
    let selection = EngineSelection {
        executable: input("UTTERLANE_TEST_CRISPASR"),
        model: input("UTTERLANE_TEST_GGUF"),
        language: Some("en".into()),
        resources: Default::default(),
    };
    let policy = Settings::default().retention_policy();
    assert!(policy.text.is_some());
    let job = store.enqueue_file_with_retention(&source, &selection, policy)?;
    let pause = Arc::new(AtomicBool::new(false));
    let cancel = Cancellation::default();
    let interrupted = store.clone().with_cancellation(cancel.clone()).with_background_gate(pause.clone(), true);
    let (progress_tx, progress_rx) = mpsc::channel();
    let worker = interrupted.spawn_with_job_progress(
        &job.id, Vocabulary::new(&[]).unwrap(), Some(policy),
        move |progress| {
            if let JobProgress::MediaProcessed(elapsed) = progress {
                pause.store(true, Ordering::Release);
                let _ = progress_tx.send(elapsed);
            }
        },
    )?;
    let progress = progress_rx.recv_timeout(Duration::from_secs(60));
    cancel.cancel();
    assert!(worker.join().unwrap().is_err());
    assert_eq!(progress.unwrap(), Duration::from_secs(30));
    assert!(store.result(&job.id)?.is_none());
    let start = Instant::now();
    let (progress_tx, progress_rx) = mpsc::channel();
    let resumed = store.spawn_with_job_progress(
        &job.id, Vocabulary::new(&[]).unwrap(), Some(policy),
        move |progress| {
            if let JobProgress::MediaProcessed(elapsed) = progress {
                let _ = progress_tx.send(elapsed);
            }
        },
    )?.join().unwrap()?;
    let elapsed = start.elapsed();
    assert_eq!(progress_rx.try_iter().collect::<Vec<_>>(), [Duration::from_secs(33)]);
    let phrase = ["ask", "what", "you", "can", "do", "for", "your", "country"];
    let lower = resumed.raw.to_lowercase();
    let words: Vec<_> = lower.split(|ch: char| !ch.is_ascii_alphabetic()).filter(|word| !word.is_empty()).collect();
    assert_eq!(words, phrase.repeat(11));
    assert_eq!(fs::read(&source)?, original);
    assert_eq!(store.result(&job.id)?, Some(resumed));
    assert!(!app.join("transcription-jobs").join(&job.id).join("import-prefix-v1").exists());
    eprintln!("Verified native import resume: about 3 s of audio recognized instead of 33 s; retry wall time {elapsed:.2?}.");
    local_asr::resident::shutdown();
    Ok(())
}

#[test]
#[ignore = "requires bundled timed speech and Sortformer workers, pinned local models and approved multispeaker.wav"]
fn labels_a_codec_import_using_retained_same_decode_words() -> io::Result<()> {
    assert!(local_asr::media::worker_available()?);
    local_asr::resident::enable();
    assert!(local_asr::resident::available());
    let root = tempfile::tempdir()?;
    let source = root.path().join("multispeaker.wav");
    let original = fs::read(input("UTTERLANE_TEST_SPEAKERS_WAV"))?;
    fs::write(&source, &original)?;
    let pinned = input("UTTERLANE_TEST_GGUF");
    let model = root.path().join(pinned.file_name().unwrap());
    fs::hard_link(&pinned, &model)?;
    let selection = EngineSelection {
        executable: input("UTTERLANE_TEST_CRISPASR"),
        model: model.clone(),
        language: Some("en".into()),
        resources: Default::default(),
    };
    let policy = Settings::default().retention_policy();
    let jobs = JobStore::open(root.path())?;
    let job = jobs.enqueue_file_with_retention(&source, &selection, policy)?;
    let plain = jobs.run_with_retention(&job.id, &Vocabulary::new(&[]).unwrap(), policy)?;
    assert!(!plain.raw.is_empty());
    assert!(jobs.speaker_labels(&job.id, &plain)?.is_none());
    local_asr::resident::shutdown();
    // Remove only the test-owned hard link. The original model remains available by its real path.
    fs::remove_file(model)?;
    let restarted = JobStore::open(root.path())?;
    let timing = root.path().join("transcription-jobs").join(&job.id).join("retention-v1/import-timing.json");
    let evidence = fs::read(&timing)?;
    let speaker = input("UTTERLANE_TEST_SPEAKER_GGUF");
    fs::write(&timing, b"{truncated")?;
    assert!(restarted.run_speaker_labels(&job.id, &speaker, &plain).is_err());
    assert_eq!(restarted.result(&job.id)?, Some(plain.clone()));
    assert!(restarted.speaker_labels(&job.id, &plain)?.is_none());
    let mut collapsed: serde_json::Value = serde_json::from_slice(&evidence)?;
    for word in collapsed["words"].as_array_mut().unwrap() {
        word[0] = 0.into();
    }
    fs::write(&timing, serde_json::to_vec(&collapsed)?)?;
    assert!(restarted.run_speaker_labels(&job.id, &speaker, &plain).is_err());
    assert_eq!(restarted.result(&job.id)?, Some(plain.clone()));
    fs::write(&timing, evidence)?;
    let labels = restarted.run_speaker_labels(&job.id, &speaker, &plain)?;
    assert!(labels.iter().filter_map(|segment| segment.speaker).collect::<std::collections::BTreeSet<_>>().len() >= 2);
    assert_eq!(restarted.speaker_labels(&job.id, &plain)?, Some(labels));
    assert_eq!(restarted.result(&job.id)?, Some(plain));
    assert_eq!(fs::read(source)?, original);
    restarted.delete_transcript(&job.id)?;
    assert!(!timing.exists());
    Ok(())
}

#[test]
#[ignore = "run in a private bundle without a codec helper, with the pinned speech and speaker models"]
fn labels_a_short_wav_only_import_with_the_controller_background_gate() -> io::Result<()> {
    assert!(!local_asr::media::worker_available()?);
    let root = tempfile::tempdir()?;
    let source = root.path().join("two-excerpts.wav");
    let pcm = approved_two_voice_pcm()?;
    let mut wav = include_bytes!("fixtures/jfk-inaugural-1961-ask-what.wav")[..44].to_vec();
    wav[4..8].copy_from_slice(&(pcm.len() as u32 + 36).to_le_bytes());
    wav[40..44].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend(pcm);
    fs::write(&source, wav)?;
    label_after_removing_the_speech_model(root.path(), &source, 0)
}

#[test]
#[ignore = "requires a native FFmpeg bundle, pinned models, and the approved public multi-speaker fixture"]
fn labels_a_compressed_import_beyond_the_legacy_five_minute_limit() -> io::Result<()> {
    assert!(local_asr::media::worker_available()?);
    let root = tempfile::tempdir()?;
    let source = root.path().join("late-voices.m4a");
    let pcm = approved_two_voice_pcm()?;
    let mut output = fs::File::create_new(&source)?;
    local_asr::media::encode_m4a(&mut output, 16_000, 1, |sink| {
        let second = [0; 32_000];
        for _ in 0..303 {
            sink.write_all(&second)?;
        }
        sink.write_all(&pcm)
    })?;
    drop(output);
    label_after_removing_the_speech_model(root.path(), &source, 300_000)
}

fn approved_two_voice_pcm() -> io::Result<Vec<u8>> {
    let wav = fs::read(input("UTTERLANE_TEST_SPEAKERS_WAV"))?;
    assert_eq!(format!("{:x}", Sha256::digest(&wav)), "89df66bf07244cdb967d5dea8c944f0920bc0ade2bb429a9c602947ea102784c");
    let data = wav.windows(4).position(|bytes| bytes == b"data").unwrap() + 8;
    let mut pcm = wav[data + 520_000..data + 664_000].to_vec();
    pcm.extend([0; 54_400]);
    pcm.extend_from_slice(&wav[data + 880_000..]);
    Ok(pcm)
}

#[test]
#[ignore = "requires a private native CrispASR bundle and pinned local speech and speaker models"]
fn fresh_native_import_relabels_from_scratch() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let source = root.path().join("fresh-relabel.wav");
    let pcm = approved_two_voice_pcm()?;
    let mut wav = include_bytes!("fixtures/jfk-inaugural-1961-ask-what.wav")[..44].to_vec();
    wav[4..8].copy_from_slice(&(pcm.len() as u32 + 36).to_le_bytes());
    wav[40..44].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend(pcm);
    fs::write(&source, &wav)?;
    let selection = EngineSelection {
        executable: input("UTTERLANE_TEST_CRISPASR"),
        model: input("UTTERLANE_TEST_GGUF"),
        language: Some("en".into()),
        resources: Default::default(),
    };
    let policy = Settings::default().retention_policy();
    let store = JobStore::open(root.path())?;
    let words = Vocabulary::new(&[]).unwrap();
    let old = store.enqueue_file_with_retention(&source, &selection, policy)?;
    let prior = store.run_with_retention(&old.id, &words, policy)?;
    assert!(store.speaker_labels(&old.id, &prior)?.is_none());
    let model = input("UTTERLANE_TEST_SPEAKER_GGUF");
    let fresh = store.enqueue_import_relabel(&old.id, Some(&selection), policy, &model)?
        .expect("an import without a word clock enqueues a separate result");
    assert_ne!(old.id, fresh.id);
    assert!(store.result(&fresh.id)?.is_none());
    local_asr::resident::enable();
    let jobs = store.clone().with_background_gate(Arc::new(AtomicBool::new(false)), true);
    let start = Instant::now();
    let raw = jobs.run_with_retention(&fresh.id, &words, policy)?;
    let recognition = start.elapsed();
    local_asr::resident::shutdown();
    assert!(store.enqueue_import_relabel(&fresh.id, None, policy, &model)?.is_none());
    let start = Instant::now();
    let labels = store.run_speaker_labels(&fresh.id, &model, &raw)?;
    let elapsed = start.elapsed();
    assert_eq!(labels.iter().filter_map(|s| s.speaker).collect::<std::collections::BTreeSet<_>>().len(), 2);
    assert_eq!(store.speaker_labels(&fresh.id, &raw)?, Some(labels.clone()));
    assert_eq!(store.result(&old.id)?, Some(prior));
    assert_eq!(store.result(&fresh.id)?, Some(raw.clone()));
    assert_eq!(fs::read(source)?, wav);
    eprintln!("fresh native import: ASR {recognition:.3?}; V2 label-only {elapsed:.3?}; {} spans", labels.len());
    #[cfg(feature = "speaker-cli-oracle")]
    {
        let start = Instant::now();
        let reference = store.run_legacy_speaker_oracle(&fresh.id, &model, &raw);
        eprintln!("legacy import oracle: {:.3?}; {:?}", start.elapsed(), reference.as_ref().map(Vec::len));
        assert_eq!(store.speaker_labels(&fresh.id, &raw)?, Some(labels));
    }
    Ok(())
}

#[test]
#[ignore = "requires a pinned native speaker bundle; compares the same child protocol with and without the V2 adapter"]
fn native_speaker_adapter_processing_cost() -> io::Result<()> {
    use local_asr::speaker_stream::{SpeakerStream, bundled_speaker_stream};
    use utterlane_desktop::live_speakers::backend::{Factory, selected};

    let model = input("UTTERLANE_TEST_SPEAKER_GGUF");
    let bytes = approved_two_voice_pcm()?;
    let pcm: Vec<_> = bytes.chunks_exact(2).map(|p| i16::from_le_bytes([p[0], p[1]])).collect();
    let mut expected = None;
    for adapted in [false, true, true, false] {
        let cancel = Cancellation::default();
        let start = Instant::now();
        let (load, process, rows) = if adapted {
            let mut session = selected().unwrap().start(&model, cancel)?;
            let load = start.elapsed();
            let started = Instant::now();
            let mut rows = Vec::new();
            for block in pcm.chunks(12_800) {
                session.push(block)?;
                rows.extend(session.poll());
            }
            session.finish()?;
            rows.extend(session.poll());
            (load, started.elapsed(), rows)
        } else {
            let mut stream = SpeakerStream::open(&bundled_speaker_stream().unwrap(), &model, cancel)?;
            let load = start.elapsed();
            let started = Instant::now();
            let mut rows = Vec::new();
            for block in pcm.chunks(12_800) {
                rows.extend(stream.push(block)?);
            }
            rows.extend(stream.push(&[])?);
            (load, started.elapsed(), rows)
        };
        assert!(!rows.is_empty());
        if let Some(expected) = &expected {
            assert_eq!(&rows, expected);
        } else {
            expected = Some(rows);
        }
        eprintln!("native adapter={adapted}: setup {load:.3?}; pushes and flush {process:.3?}");
    }
    Ok(())
}

fn label_after_removing_the_speech_model(root: &Path, source: &Path, minimum_start_ms: u64) -> io::Result<()> {
    let original = fs::read(source)?;
    local_asr::resident::enable();
    let model = root.join("selected.gguf");
    fs::hard_link(input("UTTERLANE_TEST_GGUF"), &model)?;
    let selection = EngineSelection {
        executable: input("UTTERLANE_TEST_CRISPASR"),
        model: model.clone(),
        language: Some("en".into()),
        resources: Default::default(),
    };
    let policy = Settings::default().retention_policy();
    let jobs = JobStore::open(root)?.with_background_gate(Arc::new(AtomicBool::new(false)), true);
    let job = jobs.enqueue_file_with_retention(source, &selection, policy)?;
    let started = Instant::now();
    let plain = jobs.run_with_retention(&job.id, &Vocabulary::new(&[]).unwrap(), policy)?;
    let plain_time = started.elapsed();
    local_asr::resident::shutdown();
    fs::remove_file(model)?;
    let jobs = JobStore::open(root)?;
    let labeling = Instant::now();
    let labels = jobs.run_speaker_labels(&job.id, &input("UTTERLANE_TEST_SPEAKER_GGUF"), &plain)?;
    assert!(labels.iter().all(|span| span.start_ms >= minimum_start_ms), "{labels:?}");
    assert_eq!(labels.iter().filter_map(|s| s.speaker).collect::<std::collections::BTreeSet<_>>().len(), 2, "{labels:?}");
    assert_eq!(jobs.speaker_labels(&job.id, &plain)?, Some(labels));
    assert_eq!(jobs.result(&job.id)?, Some(plain));
    assert_eq!(fs::read(source)?, original);
    eprintln!("Verified native label-only replay beyond {minimum_start_ms} ms: plain {plain_time:.2?}, labels {:.2?}.", labeling.elapsed());
    Ok(())
}
