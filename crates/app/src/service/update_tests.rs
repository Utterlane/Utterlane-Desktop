use super::*;
use sha2::{Digest, Sha256};
use std::sync::mpsc;

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn engine_exe_name() -> String {
    format!("crispasr{}", std::env::consts::EXE_SUFFIX)
}

fn write_engine(root: &Path, revision: char, version: &str) -> local_asr::engine::EngineIdentity {
    let crispasr = std::iter::repeat_n(revision, 40).collect::<String>();
    let ggml = std::iter::repeat_n('f', 40).collect::<String>();
    let id = local_asr::engine::derive_engine_id(&crispasr, &ggml).unwrap();
    fs::create_dir_all(root.join("crispasr")).unwrap();
    let data = format!("engine-{revision}").into_bytes();
    let rel = format!("crispasr/{}", engine_exe_name());
    fs::write(root.join(&rel), &data).unwrap();
    let identity = local_asr::engine::EngineIdentity {
        schema: 1,
        engine_id: id,
        version: version.to_string(),
        crispasr_revision: crispasr,
        ggml_revision: ggml,
        platform: local_asr::engine::current_platform().into(),
        min_app_version: "0.51.0".into(),
        files: vec![local_asr::engine::EngineFile {
            path: rel,
            bytes: data.len() as u64,
            sha256: sha256(&data),
            mode: None,
        }],
    };
    fs::write(
        root.join("engine.json"),
        serde_json::to_vec_pretty(&identity).unwrap(),
    )
    .unwrap();
    identity
}

fn staged_engine(root: &Path, revision: char) -> (PathBuf, local_asr::engine::EngineIdentity) {
    let staged = root.join("engines").join(format!(".staging-{revision}"));
    fs::create_dir_all(&staged).unwrap();
    let identity = write_engine(&staged, revision, "CrispASR 1.0");
    (staged, identity)
}

struct Harness {
    _dir: tempfile::TempDir,
    root: PathBuf,
    service: Service,
    ui: Receiver<Update>,
}

fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let workspace = AppData::open(&root).unwrap();
    fs::create_dir_all(root.join("engines")).unwrap();
    local_asr::engine::configure_managed_root(Some(&root.join("engines")));
    let (ui_tx, ui_rx) = mpsc::channel();
    let (tx, _inbox) = mpsc::channel();
    let (reader, _reader_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let service = Service {
        workspace,
        ui: ui_tx,
        tx,
        settings: Settings::default(),
        writable: true,
        jobs: None,
        recognition: local_asr::Cancellation::default(),
        mode: "Dictation".into(),
        inputs: vec![],
        list_inputs: || Ok(vec![]),
        list_playback: || Ok(vec![]),
        playback: vec![],
        active_preferences: None,
        speaker_model: None,
        job_speakers: BTreeMap::new(),
        active_speaker_notice: None,
        speaker_factory: None,
        live_speaker_reports: BTreeMap::new(),
        finishing_hud: BTreeSet::new(),
        label_queue: VecDeque::new(),
        label_worker: None,
        label_cancel: None,
        label_fixture: None,
        copy: |_| Ok(()),
        delivery: TakeDelivery::default(),
        meter: RecordingAwareness::default(),
        hourly_reminders: true,
        capture: None,
        interrupted_captures: BTreeMap::new(),
        interruption_recovery_ids: BTreeSet::new(),
        capture_error_cues: VecDeque::new(),
        stop_tail: None,
        capture_generation: 0,
        releasing_input: false,
        cue_playback_block: None,
        capture_ready: false,
        capture_route_lost: false,
        fixture_routes: VecDeque::new(),
        finalizer: None,
        finalizing: 0,
        saved_audio_drains: BTreeMap::new(),
        device_release_failed: false,
        takes: BTreeMap::new(),
        recovery: RecoveryList::default(),
        text_cache: None,
        recovery_reading: None,
        startup_complete: true,
        catalog: BTreeMap::new(),
        submission_order: BTreeSet::new(),
        history_entries: None,
        session_statistics: Arc::default(),
        managed: BTreeMap::new(),
        expiries: BTreeSet::new(),
        import_expiries: BTreeSet::new(),
        immediate: BTreeMap::new(),
        note_results: BTreeMap::new(),
        session_retries: BTreeMap::new(),
        retry_policies: BTreeMap::new(),
        reader,
        archiver: None,
        archive_shutdown: Default::default(),
        compressing: Default::default(),
        archiving: BTreeSet::new(),
        recovery_exports: BTreeSet::new(),
        release_keys: BTreeMap::new(),
        discarded_tracks: BTreeSet::new(),
        live_destinations: BTreeMap::new(),
        verified_plain: BTreeSet::new(),
        releasing: BTreeMap::new(),
        speakers_running: BTreeSet::new(),
        completed_tx,
        completed_rx,
        searches: BTreeMap::new(),
        waiting: VecDeque::new(),
        pending_imports: queue::PendingImports::default(),
        running: BTreeMap::new(),
        import_runs: BTreeMap::new(),
        session_speaker_labels: BTreeMap::new(),
        live_jobs: BTreeMap::new(),
        background_paused: Arc::new(AtomicBool::new(false)),
        failures: BTreeMap::new(),
        helpers: vec![],
        configuring: false,
        importing: None,
        reported_readiness: None,
    };
    Harness {
        _dir: dir,
        root,
        service,
        ui: ui_rx,
    }
}

