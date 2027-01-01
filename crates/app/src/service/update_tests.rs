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

fn write_engine_bytes(
    root: &Path,
    revision: char,
    version: &str,
    data: &[u8],
) -> local_asr::engine::EngineIdentity {
    let crispasr = std::iter::repeat_n(revision, 40).collect::<String>();
    let ggml = std::iter::repeat_n('f', 40).collect::<String>();
    let id = local_asr::engine::derive_engine_id(&crispasr, &ggml).unwrap();
    fs::create_dir_all(root.join("crispasr")).unwrap();
    let rel = format!("crispasr/{}", engine_exe_name());
    fs::write(root.join(&rel), data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join(&rel), fs::Permissions::from_mode(0o755)).unwrap();
    }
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
            sha256: sha256(data),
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

fn staged_engine_with_bytes(
    root: &Path,
    revision: char,
    version: &str,
    data: &[u8],
) -> (PathBuf, local_asr::engine::EngineIdentity) {
    let staged = root.join("engines").join(format!(".staging-{revision}"));
    fs::create_dir_all(&staged).unwrap();
    let identity = write_engine_bytes(&staged, revision, version, data);
    (staged, identity)
}

fn compile_volatile_cli(destination: &Path) {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../desktop/tests/recording/volatile_cli.rs");
    let output = std::process::Command::new("rustc")
        .args(["--edition=2024", "-C", "debuginfo=0", "-o"])
        .arg(destination)
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn staged_engine(root: &Path, revision: char) -> (PathBuf, local_asr::engine::EngineIdentity) {
    staged_engine_with_version(root, revision, "CrispASR 1.0")
}

fn staged_engine_with_version(
    root: &Path,
    revision: char,
    version: &str,
) -> (PathBuf, local_asr::engine::EngineIdentity) {
    let staged = root.join("engines").join(format!(".staging-{revision}"));
    fs::create_dir_all(&staged).unwrap();
    let identity = write_engine(&staged, revision, version);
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
    let bundled_package = root.join("bundled-package");
    fs::create_dir_all(bundled_package.join("crispasr")).unwrap();
    let bundled_engine = bundled_package.join("crispasr").join(engine_exe_name());
    fs::copy(std::env::current_exe().unwrap(), &bundled_engine).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bundled_engine, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (ui_tx, ui_rx) = mpsc::channel();
    let (tx, _inbox) = mpsc::channel();
    let (reader, _reader_rx) = mpsc::channel();
    let (completed_tx, completed_rx) = mpsc::channel();
    let service = Service {
        workspace,
        ui: ui_tx,
        tx,
        inbox: None,
        deferred_requests: VecDeque::new(),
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
        speaker_unavailable: false,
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
        capture_opening: None,
        capture_opening_started_at: None,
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
        live_jobs: BTreeSet::new(),
        background_paused: Arc::new(AtomicBool::new(false)),
        failures: BTreeMap::new(),
        helpers: vec![],
        configuring: false,
        importing: None,
        reported_readiness: None,
        engine_migrations: utterlane_desktop::migration::ENGINE_MIGRATIONS,
        bundled_package_executable: Some(bundled_package.join(format!(
            "utterlane{}",
            std::env::consts::EXE_SUFFIX
        ))),
        fixture_fail_next_start: None,
        fixture_start_gate: None,
        fixture_ready_promotion_gate: None,
        fixture_failure_publication_gate: None,
        fixture_fail_next_release: None,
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

fn finished_and_notices(
    ui: &Receiver<Update>,
    request_id: u64,
) -> (Result<EngineSummary, EngineOperationError>, Vec<String>) {
    let mut result = None;
    let mut notices = Vec::new();
    for update in ui.try_iter() {
        match update {
            Update::EngineInstallFinished {
                request_id: received,
                result: value,
            } if received == request_id => result = Some(value),
            Update::Notice(text) => notices.push(text),
            _ => {}
        }
    }
    (
        result.unwrap_or_else(|| panic!("missing EngineInstallFinished for request {request_id}")),
        notices,
    )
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

    // External selection remains authoritative for normal engine activation.
    let external = h.root.join("external.exe");
    fs::write(&external, b"external").unwrap();
    h.service.settings.engine = Some(external.clone());
    // Installing while external is selected activates the managed pointer but reports External status.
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

    // An explicit bundled switch validates the actual bundled engine and then
    // clears the external selection and managed pointer in one operation.
    let (c_staged, c_identity) = staged_engine(&h.root, 'c');
    h.service.settings.engine = None;
    h.service
        .handle(Request::InstallEngine {
            request_id: 4,
            staged_root: c_staged,
            identity: c_identity,
            migrations: vec![],
        })
        .unwrap();
    let _ = finished_result(&h.ui, 4);
    h.service.settings.engine = Some(external.clone());
    h.service
        .handle(Request::UseBundledEngine { request_id: 5 })
        .unwrap();
    let summary = finished_result(&h.ui, 5).unwrap();
    assert_eq!(summary.source(), &local_asr::engine::EngineSource::Bundled);
    assert_eq!(h.service.settings.engine, None);
    assert!(!h.root.join("engines/active.json").exists());
    assert!(h.root.join("engines").join(&identity.engine_id).is_dir());
}

#[test]
fn bundled_switch_validates_bundled_engine_when_managed_is_incompatible() {
    let mut h = harness();
    let (staged, _managed) = staged_engine(&h.root, 'a');
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged,
            identity: _managed.clone(),
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 1).unwrap();
    let model = h.root.join("model.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let external = h.root.join("external.exe");
    fs::write(&external, b"external").unwrap();
    let initial = Settings {
        engine: Some(external.clone()),
        model: Some(model.clone()),
        ..Settings::default()
    };
    initial.save(&h.root).unwrap();
    h.service.settings = initial;
    let bundled_exe = h
        .root
        .join("bundled-package/crispasr")
        .join(engine_exe_name());
    compile_volatile_cli(&bundled_exe);

    h.service
        .handle(Request::UseBundledEngine { request_id: 2 })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    let summary = result.expect("a valid bundled engine must switch even when the managed engine is incompatible");
    assert_eq!(summary.source(), &local_asr::engine::EngineSource::Bundled);
    assert_eq!(h.service.settings.engine, None);
    assert_eq!(h.service.settings.model.as_deref(), Some(model.as_path()));
    assert!(!h.root.join("engines/active.json").exists());
    let saved = Settings::load(&h.root).unwrap();
    assert_eq!(saved.engine, None);
    assert_eq!(saved.model.as_deref(), Some(model.as_path()));
}

#[test]
fn bundled_switch_rejects_incompatible_bundled_engine_even_when_managed_is_valid() {
    let mut h = harness();
    let fixture = h
        .root
        .join(format!("volatile-fixture{}", std::env::consts::EXE_SUFFIX));
    compile_volatile_cli(&fixture);
    let fixture_bytes = fs::read(&fixture).unwrap();
    let (staged, managed) =
        staged_engine_with_bytes(&h.root, 'b', "CrispASR 1.0", &fixture_bytes);
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged,
            identity: managed.clone(),
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 1).unwrap();
    let model = h.root.join("model.gguf");
    fs::write(&model, b"GGUF").unwrap();
    let external = h.root.join("external.exe");
    fs::write(&external, b"external").unwrap();
    let initial = Settings {
        engine: Some(external.clone()),
        model: Some(model.clone()),
        ..Settings::default()
    };
    initial.save(&h.root).unwrap();
    h.service.settings = initial;
    let bundled_exe = h
        .root
        .join("bundled-package/crispasr")
        .join(engine_exe_name());
    fs::write(&bundled_exe, b"not a valid bundled engine").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bundled_exe, fs::Permissions::from_mode(0o644)).unwrap();
    }

    h.service
        .handle(Request::UseBundledEngine { request_id: 2 })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    assert!(
        matches!(result, Err(EngineOperationError::Failed(ref message))
            if message.contains("bundled CrispASR engine") && message.contains("kept")),
        "{result:?}"
    );
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, managed.engine_id);
    assert_eq!(h.service.settings.engine.as_deref(), Some(external.as_path()));
    assert_eq!(h.service.settings.model.as_deref(), Some(model.as_path()));
    let saved = Settings::load(&h.root).unwrap();
    assert_eq!(saved.engine.as_deref(), Some(external.as_path()));
    assert_eq!(saved.model.as_deref(), Some(model.as_path()));
    assert_eq!(
        local_asr::engine::active_engine_status(Some(&external)).source,
        local_asr::engine::EngineSource::External
    );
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

