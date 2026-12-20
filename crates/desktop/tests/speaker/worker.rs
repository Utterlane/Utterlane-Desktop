use super::*;
use capture_store::PcmFormat;
use std::process::Command;

#[test]
fn completed_managed_job_never_resurrects_expired_text_from_a_legacy_filename() {
    use crate::retention;
    let temp = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(temp.path()).unwrap();
    let selection = EngineSelection {
        executable: temp.path().join("missing.exe"),
        model: temp.path().join("missing.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = jobs.enqueue_take("expired", &selection).unwrap();
    let result = JobResult {
        raw: "original".into(),
        corrected: "corrected".into(),
        recovery_warning: None,
    };
    let policy = Settings::default().retention_policy();
    retention::publish_result(temp.path(), &job.id, policy, 100, &result).unwrap();
    assert_eq!(jobs.get(&job.id).unwrap().status, JobStatus::Completed);
    let dir = jobs.directory(&job.id).unwrap();
    fs::write(
        dir.join("result.json"),
        serde_json::to_vec(&result).unwrap(),
    )
    .unwrap();
    assert_eq!(jobs.result(&job.id).unwrap(), None);
    let err = jobs
        .run(&job.id, &Vocabulary::new(&[]).unwrap())
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
}

#[test]
fn only_the_speaker_lock_owner_can_clean_interrupted_speaker_exports() {
    let temp = tempfile::tempdir().unwrap();
    let jobs = JobStore::open(temp.path()).unwrap();
    let selection = EngineSelection {
        executable: temp.path().join("absent.exe"),
        model: temp.path().join("absent.gguf"),
        language: None,
        resources: Default::default(),
    };
    let job = jobs.enqueue_take("test", &selection).unwrap();
    let private = jobs.directory(&job.id).unwrap();
    let work = private.join("speaker-work");
    private_directory(&work).unwrap();
    fs::write(work.join("pass-0123456789ab.wav"), b"interrupted temporary").unwrap();
    fs::write(work.join("unrelated.wav"), b"unrelated").unwrap();
    let lock = lock_worker(&private, "speaker.lock").unwrap();
    jobs.scan().unwrap();
    assert!(work.join("pass-0123456789ab.wav").exists());
    let empty = JobResult {
        raw: String::new(),
        corrected: String::new(),
        recovery_warning: None,
    };
    assert_eq!(
        jobs.run_speaker_labels(&job.id, &selection.model, &empty)
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    drop(lock);
    jobs.scan().unwrap();
    assert!(!work.join("pass-0123456789ab.wav").exists());
    assert_eq!(fs::read(work.join("unrelated.wav")).unwrap(), b"unrelated");
}

fn speaker_fixture(root: &Path) -> (EngineSelection, ModelArtifact) {
    let executable = root.join(format!("fixture{}", std::env::consts::EXE_SUFFIX));
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "--crate-name", "speaker_fixture"])
            .arg(Path::new(file!()).with_file_name("fixture_cli.rs"))
            .arg("-o")
            .arg(&executable)
            .status()
            .unwrap()
            .success()
    );
    let model = root.join("test.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let artifact = ModelArtifact {
        id: "fixture",
        name: "Fixture",
        family: "fixture",
        family_name: "Fixture",
        quant: "q4_k",
        kind: ModelKind::Speaker,
        filename: "test.gguf",
        url: "",
        repo_id: "fixture/repo",
        revision: "0123456789abcdef0123456789abcdef01234567",
        bytes: 4,
        sha256: "b83633aa785344791618f2fddf131b010ea04912a60430760b070bad293f65bd",
        license: "test",
        ram_mib: Some(1),
        ram_measured: false,
        guidance: None,
    };
    let selection = EngineSelection {
        executable,
        model,
        language: None,
        resources: Default::default(),
    };
    (selection, artifact)
}