fn drain_ui(ui: &Receiver<Update>) -> Vec<Update> {
    ui.try_iter().collect()
}

fn finished_result(ui: &Receiver<Update>, request_id: u64) -> Result<EngineSummary, EngineOperationError> {
    for update in ui.try_iter() {
        if let Update::EngineInstallFinished {
            request_id: received,
            result,
        } = update
            && received == request_id
        {
            return result;
        }
    }
    panic!("missing EngineInstallFinished for request {request_id}");
}

#[test]
fn readiness_maps_work_priorities_and_syncs_only_on_change() {
    let mut h = harness();
    let idle = UpdateReadiness { busy: false, reason: None };
    assert_eq!(h.service.update_readiness(), idle);
    h.service.sync_update_readiness();
    assert!(matches!(
        h.ui.recv_timeout(Duration::from_millis(100)).unwrap(),
        Update::UpdateReadiness(UpdateReadiness { busy: false, reason: None })
    ));
    h.service.sync_update_readiness();
    assert!(h.ui.try_recv().is_err());
    assert!(!UpdateBusyReason::Recording.message().is_empty());

    h.service.releasing_input = true;
    h.service.finalizing = 1;
    h.service.speakers_running.insert("x".into());
    h.service.waiting.push_back("y".into());
    assert_eq!(h.service.update_readiness().reason, Some(UpdateBusyReason::Recording));
    h.service.sync_update_readiness();
    assert!(matches!(
        h.ui.recv_timeout(Duration::from_millis(100)).unwrap(),
        Update::UpdateReadiness(UpdateReadiness {
            busy: true,
            reason: Some(UpdateBusyReason::Recording)
        })
    ));

    h.service.releasing_input = false;
    assert_eq!(h.service.update_readiness().reason, Some(UpdateBusyReason::Finalization));
    h.service.finalizing = 0;
    assert_eq!(h.service.update_readiness().reason, Some(UpdateBusyReason::Speaker));
    h.service.speakers_running.clear();
    assert_eq!(h.service.update_readiness().reason, Some(UpdateBusyReason::Import));
    h.service.waiting.clear();
    assert_eq!(h.service.update_readiness(), idle);
    h.service.sync_update_readiness();
    assert!(matches!(
        h.ui.recv_timeout(Duration::from_millis(100)).unwrap(),
        Update::UpdateReadiness(UpdateReadiness { busy: false, reason: None })
    ));
    for reason in [
        UpdateBusyReason::Recording,
        UpdateBusyReason::Finalization,
        UpdateBusyReason::Speaker,
        UpdateBusyReason::Import,
    ] {
        assert!(!reason.message().is_empty());
    }
}