static ENGINE_MIGRATION_TARGET: std::sync::Mutex<Option<(PathBuf, String)>> =
    std::sync::Mutex::new(None);

fn affected_engine_settings(_root: &Path) -> Vec<PathBuf> {
    vec![PathBuf::from("settings.json")]
}

fn apply_engine_migration_then_sabotage(
    workspace: &utterlane_desktop::migration::MigrationWorkspace,
) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(
        Path::new("settings.json"),
        format!("{text}+migrated").as_bytes(),
    )?;
    let (root, engine_id) = ENGINE_MIGRATION_TARGET
        .lock()
        .unwrap()
        .clone()
        .expect("engine migration target");
    fs::create_dir_all(root.join("engines").join(engine_id)).map_err(|error| error.to_string())
}

#[test]
fn engine_migration_is_rolled_back_when_activation_fails_after_preflight() {
    let mut h = harness();
    let (old_staged, old_identity) = staged_engine(&h.root, 'a');
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: old_staged,
            identity: old_identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 1).unwrap();
    fs::write(h.root.join("settings.json"), b"old-settings").unwrap();

    let registry: &'static [utterlane_desktop::migration::Migration] = Box::leak(
        vec![utterlane_desktop::migration::Migration {
            id: "settings-v2",
            introduced_in: "0.52.0",
            affected: affected_engine_settings,
            apply: apply_engine_migration_then_sabotage,
        }]
        .into_boxed_slice(),
    );
    h.service.engine_migrations = registry;
    let (new_staged, new_identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    *ENGINE_MIGRATION_TARGET.lock().unwrap() =
        Some((h.root.clone(), new_identity.engine_id.clone()));
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: new_staged.clone(),
            identity: new_identity.clone(),
            migrations: vec![utterlane_desktop::migration::MigrationNotice {
                id: "settings-v2".into(),
                summary: "Update settings layout".into(),
            }],
        })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    assert!(
        matches!(result, Err(EngineOperationError::Failed(ref message)) if message.contains("migration data was restored")),
        "{result:?}"
    );
    assert_eq!(fs::read(h.root.join("settings.json")).unwrap(), b"old-settings");
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, old_identity.engine_id);
    assert!(new_staged.is_dir(), "caller-owned staging remains for cleanup");
    *ENGINE_MIGRATION_TARGET.lock().unwrap() = None;
}