#[test]
fn import_without_timing_relabels_a_fresh_result_instead_of_the_old_words() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _) = speaker_fixture(&root);
    let capture = Store::open(&root).unwrap();
    let mut recording = capture.start("import", PcmFormat { sample_rate: 16_000, channels: 1 }).unwrap();
    recording.append_pcm(&[1, 2, 3]).unwrap();
    drop(recording);
    let audio = root.join("original.wav");
    capture.recover("import").unwrap().write_wav(&mut File::create(&audio).unwrap()).unwrap();
    let original_bytes = fs::read(&audio).unwrap();
    let store = JobStore::open(&root).unwrap();
    let policy = Settings::default().retention_policy();
    let old = store.enqueue_file_with_retention(&audio, &selection, policy).unwrap();
    let old_text = JobResult { raw: "Earlier words".into(), corrected: "Earlier words".into(), recovery_warning: None };
    retention::publish_result(&root, &old.id, policy, unix_now().unwrap(), &old_text).unwrap();

    let fresh = store.enqueue_import_relabel(&old.id, Some(&selection), policy, &selection.model).unwrap().unwrap();
    assert_ne!(fresh.id, old.id);
    assert_eq!(fresh.source, old.source);
    let resumed = store.enqueue_import_relabel(&old.id, Some(&selection), policy, &selection.model).unwrap().unwrap();
    assert_eq!(resumed.id, fresh.id, "replaying a handoff must not create another import");
    let store = JobStore::open(&root).unwrap();
    assert_eq!(store.import_relabel_model(&fresh.id).unwrap(), Some(selection.model.clone()));
    assert!(store.result(&fresh.id).unwrap().is_none());
    let result = store.run_with_retention(&fresh.id, &Vocabulary::new(&[]).unwrap(), policy).unwrap();
    assert_eq!(result.raw, "Bonjour. 世界。");
    let error = store.run_speaker_labels(&fresh.id, &selection.model, &result).unwrap_err();
    assert!(error.to_string().contains("verified word timing"), "{error}");
    assert_eq!(store.result(&old.id).unwrap(), Some(old_text.clone()));
    assert_eq!(store.result(&fresh.id).unwrap(), Some(result));
    assert_eq!(fs::read(&audio).unwrap(), original_bytes);
    let new_request = SpeakerIntent::Manual {
        model: selection.model.clone(), selection: Some(selection.clone()), policy,
    };
    store.save_speaker_intent(&old.id, &new_request).unwrap();
    let requested = store.enqueue_import_relabel(&old.id, Some(&selection), policy, &selection.model).unwrap().unwrap();
    assert_ne!(requested.id, fresh.id, "a later explicit request must be able to use a new clock");
    store.finish_speaker_intent(&old.id).unwrap();

    let backup = root.join("prior-original.wav");
    fs::rename(&audio, &backup).unwrap();
    fs::copy(&backup, &audio).unwrap();
    assert!(store.enqueue_import_relabel(&old.id, Some(&selection), policy, &selection.model).is_err());
    assert_eq!(store.result(&old.id).unwrap(), Some(old_text));
}

#[test]
fn untimed_take_queues_fresh_recognition_without_rewriting_the_original() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _) = speaker_fixture(&root);
    let capture = Store::open(&root).unwrap();
    let mut recording = capture.start("untimed", PcmFormat { sample_rate: 16_000, channels: 1 }).unwrap();
    recording.append_pcm(&[1, 2, 3]).unwrap();
    recording.finish().unwrap();
    let source = SpeakerSource::read(&root, "untimed").unwrap();
    let store = JobStore::open(&root).unwrap();
    let policy = Settings::default().retention_policy();
    let old = store.enqueue_take("untimed", &selection).unwrap();
    let old_text = JobResult { raw: "Earlier words".into(), corrected: "Earlier words".into(), recovery_warning: None };
    fs::write(store.directory(&old.id).unwrap().join("result.json"), serde_json::to_vec(&old_text).unwrap()).unwrap();

    let fresh = store.enqueue_import_relabel(&old.id, Some(&selection), policy, &selection.model).unwrap().expect("an untimed take must queue a fresh job");
    assert_ne!(fresh.id, old.id);
    assert_eq!(store.import_relabel_model(&fresh.id).unwrap(), Some(selection.model.clone()));
    let result = store.run(&fresh.id, &Vocabulary::new(&[]).unwrap()).unwrap();
    assert_eq!(result.raw, "Bonjour. 世界。");
    let error = store.run_speaker_labels(&fresh.id, &selection.model, &result).unwrap_err();
    assert!(error.to_string().contains("verified word timing"), "{error}");
    assert_eq!(store.result(&old.id).unwrap(), Some(old_text));
    source.check(&root, "untimed").unwrap();
}