#[test]
fn install_engine_swaps_managed_pointer_summary_and_rejects_busy_and_unsafe_requests() {
    let mut h = harness();
    let (first_staged, first_identity) = staged_engine(&h.root, 'a');
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: first_staged,
            identity: first_identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    let summary = finished_result(&h.ui, 1).unwrap();
    assert_eq!(
        summary.source(),
        &local_asr::engine::EngineSource::Managed {
            engine_id: first_identity.engine_id.clone()
        }
    );
    assert_eq!(summary.version(), Some("CrispASR 1.0"));
    assert_eq!(summary.engine_id(), Some(first_identity.engine_id.as_str()));
    let pointer = local_asr::engine::ManagedEngines::new(&h.root).active_pointer().unwrap();
    assert_eq!(pointer.engine_id, first_identity.engine_id);
    assert_eq!(pointer.previous_directory, None);

    // Unknown declared migration aborts activation and keeps the old pointer.
    let (unknown_staged, unknown_identity) = staged_engine(&h.root, 'b');
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: unknown_staged.clone(),
            identity: unknown_identity.clone(),
            migrations: vec![utterlane_desktop::migration::MigrationNotice {
                id: "settings-v2".into(),
                summary: "Update settings layout".into(),
            }],
        })
        .unwrap();
    let result = finished_result(&h.ui, 2);
    assert!(matches!(result, Err(EngineOperationError::Failed(_))));
    let pointer = local_asr::engine::ManagedEngines::new(&h.root).active_pointer().unwrap();
    assert_eq!(pointer.engine_id, first_identity.engine_id);
    assert!(unknown_staged.is_dir(), "staging remains for caller cleanup");

    // Busy recording blocks activation with a concrete reason.
    let (third_staged, third_identity) = staged_engine(&h.root, 'c');
    h.service.releasing_input = true;
    h.service
        .handle(Request::InstallEngine {
            request_id: 3,
            staged_root: third_staged.clone(),
            identity: third_identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    let result = finished_result(&h.ui, 3);
    assert!(matches!(
        result,
        Err(EngineOperationError::Busy(UpdateBusyReason::Recording))
    ));
    assert_eq!(
        local_asr::engine::ManagedEngines::new(&h.root)
            .active_pointer()
            .unwrap()
            .engine_id,
        first_identity.engine_id
    );
    h.service.releasing_input = false;

    // Staging outside the engines root is rejected.
    let outside = tempfile::tempdir().unwrap();
    let outside_identity = write_engine(outside.path(), 'd', "CrispASR 1.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 4,
            staged_root: outside.path().to_path_buf(),
            identity: outside_identity,
            migrations: vec![],
        })
        .unwrap();
    assert!(matches!(finished_result(&h.ui, 4), Err(EngineOperationError::Failed(_))));

    // A second valid engine retains the previous directory and records it.
    h.service
        .handle(Request::InstallEngine {
            request_id: 5,
            staged_root: third_staged,
            identity: third_identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    let summary = finished_result(&h.ui, 5).unwrap();
    assert_eq!(summary.engine_id(), Some(third_identity.engine_id.as_str()));
    let pointer = local_asr::engine::ManagedEngines::new(&h.root).active_pointer().unwrap();
    assert_eq!(pointer.previous_directory.as_deref(), Some(first_identity.engine_id.as_str()));
    assert!(h.root.join("engines").join(&first_identity.engine_id).is_dir());
    let _ = drain_ui(&h.ui);
}

#[test]
fn use_bundled_engine_clears_pointer_keeps_referenced_jobs_and_respects_external_engine() {
    let mut h = harness();
    let (staged, identity) = staged_engine(&h.root, 'a');
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged,
            identity: identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 1).unwrap();
    let managed_executable = h
        .root
        .join("engines")
        .join(&identity.engine_id)
        .join("crispasr")
        .join(engine_exe_name());
    let store = JobStore::open(&h.root).unwrap();
    let selection = EngineSelection {
        executable: managed_executable,
        model: h.root.join("model.gguf"),
        language: None,
        resources: Default::default(),
    };
    store.enqueue_take("take-pending", &selection).unwrap();
    h.service.jobs = Some(store);

    // External selection is authoritative and refuses bundled switching.
    let external = h.root.join("external.exe");
    fs::write(&external, b"external").unwrap();
    h.service.settings.engine = Some(external.clone());
    h.service
        .handle(Request::UseBundledEngine { request_id: 2 })
        .unwrap();
    let result = finished_result(&h.ui, 2);
    assert!(
        matches!(result, Err(EngineOperationError::Failed(message)) if message.contains("external engine"))
    );
    assert!(h.root.join("engines/active.json").is_file());
    // Installing while external is selected activates managed pointer but reports External status.
    let (second_staged, second_identity) = staged_engine(&h.root, 'b');
    h.service
        .handle(Request::InstallEngine {
            request_id: 3,
            staged_root: second_staged,
            identity: second_identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    let summary = finished_result(&h.ui, 3).unwrap();
    assert_eq!(summary.source(), &local_asr::engine::EngineSource::External);
    assert_eq!(h.service.settings.engine.as_deref(), Some(external.as_path()));

    // With no external selection, Use bundled clears the pointer and keeps the referenced engine.
    h.service.settings.engine = None;
    let (c_staged, c_identity) = staged_engine(&h.root, 'c');
    h.service
        .handle(Request::InstallEngine {
            request_id: 4,
            staged_root: c_staged,
            identity: c_identity,
            migrations: vec![],
        })
        .unwrap();
    let _ = finished_result(&h.ui, 4);
    h.service
        .handle(Request::UseBundledEngine { request_id: 5 })
        .unwrap();
    let summary = finished_result(&h.ui, 5).unwrap();
    assert_eq!(summary.source(), &local_asr::engine::EngineSource::Bundled);
    assert!(!h.root.join("engines/active.json").exists());
    assert!(h.root.join("engines").join(&identity.engine_id).is_dir());
}

#[test]
fn install_engine_rejects_mismatched_identity_and_busy_use_bundled_reports_reason() {
    let mut h = harness();
    let (staged, mut identity) = staged_engine(&h.root, 'a');
    identity.version = "CrispASR 9.0".into();
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged.clone(),
            identity,
            migrations: vec![],
        })
        .unwrap();
    assert!(matches!(finished_result(&h.ui, 1), Err(EngineOperationError::Failed(_))));
    assert!(staged.is_dir());
    let (staged, identity) = staged_engine(&h.root, 'b');
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: staged,
            identity: identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 2).unwrap();
    h.service.finalizing = 1;
    h.service
        .handle(Request::UseBundledEngine { request_id: 3 })
        .unwrap();
    assert!(matches!(
        finished_result(&h.ui, 3),
        Err(EngineOperationError::Busy(UpdateBusyReason::Finalization))
    ));
    assert!(h.root.join("engines/active.json").is_file());
}