#[test]
fn unreadable_job_store_skips_managed_engine_cleanup_and_reports_notice() {
    let mut h = harness();
    let (staged, identity) = staged_engine(&h.root, 'a');
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged,
            identity,
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 1).unwrap();
    let unreferenced = h
        .root
        .join("engines")
        .join(local_asr::engine::derive_engine_id(&"d".repeat(40), &"f".repeat(40)).unwrap());
    write_engine(&unreferenced, 'd', "CrispASR 0.9");

    let store = JobStore::open(&h.root).unwrap();
    h.service.jobs = Some(store);
    let job_dir = h.root.join("transcription-jobs");
    fs::remove_dir_all(&job_dir).unwrap();
    fs::write(&job_dir, b"unreadable").unwrap();
    h.service
        .handle(Request::UseBundledEngine { request_id: 2 })
        .unwrap();
    let (result, notices) = finished_and_notices(&h.ui, 2);
    assert_eq!(
        result.unwrap().source(),
        &local_asr::engine::EngineSource::Bundled
    );
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("cleanup was skipped because the job store could not be read")),
        "{notices:?}"
    );
    assert!(unreferenced.is_dir(), "cleanup must be skipped on store read failure");
    assert!(!h.root.join("engines/active.json").exists());
}

#[test]
fn cleanup_preserves_engine_referenced_by_damaged_raw_job_manifest() {
    let mut h = harness();
    let (staged, identity) = staged_engine(&h.root, 'a');
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged,
            identity,
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 1).unwrap();
    let job_engine = h
        .root
        .join("engines")
        .join(local_asr::engine::derive_engine_id(&"c".repeat(40), &"f".repeat(40)).unwrap());
    write_engine(&job_engine, 'c', "CrispASR 0.8");
    let unreferenced = h
        .root
        .join("engines")
        .join(local_asr::engine::derive_engine_id(&"d".repeat(40), &"f".repeat(40)).unwrap());
    write_engine(&unreferenced, 'd', "CrispASR 0.9");
    let tricky = job_engine
        .join("crispasr")
        .join("..")
        .join("crispasr")
        .join(engine_exe_name());
    let store = JobStore::open(&h.root).unwrap();
    h.service.jobs = Some(store);
    let damaged = h.root.join("transcription-jobs/take-damaged");
    fs::create_dir_all(&damaged).unwrap();
    fs::write(
        damaged.join("job.json"),
        serde_json::to_vec(&serde_json::json!({
            "selection": {"executable": tricky.to_string_lossy()}
        }))
        .unwrap(),
    )
    .unwrap();

    h.service
        .handle(Request::UseBundledEngine { request_id: 2 })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    assert_eq!(
        result.unwrap().source(),
        &local_asr::engine::EngineSource::Bundled
    );
    assert!(job_engine.is_dir(), "canonical raw job reference protects its engine");
    assert!(!unreferenced.exists(), "unreferenced verified engine is cleaned");
    assert!(!h.root.join("engines/active.json").exists());
}

fn engine_notice(id: &str, summary: &str) -> utterlane_desktop::migration::MigrationNotice {
    utterlane_desktop::migration::MigrationNotice {
        id: id.into(),
        summary: summary.into(),
    }
}

fn apply_engine_m1(
    workspace: &utterlane_desktop::migration::MigrationWorkspace,
) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+m1").as_bytes())
}