#[test]
fn abruptly_exiting_speaker_child_reports_a_protocol_failure() {
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, _) = speaker_fixture(&root);
    let mut child = local_asr::speaker_stream::SpeakerStream::open(
        &selection.executable, &selection.model, Cancellation::default(),
    ).unwrap();
    assert!(child.push(&[0; 160]).unwrap().is_empty());
    assert_eq!(child.push(&[0; 160]).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn automatic_wav_replay_does_not_publish_legacy_labels_for_replaced_audio() {
    use crate::live_speakers::LiveSpeakerResult;

    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    let (selection, artifact) = speaker_fixture(&root);
    let capture = Store::open(&root).unwrap();
    let jobs = JobStore::open(&root).unwrap();
    let policy = Settings::default().retention_policy();
    for take in ["stable", "replaced-journal", "replaced-part"] {
        let mut recorder = capture
            .start(
                take,
                PcmFormat {
                    sample_rate: 16_000,
                    channels: 1,
                },
            )
            .unwrap();
        recorder.append_pcm(&[1, 2, 3]).unwrap();
        recorder.finish().unwrap();
        let before = SpeakerSource::read(&root, take).unwrap();
        let changed = take != "stable";
        if changed {
            let path = if take.ends_with("journal") {
                crate::recording::tracks::release::journal_path(&root, take)
            } else {
                capture_store::part_files(&root, take)
                    .unwrap()
                    .pop()
                    .unwrap()
            };
            fs::write(
                root.join("replace-audio-path"),
                path.strip_prefix(&root).unwrap().to_str().unwrap(),
            )
            .unwrap();
        }
        let job = jobs
            .enqueue_streamed_take(take, &selection, policy, None, true)
            .unwrap();
        let automatic = LiveSpeakerResult::without_worker_for_test(&job.id);
        let plain = jobs
            .clone()
            .with_live_speaker_proof(automatic.proof())
            .run(&job.id, &Vocabulary::new(&[]).unwrap())
            .unwrap();
        assert_eq!(plain.raw, "Bonjour. 世界。");
        assert_eq!(jobs.result(&job.id).unwrap(), Some(plain.clone()));
        assert_eq!(SpeakerSource::read(&root, take).unwrap() != before, changed);
        assert!(!root.join("replace-audio-path").exists());
        let labeled = jobs.label_with_artifact(
            &job.id,
            &selection.model,
            &plain,
            &artifact,
            Some(automatic),
            true,
        );
        if changed {
            let error = labeled.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(error.to_string().contains("audio changed"), "{error}");
            assert!(jobs.speaker_labels(&job.id, &plain).unwrap().is_none());
            assert!(
                !jobs
                    .directory(&job.id)
                    .unwrap()
                    .join("speaker-work")
                    .exists()
            );
        } else {
            let labels = labeled.unwrap();
            assert_eq!(labels.len(), 2);
            assert_eq!(jobs.speaker_labels(&job.id, &plain).unwrap(), Some(labels));
        }
        assert_eq!(jobs.result(&job.id).unwrap(), Some(plain));
    }
}

#[test]
fn speaker_worker_only_enriches_its_published_raw_words_and_preserves_both_inputs_on_failure() {
    let sandbox = tempfile::tempdir().unwrap();
    let canonical = sandbox.path().canonicalize().unwrap();
    let root = canonical.as_path();
    let (config, speaker) = speaker_fixture(root);
    let model = config.model.clone();
    let captures = Store::open(root).unwrap();
    let mut recorder = captures
        .start(
            "meeting",
            PcmFormat {
                sample_rate: 16000,
                channels: 1,
            },
        )
        .unwrap();
    recorder.append_pcm(&[1, 2, 3]).unwrap();
    drop(recorder); // Labeling must use the same verified prefix, even when a recording never finalized.
    let audio = root.join("original.wav");
    captures
        .recover("meeting")
        .unwrap()
        .write_wav(&mut File::create(&audio).unwrap())
        .unwrap();
    let journal = root.join("capture-meeting.ulc");
    let original_audio = fs::read(&audio).unwrap();
    let original_journal = fs::read(&journal).unwrap();
    let jobs = JobStore::open(root).unwrap();
    let imported = jobs.enqueue_file(&audio, &config).unwrap();
    let meeting = jobs.enqueue_take("meeting", &config).unwrap();
    for job in [&imported, &meeting] {
        let empty = JobResult {
            raw: "unpublished".into(),
            corrected: "unpublished".into(),
            recovery_warning: None,
        };
        assert!(jobs.run_speaker_labels(&job.id, &model, &empty).is_err());
        let result = jobs
            .run(
                &job.id,
                &Vocabulary::new(&[("Bonjour".into(), "Corrected".into())]).unwrap(),
            )
            .unwrap();
        assert_ne!(result.corrected, result.raw);
        let dir = jobs.directory(&job.id).unwrap();
        let result_bytes = fs::read(dir.join("result.json")).unwrap();
        let labels = || jobs.label_with_artifact(&job.id, &model, &result, &speaker, None, true);
        assert!(jobs.speaker_labels(&job.id, &result).unwrap().is_none());
        // The real entry rejects this synthetic model even though it has a GGUF header.
        assert!(
            jobs.spawn_speaker_labels(&job.id, model.clone(), result.clone())
                .unwrap()
                .join()
                .unwrap()
                .is_err()
        );
        fs::write(root.join("mismatch"), []).unwrap();
        let mismatch = labels().unwrap_err();
        assert!(
            mismatch
                .to_string()
                .contains("match the retained transcript"),
            "{mismatch}"
        );
        assert!(jobs.speaker_labels(&job.id, &result).unwrap().is_none());
        assert_eq!(fs::read(dir.join("result.json")).unwrap(), result_bytes);
        assert!(
            fs::read_dir(dir.join("speaker-work"))
                .unwrap()
                .next()
                .is_none()
        );
        fs::remove_file(root.join("mismatch")).unwrap();
        let core_lock = lock_job(&dir).unwrap();
        fs::write(dir.join("working.wav"), b"core-owned").unwrap();
        let got = labels().unwrap();
        drop(core_lock);
        assert_eq!(fs::read(dir.join("working.wav")).unwrap(), b"core-owned");
        assert_eq!(got.len(), 2);
        assert_eq!(
            (
                got[0].speaker,
                got[0].start_ms,
                got[0].end_ms,
                got[0].text.as_str()
            ),
            (Some(1), 0, 100, "Bonjour.")
        );
        assert_eq!((got[1].speaker, got[1].text.as_str()), (None, "世界。"));
        assert_eq!(jobs.speaker_labels(&job.id, &result).unwrap().unwrap(), got);
        assert!(jobs.speaker_labels(&job.id, &empty).is_err());
        assert_eq!(
            jobs.run_speaker_labels(&job.id, &root.join("missing.gguf"), &result)
                .unwrap(),
            got
        );
        assert!(
            !fs::read_to_string(dir.join("speaker-labels.json"))
                .unwrap()
                .contains("Bonjour")
        );
        assert_eq!(fs::read(dir.join("result.json")).unwrap(), result_bytes);
        assert_eq!(fs::read(&audio).unwrap(), original_audio);
        assert_eq!(fs::read(&journal).unwrap(), original_journal);
    }
    // Consent is recorded before work starts; neither a restart nor a broader worker preference may resurrect disabled text.
    let default_policy = Settings::default().retention_policy();
    let mut transient = default_policy;
    transient.text = None;
    let forgotten = jobs
        .enqueue_file_with_retention(&audio, &config, transient)
        .unwrap();
    let reopened = JobStore::open(root).unwrap();
    let immediate = reopened
        .spawn_with_retention(&forgotten.id, Vocabulary::new(&[]).unwrap(), default_policy)
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(immediate.raw, "Bonjour. 世界。");
    assert_eq!(
        reopened.get(&forgotten.id).unwrap().status,
        JobStatus::Completed
    );
    assert!(reopened.result(&forgotten.id).unwrap().is_none());
    assert!(
        !jobs
            .directory(&forgotten.id)
            .unwrap()
            .join("result.json")
            .exists()
    );
    assert_eq!(
        reopened
            .run(&forgotten.id, &Vocabulary::new(&[]).unwrap())
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );

    // A managed retry after core model failure has both its source and its original retention decision.
    let missing = EngineSelection {
        executable: root.join("absent.exe"),
        ..config.clone()
    };
    let managed = jobs
        .enqueue_file_with_retention(&audio, &missing, default_policy)
        .unwrap();
    let vocabulary = Vocabulary::new(&[]).unwrap();
    assert!(jobs.run(&managed.id, &vocabulary).is_err());
    assert_eq!(jobs.get(&managed.id).unwrap().status, JobStatus::Pending);
    jobs.reselect(&managed.id, &config).unwrap();
    let result = jobs.run(&managed.id, &vocabulary).unwrap();
    assert_eq!(jobs.result(&managed.id).unwrap(), Some(result.clone()));
    assert!(
        !jobs
            .directory(&managed.id)
            .unwrap()
            .join("result.json")
            .exists()
    );

    // Simulate interruption after publication of the first text but before the completion marker. A retry must return the same text that History will read.
    let interrupted = jobs
        .enqueue_file_with_retention(&audio, &config, default_policy)
        .unwrap();
    let original = JobResult {
        raw: "First pass".into(),
        corrected: "First pass".into(),
        recovery_warning: None,
    };
    retention::publish_result(
        root,
        &interrupted.id,
        default_policy,
        unix_now().unwrap(),
        &original,
    )
    .unwrap();
    fs::remove_file(
        jobs.directory(&interrupted.id)
            .unwrap()
            .join("retention-v1")
            .join("completed"),
    )
    .unwrap();
    assert_eq!(jobs.run(&interrupted.id, &vocabulary).unwrap(), original);
    assert_eq!(jobs.result(&interrupted.id).unwrap(), Some(original));
    let got = jobs
        .label_with_artifact(&managed.id, &model, &result, &speaker, None, true)
        .unwrap();
    assert_eq!(
        jobs.speaker_labels(&managed.id, &result).unwrap(),
        Some(got)
    );
    retention::expire(root, &managed.id, u64::MAX).unwrap();
    assert!(jobs.speaker_labels(&managed.id, &result).unwrap().is_none());
    assert!(
        !jobs
            .directory(&managed.id)
            .unwrap()
            .join("speaker-labels.json")
            .exists()
    );

    let changed = jobs.enqueue_file(&audio, &config).unwrap();
    let result = jobs.run(&changed.id, &vocabulary).unwrap();
    let mut other_audio = original_audio.clone();
    other_audio.extend_from_slice(b"changed external file");
    fs::write(&audio, &other_audio).unwrap();
    let error = jobs
        .label_with_artifact(&changed.id, &model, &result, &speaker, None, true)
        .unwrap_err();
    assert!(error.to_string().contains("changed"), "{error}");
    assert!(jobs.speaker_labels(&changed.id, &result).unwrap().is_none());
    assert_eq!(jobs.result(&changed.id).unwrap().unwrap(), result);
    assert_eq!(fs::read(&audio).unwrap(), other_audio);

    // Statistics should not require keeping the original recording. Three interleaved channels here make one frame.
    let mut timed = captures
        .start(
            "dictation-timed",
            PcmFormat {
                sample_rate: 16_000,
                channels: 3,
            },
        )
        .unwrap();
    timed.append_pcm(&[1, 2, 3]).unwrap();
    timed.finish().unwrap();
    let timed_job = jobs
        .enqueue_take_with_retention("dictation-timed", &config, default_policy)
        .unwrap();
    let plain = jobs.run(&timed_job.id, &vocabulary).unwrap();
    crate::recording::discard(root, "dictation-timed").unwrap();
    let reopened = JobStore::open(root).unwrap();
    assert_eq!(
        reopened.get(&timed_job.id).unwrap().recorded_duration,
        Some(std::time::Duration::from_nanos(62_500))
    );
    assert_eq!(reopened.get(&imported.id).unwrap().recorded_duration, None);
    let labels = reopened.run_single_speaker_labels(&timed_job.id, &plain).unwrap();
    assert_eq!(labels.len(), 1);
    assert_eq!((labels[0].start_ms, labels[0].end_ms, labels[0].speaker), (0, 1, Some(1)));
    assert_eq!(labels[0].text, plain.raw);
    assert_eq!(reopened.speaker_labels(&timed_job.id, &plain).unwrap(), Some(labels));
    assert_eq!(reopened.result(&timed_job.id).unwrap(), Some(plain));
}

fn segmented_words(raw: &str, starts: &[u64]) -> Vec<SegmentedSpeakerWord> {
    let pieces: Vec<_> = raw.split_whitespace().collect();
    assert_eq!(pieces.len(), starts.len(), "timeline fixture words");
    pieces
        .into_iter()
        .zip(starts)
        .enumerate()
        .map(|(index, (text, &start_ms))| SegmentedSpeakerWord {
            start_ms,
            text: if index == 0 {
                text.to_owned()
            } else {
                format!(" {text}")
            },
        })
        .collect()
}

fn segmented_session(
    origin_ms: u64,
    end_ms: u64,
    spans: Vec<SpeakerSegment>,
) -> SegmentedSpeakerSession {
    SegmentedSpeakerSession {
        origin_ms,
        end_ms: Some(end_ms),
        spans,
    }
}

#[test]
fn segmented_live_labels_never_retroactively_label_earlier_or_unlabelled_words() {
    let raw = "earlier words hello middle later trailing";
    let timeline = segmented_words(raw, &[100, 500, 10_000, 20_000, 42_000, 50_000]);
    let session_one = vec![SpeakerSegment {
        start_ms: 10_000,
        end_ms: 10_500,
        speaker: Some(1),
        text: "hello".into(),
    }];
    let session_two = vec![SpeakerSegment {
        start_ms: 42_000,
        end_ms: 43_000,
        speaker: Some(2),
        text: "later".into(),
    }];
    let segments = merge_segmented_speaker_spans(
        raw,
        vec![
            segmented_session(0, 20_000, session_one.clone()),
            segmented_session(40_000, 60_000, session_two.clone()),
        ],
        Some(60_000),
        &timeline,
    )
    .unwrap();
    let summary: Vec<_> = segments
        .iter()
        .map(|segment| (segment.speaker, segment.text.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            (None, "earlier words"),
            (Some(1), "hello"),
            (None, "middle"),
            (Some(2), "later"),
            (None, "trailing"),
        ]
    );
    // The first labelled span starts only at the switch instant; earlier text is a gap.
    assert!(segments[0].start_ms == 0 && segments[0].end_ms <= 10_000);
    assert_eq!(segments.iter().filter(|s| s.speaker.is_some()).count(), 2);
    // Monotonic timestamps and exact plain-text reconstruction are required by the receipt.
    for pair in segments.windows(2) {
        assert!(pair[0].start_ms <= pair[1].start_ms);
    }
    let receipt = SpeakerReceipt::from_segments("take-segmented", &segments);
    assert_eq!(
        receipt.restore("take-segmented", raw).unwrap(),
        segments
    );
    // A session whose words do not match the retained plain text is dropped
    // rather than guessing or reassigning earlier words.
    let unrelated = "unrelated transcript";
    assert!(
        merge_segmented_speaker_spans(
            unrelated,
            vec![segmented_session(0, 20_000, session_one)],
            None,
            &segmented_words(unrelated, &[100, 500])
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn segmented_merge_anchors_repeated_phrases_and_divergence_to_session_intervals() {
    let span = |text: &str, speaker: u8, start_ms: u64, end_ms: u64| SpeakerSegment {
        start_ms,
        end_ms,
        speaker: Some(speaker),
        text: text.into(),
    };
    let raw = "first hello gap hello last";
    let timeline = segmented_words(raw, &[100, 1_000, 2_000, 6_000, 7_000]);
    let segments = merge_segmented_speaker_spans(
        raw,
        vec![
            segmented_session(500, 1_500, vec![span("hello", 1, 1_000, 1_400)]),
            segmented_session(5_500, 6_500, vec![span("hello", 2, 6_000, 6_400)]),
        ],
        Some(8_000),
        &timeline,
    )
    .unwrap();
    assert_eq!(
        segments
            .iter()
            .filter_map(|segment| segment.speaker.map(|speaker| (speaker, segment.text.as_str())))
            .collect::<Vec<_>>(),
        vec![(1, "hello"), (2, "hello")]
    );
    // A unique word outside the session's time interval cannot be claimed.
    let outside = merge_segmented_speaker_spans(
        raw,
        vec![segmented_session(5_000, 6_000, vec![span("first", 1, 5_000, 5_100)])],
        Some(8_000),
        &timeline,
    )
    .unwrap();
    assert!(outside.is_empty());
    // When final words place the phrase outside the live session's interval,
    // the session is dropped rather than matched by text alone.
    let diverged = merge_segmented_speaker_spans(
        "hello final",
        vec![segmented_session(0, 1_000, vec![span("hello", 1, 100, 400)])],
        Some(6_000),
        &segmented_words("hello final", &[5_000, 5_500]),
    )
    .unwrap();
    assert!(diverged.is_empty());
    // A transcript clock that does not reconstruct the retained text cannot
    // authorize any alignment.
    let unverified = merge_segmented_speaker_spans(
        raw,
        vec![segmented_session(500, 1_500, vec![span("hello", 1, 1_000, 1_400)])],
        Some(8_000),
        &segmented_words("first hello gap", &[100, 1_000, 2_000]),
    )
    .unwrap();
    assert!(unverified.is_empty());
}

#[test]
fn segmented_merge_drops_ambiguous_repeats_and_substring_matches() {
    let span = |text: &str, speaker: u8, start_ms: u64, end_ms: u64| SpeakerSegment {
        start_ms,
        end_ms,
        speaker: Some(speaker),
        text: text.into(),
    };
    // A repeated word within one session interval cannot be assigned by guessing.
    let ambiguous = merge_segmented_speaker_spans(
        "hello hello",
        vec![segmented_session(0, 3_000, vec![span("hello", 1, 1_000, 1_400)])],
        Some(3_000),
        &segmented_words("hello hello", &[1_000, 2_000]),
    )
    .unwrap();
    assert!(ambiguous.iter().all(|segment| segment.speaker.is_none()));
    // A substring inside a longer word is not a valid transcript match.
    let substring = merge_segmented_speaker_spans(
        "theater",
        vec![segmented_session(0, 1_000, vec![span("the", 1, 200, 400)])],
        Some(1_000),
        &segmented_words("theater", &[200]),
    )
    .unwrap();
    assert!(substring.is_empty());
    // An affected session is dropped without discarding a valid earlier session.
    let raw = "first hello gap hello last";
    let timeline = segmented_words(raw, &[100, 1_000, 2_000, 5_000, 6_000]);
    let segments = merge_segmented_speaker_spans(
        raw,
        vec![
            segmented_session(0, 600, vec![span("first", 1, 100, 400)]),
            // Both repeated occurrences lie in this session's interval.
            segmented_session(500, 6_000, vec![span("hello", 2, 5_000, 5_500)]),
        ],
        Some(9_000),
        &timeline,
    )
    .unwrap();
    assert_eq!(
        segments.iter().filter_map(|segment| segment.speaker).collect::<Vec<_>>(),
        vec![1]
    );
    assert!(
        segments
            .iter()
            .any(|segment| segment.speaker.is_none()
                && segment.text == "hello gap hello last")
    );
    let receipt = SpeakerReceipt::from_segments("take-repeated", &segments);
    assert_eq!(receipt.restore("take-repeated", raw).unwrap(), segments);
    // Apostrophe contractions are one word, not a boundary for a substring prefix.
    let contraction = merge_segmented_speaker_spans(
        "don't stop",
        vec![segmented_session(0, 1_000, vec![span("don", 1, 100, 300)])],
        Some(1_000),
        &segmented_words("don't stop", &[100, 500]),
    )
    .unwrap();
    assert!(contraction.is_empty());
    let contracted = merge_segmented_speaker_spans(
        "don't stop",
        vec![segmented_session(0, 1_000, vec![span("don't", 1, 100, 300)])],
        Some(1_000),
        &segmented_words("don't stop", &[100, 500]),
    )
    .unwrap();
    assert_eq!(contracted.len(), 2);
    assert_eq!(contracted[0].speaker, Some(1));
    assert_eq!(contracted[0].text, "don't");
    // A later session with a unique phrase can still be placed after a dropped
    // session; its earlier mismatched text remains unlabelled.
    let skipped_raw = "alpha missing gamma later omega";
    let skipped = merge_segmented_speaker_spans(
        skipped_raw,
        vec![
            segmented_session(0, 500, vec![span("not in transcript", 1, 100, 400)]),
            segmented_session(4_500, 6_000, vec![span("later", 2, 5_000, 5_500)]),
        ],
        Some(8_000),
        &segmented_words(skipped_raw, &[100, 1_000, 2_000, 5_000, 6_000]),
    )
    .unwrap();
    assert_eq!(
        skipped.iter().filter_map(|segment| segment.speaker).collect::<Vec<_>>(),
        vec![2]
    );
    assert!(
        skipped
            .iter()
            .any(|segment| segment.speaker.is_none()
                && segment.text == "alpha missing gamma")
    );
    // A session that fails on its second span is dropped transactionally: its
    // first matched word must not be labelled by itself.
    let partial = merge_segmented_speaker_spans(
        "first second trailing",
        vec![segmented_session(
            0,
            3_000,
            vec![span("first", 1, 100, 400), span("absent", 1, 500, 900)],
        )],
        Some(3_000),
        &segmented_words("first second trailing", &[100, 500, 1_000]),
    )
    .unwrap();
    assert!(partial.is_empty());
}
