use super::*;
use utterlane_desktop::transcription::{EngineSelection, JobStatus};

fn selection(root: &Path) -> EngineSelection {
    EngineSelection {
        executable: root.join("unused.exe"),
        model: root.join("unused.gguf"),
        language: None,
        resources: Default::default(),
    }
}

#[test]
fn both_take_id_generations_use_actual_start_even_when_job_directory_is_newer() {
    let directory = tempfile::tempdir().unwrap();
    for (id, expected) in [
        ("notes-1711929600000000000", Some(1711929600000000000)),
        ("notes-v2-1711929600000000000", Some(1711929600000000000)),
        ("notes-v2-invalid", None),
    ] {
        // Test chronology independently of enrollment. A malformed legacy ID can be encountered when reading an existing job.
        let job = Job {
            id: format!("take-{id}"),
            source: JobSource::Take(id.into()),
            selection: selection(directory.path()),
            status: JobStatus::Completed,
            import_cancelled: false,
            retention: None,
            recorded_duration: None,
            import_duration: None,
            import_speaker_model: None,
            one_speaker: false,
            audio_parent: None,
        };
        fs::create_dir_all(directory.path().join("transcription-jobs").join(&job.id)).unwrap();
        assert_eq!(submission_nanos(directory.path(), &job), expected, "{id}");
    }
}

#[test]
fn session_statistics_refresh_even_on_a_retained_cache_hit_without_persisting_private_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let store = JobStore::open(root).unwrap();
    let private_job = store
        .enqueue_take("dictation-1711929600000000000", &selection(root))
        .unwrap();
    // An empty retained catalog represents the no-text/no-audio History choice.
    let entries: Arc<[Entry]> = Arc::default();
    let mut cache = ReadCache::default();
    let mut session = Arc::new(Activity::default());
    let mut snapshot = |session| {
        let request = ReadRequest::Statistics(entries.clone(), session);
        let update = request
            .answer(
                root,
                &store,
                &AtomicBool::new(false),
                |_| panic!("no clipboard"),
                &mut cache,
            )
            .unwrap();
        let Update::Statistics(stats) = update else {
            panic!("expected statistics");
        };
        stats
    };
    let original = snapshot(session.clone());
    observe_completion(
        &mut session,
        root,
        &private_job,
        &Default::default(),
        "private sample words",
    );
    let after = snapshot(session);
    assert_eq!(
        original
            .session
            .report(Period::All, today())
            .total
            .live_takes,
        0
    );
    let total = after.session.report(Period::All, today()).total;
    assert_eq!(
        (total.live_takes, total.writing_words, total.timed_takes),
        (1, 3, 0)
    );
    assert_eq!(
        after.retained.report(Period::All, today()).total.live_takes,
        0
    );
    assert!(store.result(&private_job.id).unwrap().is_none());
    assert_eq!(
        snapshot(Arc::default())
            .session
            .report(Period::All, today())
            .total
            .live_takes,
        0
    );
}