fn apply_engine_m2(
    workspace: &utterlane_desktop::migration::MigrationWorkspace,
) -> Result<(), String> {
    let old = workspace.read(Path::new("settings.json"))?;
    let text = String::from_utf8_lossy(&old);
    workspace.write(Path::new("settings.json"), format!("{text}+m2").as_bytes())
}

fn apply_engine_m2_failure(
    _workspace: &utterlane_desktop::migration::MigrationWorkspace,
) -> Result<(), String> {
    Err("second migration failed".into())
}

static RETRY_ACTIVATION_TARGET: std::sync::Mutex<Option<(PathBuf, String)>> =
    std::sync::Mutex::new(None);

fn apply_engine_m2_then_sabotage_activation(
    workspace: &utterlane_desktop::migration::MigrationWorkspace,
) -> Result<(), String> {
    apply_engine_m2(workspace)?;
    let (root, engine_id) = RETRY_ACTIVATION_TARGET
        .lock()
        .unwrap()
        .clone()
        .expect("retry activation target");
    fs::create_dir_all(root.join("engines").join(engine_id)).map_err(|error| error.to_string())
}

static RETRY_RESTORE_ROOT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

fn apply_engine_m2_then_sabotage_restore(
    workspace: &utterlane_desktop::migration::MigrationWorkspace,
) -> Result<(), String> {
    apply_engine_m2(workspace)?;
    let root = RETRY_RESTORE_ROOT
        .lock()
        .unwrap()
        .clone()
        .expect("retry restore root");
    let destination = root.join("settings.json");
    let _ = fs::remove_file(&destination);
    fs::create_dir(&destination).map_err(|error| error.to_string())?;
    Err("second migration failed after making restore impossible".into())
}

fn install_old_engine(h: &mut Harness) -> local_asr::engine::EngineIdentity {
    let (staged, identity) = staged_engine_with_version(&h.root, 'a', "0.51.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged,
            identity: identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    finished_result(&h.ui, 1).unwrap();
    identity
}

fn seed_completed_m1(h: &Harness, notice: &utterlane_desktop::migration::MigrationNotice) {
    let m1 = utterlane_desktop::migration::Migration {
        id: "settings-m1",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m1,
    };
    utterlane_desktop::migration::run_engine_migrations(
        &h.root,
        "0.52.0",
        std::slice::from_ref(notice),
        "20261222T100000Z",
        std::slice::from_ref(&m1),
    )
    .unwrap();
}

fn m1_migration() -> utterlane_desktop::migration::Migration {
    utterlane_desktop::migration::Migration {
        id: "settings-m1",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m1,
    }
}

fn setup_interrupted_engine_journal(root: &Path, original: &[u8]) {
    fs::write(root.join("settings.json"), b"interrupted-data").unwrap();
    let backup_rel = "backups/20261222T100000Z-0.52.0";
    let backup = root.join(backup_rel);
    fs::create_dir_all(backup.join("data")).unwrap();
    fs::write(backup.join("data/settings.json"), original).unwrap();
    let manifest = serde_json::json!({
        "schema": 1,
        "from_version": "0.52.0",
        "to_version": "0.52.0",
        "entries": [{
            "path": "settings.json",
            "kind": "file",
            "bytes": original.len(),
            "sha256": sha256(original),
        }]
    });
    fs::write(
        backup.join("backup.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(root.join("migrations")).unwrap();
    let journal = serde_json::json!({
        "schema": 1,
        "entries": [{
            "kind": "engine",
            "id": "settings-m1",
            "introduced_in": "0.52.0",
            "from_version": "0.52.0",
            "to_version": "0.52.0",
            "status": "running",
            "backup_dir": backup_rel,
            "created": [],
            "batch": "20261222T100000Z",
        }]
    });
    fs::write(
        root.join("migrations/journal.json"),
        serde_json::to_vec_pretty(&journal).unwrap(),
    )
    .unwrap();
}

#[test]
fn engine_retry_after_crash_restores_prior_completed_migration_on_next_failure() {
    let mut h = harness();
    let old_identity = install_old_engine(&mut h);
    fs::write(h.root.join("settings.json"), b"old-settings").unwrap();
    let n1 = engine_notice("settings-m1", "First migration");
    let n2 = engine_notice("settings-m2", "Second migration");
    seed_completed_m1(&h, &n1);
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"old-settings+m1"
    );
    let m2 = utterlane_desktop::migration::Migration {
        id: "settings-m2",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m2_failure,
    };
    h.service.engine_migrations =
        Box::leak(vec![m1_migration(), m2].into_boxed_slice());
    let (new_staged, new_identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: new_staged.clone(),
            identity: new_identity,
            migrations: vec![n1, n2],
        })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    assert!(
        matches!(result, Err(EngineOperationError::Failed(ref message))
            if message.contains("original data was restored")),
        "{result:?}"
    );
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"old-settings",
        "the first migration from the earlier attempt is restored too"
    );
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, old_identity.engine_id);
    assert!(new_staged.is_dir());
}

