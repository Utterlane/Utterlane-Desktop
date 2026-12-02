//! Opt-in Windows witness using the locally staged native codec and CrispASR bundles.
#![cfg(windows)]

use local_asr::Cancellation;
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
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