#[test]
fn engine_retry_success_keeps_prior_completed_migration_and_applies_new_one() {
    let mut h = harness();
    let _ = install_old_engine(&mut h);
    fs::write(h.root.join("settings.json"), b"old-settings").unwrap();
    let n1 = engine_notice("settings-m1", "First migration");
    seed_completed_m1(&h, &n1);
    let m2 = utterlane_desktop::migration::Migration {
        id: "settings-m2",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m2,
    };
    h.service.engine_migrations =
        Box::leak(vec![m1_migration(), m2].into_boxed_slice());
    let n2 = engine_notice("settings-m2", "Second migration");
    let (staged, identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: staged,
            identity: identity.clone(),
            migrations: vec![n1, n2],
        })
        .unwrap();
    let summary = finished_result(&h.ui, 2).unwrap();
    assert_eq!(
        summary.engine_id(),
        Some(identity.engine_id.as_str()),
        "successful retry activates the new engine"
    );
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"old-settings+m1+m2",
        "the already-completed migration is adopted instead of re-applied"
    );
}

#[test]
fn engine_retry_activation_failure_restores_cross_attempt_migrations() {
    let mut h = harness();
    let old_identity = install_old_engine(&mut h);
    fs::write(h.root.join("settings.json"), b"old-settings").unwrap();
    let n1 = engine_notice("settings-m1", "First migration");
    let n2 = engine_notice("settings-m2", "Second migration");
    seed_completed_m1(&h, &n1);
    let m2 = utterlane_desktop::migration::Migration {
        id: "settings-m2",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m2_then_sabotage_activation,
    };
    h.service.engine_migrations =
        Box::leak(vec![m1_migration(), m2].into_boxed_slice());
    let (new_staged, new_identity) = staged_engine_with_version(&h.root, 'c', "0.52.0");
    *RETRY_ACTIVATION_TARGET.lock().unwrap() =
        Some((h.root.clone(), new_identity.engine_id.clone()));
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: new_staged.clone(),
            identity: new_identity,
            migrations: vec![n1, n2],
        })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    *RETRY_ACTIVATION_TARGET.lock().unwrap() = None;
    assert!(
        matches!(result, Err(EngineOperationError::Failed(ref message))
            if message.contains("migration data was restored")),
        "{result:?}"
    );
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"old-settings"
    );
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, old_identity.engine_id);
    assert!(new_staged.is_dir());
}

#[test]
fn engine_retry_recovery_failure_reports_pending_restoration() {
    let mut h = harness();
    let old_identity = install_old_engine(&mut h);
    fs::write(h.root.join("settings.json"), b"old-settings").unwrap();
    let n1 = engine_notice("settings-m1", "First migration");
    let n2 = engine_notice("settings-m2", "Second migration");
    seed_completed_m1(&h, &n1);
    let m2 = utterlane_desktop::migration::Migration {
        id: "settings-m2",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m2_then_sabotage_restore,
    };
    h.service.engine_migrations =
        Box::leak(vec![m1_migration(), m2].into_boxed_slice());
    let (new_staged, new_identity) = staged_engine_with_version(&h.root, 'd', "0.52.0");
    *RETRY_RESTORE_ROOT.lock().unwrap() = Some(h.root.clone());
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: new_staged.clone(),
            identity: new_identity.clone(),
            migrations: vec![n1, n2],
        })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    *RETRY_RESTORE_ROOT.lock().unwrap() = None;
    let message = match result {
        Err(EngineOperationError::Failed(message)) => message,
        other => panic!("expected failed engine operation, got {other:?}"),
    };
    assert!(
        message.contains("restoration is still pending"),
        "the message must not claim restoration completed: {message}"
    );
    assert!(
        !message.contains("original data was restored"),
        "pending restoration must not be reported as restored: {message}"
    );
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, old_identity.engine_id);
    assert!(new_staged.is_dir());
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(h.root.join("migrations/journal.json")).unwrap()).unwrap();
    assert!(
        journal["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["restore_pending"] == true),
        "restore_pending remains journaled for the next startup: {journal}"
    );
}

#[test]
fn interrupted_engine_migration_reports_retry_required_not_pending() {
    let mut h = harness();
    let old_identity = install_old_engine(&mut h);
    setup_interrupted_engine_journal(&h.root, b"original-data");
    h.service.engine_migrations = Box::leak(vec![m1_migration()].into_boxed_slice());
    let (staged, identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: staged.clone(),
            identity,
            migrations: vec![engine_notice("settings-m1", "First migration")],
        })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 2);
    let message = match result {
        Err(EngineOperationError::Failed(message)) => message,
        other => panic!("expected failed engine operation, got {other:?}"),
    };
    assert!(
        message.contains("interrupted") && message.contains("retry"),
        "interrupted restore must ask for a retry: {message}"
    );
    assert!(
        !message.contains("pending"),
        "completed restore must not claim pending restoration: {message}"
    );
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"original-data"
    );
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, old_identity.engine_id);
    assert!(staged.is_dir());
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(h.root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "failed");
    assert_ne!(journal["entries"][0]["restore_pending"], true);
}

#[test]
fn successful_engine_install_commits_migration_and_blocks_later_rollback() {
    let mut h = harness();
    let _ = install_old_engine(&mut h);
    fs::write(h.root.join("settings.json"), b"base").unwrap();
    h.service.engine_migrations = Box::leak(vec![m1_migration()].into_boxed_slice());
    let n1 = engine_notice("settings-m1", "First migration");
    let n2 = engine_notice("settings-m2", "Second migration");
    let (staged, identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: staged,
            identity,
            migrations: vec![n1.clone()],
        })
        .unwrap();
    finished_result(&h.ui, 2).unwrap();
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"base+m1"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(h.root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["kind"], "engine");
    assert_eq!(journal["entries"][0]["status"], "committed");

    // Switch away, edit user data, then reinstall the same target with a later failing migration.
    h.service
        .handle(Request::UseBundledEngine { request_id: 3 })
        .unwrap();
    finished_result(&h.ui, 3).unwrap();
    fs::write(h.root.join("settings.json"), b"base+m1+user-edit").unwrap();
    let m2 = utterlane_desktop::migration::Migration {
        id: "settings-m2",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m2_failure,
    };
    h.service.engine_migrations =
        Box::leak(vec![m1_migration(), m2].into_boxed_slice());
    let (restaged, same_identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 4,
            staged_root: restaged.clone(),
            identity: same_identity,
            migrations: vec![n1, n2],
        })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 4);
    assert!(
        matches!(result, Err(EngineOperationError::Failed(ref message))
            if message.contains("original data was restored")),
        "{result:?}"
    );
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"base+m1+user-edit",
        "the committed migration's old backup must not overwrite newer user data"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(h.root.join("migrations/journal.json")).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["status"], "committed");
    assert_eq!(entries[1]["status"], "failed");
    assert!(restaged.is_dir());
}

#[test]
fn activation_failure_after_committed_migration_preserves_committed_data() {
    let mut h = harness();
    let _ = install_old_engine(&mut h);
    fs::write(h.root.join("settings.json"), b"base").unwrap();
    h.service.engine_migrations = Box::leak(vec![m1_migration()].into_boxed_slice());
    let n1 = engine_notice("settings-m1", "First migration");
    let n2 = engine_notice("settings-m2", "Second migration");
    let (staged, identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: staged,
            identity,
            migrations: vec![n1.clone()],
        })
        .unwrap();
    finished_result(&h.ui, 2).unwrap();
    h.service
        .handle(Request::UseBundledEngine { request_id: 3 })
        .unwrap();
    finished_result(&h.ui, 3).unwrap();
    fs::write(h.root.join("settings.json"), b"base+m1+user-edit").unwrap();
    let m2 = utterlane_desktop::migration::Migration {
        id: "settings-m2",
        introduced_in: "0.52.0",
        affected: affected_engine_settings,
        apply: apply_engine_m2_then_sabotage_activation,
    };
    h.service.engine_migrations =
        Box::leak(vec![m1_migration(), m2].into_boxed_slice());
    let (staged_c, identity_c) = staged_engine_with_version(&h.root, 'c', "0.52.0");
    *RETRY_ACTIVATION_TARGET.lock().unwrap() =
        Some((h.root.clone(), identity_c.engine_id.clone()));
    h.service
        .handle(Request::InstallEngine {
            request_id: 4,
            staged_root: staged_c.clone(),
            identity: identity_c,
            migrations: vec![n1, n2],
        })
        .unwrap();
    let (result, _) = finished_and_notices(&h.ui, 4);
    *RETRY_ACTIVATION_TARGET.lock().unwrap() = None;
    assert!(
        matches!(result, Err(EngineOperationError::Failed(ref message))
            if message.contains("migration data was restored")),
        "{result:?}"
    );
    assert_eq!(
        fs::read(h.root.join("settings.json")).unwrap(),
        b"base+m1+user-edit",
        "activation rollback restores only the uncommitted new migration"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(h.root.join("migrations/journal.json")).unwrap()).unwrap();
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["status"], "committed");
    assert_eq!(entries[1]["status"], "failed");
    assert!(!h.root.join("engines/active.json").exists());
    assert!(staged_c.is_dir());
}

#[test]
fn commit_marker_failure_restores_previous_engine_and_migration_data() {
    let mut h = harness();
    let old_identity = install_old_engine(&mut h);
    fs::write(h.root.join("settings.json"), b"base").unwrap();
    h.service.engine_migrations = Box::leak(vec![m1_migration()].into_boxed_slice());
    let (staged, identity) = staged_engine_with_version(&h.root, 'b', "0.52.0");
    // Three journal saves record the migration; the fourth persists committed status.
    utterlane_desktop::migration::set_journal_save_fault_for_test(Some(4));
    h.service
        .handle(Request::InstallEngine {
            request_id: 2,
            staged_root: staged.clone(),
            identity,
            migrations: vec![engine_notice("settings-m1", "First migration")],
        })
        .unwrap();
    utterlane_desktop::migration::set_journal_save_fault_for_test(None);
    let (result, _) = finished_and_notices(&h.ui, 2);
    let message = match result {
        Err(EngineOperationError::Failed(message)) => message,
        other => panic!("expected failed engine commit, got {other:?}"),
    };
    assert!(
        message.contains("could not be committed")
            && message.contains("previous engine remains active")
            && message.contains("migration data was restored"),
        "{message}"
    );
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, old_identity.engine_id);
    assert_eq!(fs::read(h.root.join("settings.json")).unwrap(), b"base");
    assert!(
        !staged.exists(),
        "activation installed the new engine before commit failed; the old engine is active again"
    );
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(h.root.join("migrations/journal.json")).unwrap()).unwrap();
    assert_eq!(journal["entries"][0]["status"], "failed");
    assert_ne!(journal["entries"][0]["restore_pending"], true);
}

struct EngineFixtureTransport {
    bytes: Vec<u8>,
}

impl update::ReleaseTransport for EngineFixtureTransport {
    fn get(
        &self,
        _request: update::TransportRequest,
    ) -> Result<update::TransportResponse, update::UpdateError> {
        Err(update::UpdateError::Invalid("unused fixture request".into()))
    }

    fn download(
        &self,
        request: update::TransportRequest,
        sink: &mut dyn std::io::Write,
        progress: &mut dyn FnMut(u64, u64),
        cancel: &update::CancelToken,
    ) -> Result<u64, update::UpdateError> {
        cancel.check()?;
        if self.bytes.len() as u64 > request.max_bytes {
            return Err(update::UpdateError::TooLarge);
        }
        std::io::Write::write_all(sink, &self.bytes).map_err(update::UpdateError::Io)?;
        progress(self.bytes.len() as u64, self.bytes.len() as u64);
        Ok(self.bytes.len() as u64)
    }
}

fn compile_engine_fixture(root: &Path, version_line: &str) -> Vec<u8> {
    let source = format!(
        r#"
fn main() {{
    if std::env::args().any(|arg| arg == "--version") {{
        println!("{version_line}");
        return;
    }}
    std::process::exit(2);
}}
"#
    );
    let source_path = root.join("fixture-engine.rs");
    fs::write(&source_path, source).unwrap();
    let executable = root.join(format!("fixture-engine{}", std::env::consts::EXE_SUFFIX));
    let output = std::process::Command::new("rustc")
        .args(["--edition=2024", "-C", "debuginfo=0"])
        .arg(&source_path)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture compilation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read(executable).unwrap()
}

fn write_engine_archive(
    path: &Path,
    format: update::ArchiveFormat,
    root_name: &str,
    entries: &[(String, Vec<u8>, Option<u32>)],
) {
    use std::io::Write as _;
    match format {
        update::ArchiveFormat::Zip => {
            let file = fs::File::create(path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            for (relative, data, mode) in entries {
                let mut options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                if let Some(mode) = mode {
                    options = options.unix_permissions(*mode);
                }
                zip.start_file(format!("{root_name}/{relative}"), options)
                    .unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        update::ArchiveFormat::TarGz => {
            let mut tar_bytes = Vec::new();
            {
                let mut builder = tar::Builder::new(&mut tar_bytes);
                for (relative, data, mode) in entries {
                    let mut header = tar::Header::new_gnu();
                    {
                        let old = header.as_old_mut();
                        let name = format!("{root_name}/{relative}");
                        let bytes = name.as_bytes();
                        old.name[..bytes.len()].copy_from_slice(bytes);
                    }
                    header.set_mode(mode.unwrap_or(0o644));
                    header.set_size(data.len() as u64);
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_cksum();
                    builder.append(&header, data.as_slice()).unwrap();
                }
                builder.finish().unwrap();
            }
            let mut encoder = flate2::write::GzEncoder::new(
                fs::File::create(path).unwrap(),
                flate2::Compression::default(),
            );
            encoder.write_all(&tar_bytes).unwrap();
            encoder.finish().unwrap();
        }
    }
}

#[test]
fn real_staged_engine_update_installs_through_service_to_active_pointer_and_summary() {
    let mut h = harness();
    let platform = local_asr::engine::current_platform().to_owned();
    let crispasr_revision = "e".repeat(40);
    let ggml_revision = "f".repeat(40);
    let engine_id =
        local_asr::engine::derive_engine_id(&crispasr_revision, &ggml_revision).unwrap();
    let version = "CrispASR 2.0";
    let exe_bytes = compile_engine_fixture(&h.root, version);
    let exe_rel = format!("crispasr/{}", engine_exe_name());
    let identity = local_asr::engine::EngineIdentity {
        schema: 1,
        engine_id: engine_id.clone(),
        version: version.into(),
        crispasr_revision: crispasr_revision.clone(),
        ggml_revision: ggml_revision.clone(),
        platform: platform.clone(),
        min_app_version: "0.51.0".into(),
        files: vec![local_asr::engine::EngineFile {
            path: exe_rel.clone(),
            bytes: exe_bytes.len() as u64,
            sha256: sha256(&exe_bytes),
            mode: if platform == "windows-x64" {
                None
            } else {
                Some(0o755)
            },
        }],
    };
    let format = if platform == "windows-x64" {
        update::ArchiveFormat::Zip
    } else {
        update::ArchiveFormat::TarGz
    };
    let asset = update::engine_asset_name(&engine_id, &platform, format);
    let archive_path = h.root.join("fixture-engine-archive");
    write_engine_archive(
        &archive_path,
        format,
        &format!("Utterlane-CrispASR-{engine_id}-{platform}"),
        &[
            (
                "engine.json".into(),
                serde_json::to_vec_pretty(&identity).unwrap(),
                if platform == "windows-x64" {
                    None
                } else {
                    Some(0o644)
                },
            ),
            (
                exe_rel,
                exe_bytes,
                if platform == "windows-x64" {
                    None
                } else {
                    Some(0o755)
                },
            ),
        ],
    );
    let archive_bytes = fs::read(&archive_path).unwrap();
    let manifest = update::UpdateManifest {
        schema: 1,
        version: "0.52.0".into(),
        tag: "v0.52.0".into(),
        release_url: update::canonical_release_url("0.52.0"),
        platforms: Default::default(),
        engines: std::collections::BTreeMap::from([(
            platform.clone(),
            update::EngineRelease {
                engine_id: engine_id.clone(),
                version: version.into(),
                crispasr_revision,
                ggml_revision,
                asset: asset.clone(),
                bytes: archive_bytes.len() as u64,
                sha256: sha256(&archive_bytes),
                format,
                min_app_version: "0.51.0".into(),
                data_migrations: vec![],
            },
        )]),
    };
    let client = update::ReleaseClient::new(
        Box::new(EngineFixtureTransport {
            bytes: archive_bytes,
        }),
        "0.51.0",
        "https://api.github.com",
    )
    .unwrap();
    let context = update::EngineUpdateContext {
        app_data: h.root.clone(),
        installed_app_version: "0.51.0".parse().unwrap(),
        platform: platform.clone(),
        manifest,
        model: None,
    };
    let staged = update::stage_engine_update(
        &client,
        &context,
        &mut |_| {},
        &update::CancelToken::new(),
    )
    .unwrap();
    let staged_root = staged.root.clone();
    assert_ne!(
        staged_root.parent().unwrap().canonicalize().unwrap(),
        h.root.join("engines").canonicalize().unwrap(),
        "the real staging layout is a one-level private .staging- container"
    );
    h.service
        .handle(Request::InstallEngine {
            request_id: 1,
            staged_root: staged.root.clone(),
            identity: staged.identity.clone(),
            migrations: vec![],
        })
        .unwrap();
    let summary = finished_result(&h.ui, 1).unwrap();
    assert_eq!(
        summary.source(),
        &local_asr::engine::EngineSource::Managed {
            engine_id: engine_id.clone()
        }
    );
    assert_eq!(summary.version(), Some(version));
    assert_eq!(summary.engine_id(), Some(engine_id.as_str()));
    let pointer = local_asr::engine::ManagedEngines::new(&h.root)
        .active_pointer()
        .unwrap();
    assert_eq!(pointer.engine_id, engine_id);
    assert!(h.root.join("engines").join(&engine_id).join("engine.json").is_file());
    let container = staged_root.parent().unwrap().to_path_buf();
    drop(staged);
    assert!(!container.exists(), "staging container is removed after install");
    assert!(h.root.join("engines").join(&engine_id).is_dir());
}
