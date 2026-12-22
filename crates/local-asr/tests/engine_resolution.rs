use local_asr::engine::{
    ActiveEnginePointer, EngineFile, EngineIdentity, EngineSource, ManagedEngines,
    active_engine_status, configure_managed_root, derive_engine_id, fallback_engines_for,
    is_packaged_or_managed_executable, resolve_bundled_engine, resolve_engine,
};
use local_asr::{CpuFeatures, CpuTier, engine_in_root, fallback_in_root};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

static GLOBAL: Mutex<()> = Mutex::new(());

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn engine_exe_name() -> String {
    format!("crispasr{}", std::env::consts::EXE_SUFFIX)
}

fn worker_exe_name() -> String {
    format!("utterlane-speech-worker{}", std::env::consts::EXE_SUFFIX)
}

fn speaker_exe_name() -> String {
    format!("utterlane-speaker-stream{}", std::env::consts::EXE_SUFFIX)
}

fn dll_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "crispasr.dll",
        "macos" => "libcrispasr.dylib",
        _ => "libcrispasr.so",
    }
}

#[derive(Clone, Copy, Debug)]
enum Corruption {
    MissingPointer,
    WrongDigest,
    WrongPlatform,
    DirectoryEscape,
    MissingExecutable,
}

struct Fixture {
    _root: tempfile::TempDir,
    package_exe: PathBuf,
    engines: PathBuf,
    id: String,
    managed_dir: PathBuf,
    managed_executable: PathBuf,
}

fn write_package_tree(install: &Path) {
    fs::create_dir_all(install.join("crispasr")).unwrap();
    fs::write(install.join("utterlane.exe"), b"app").unwrap();
    fs::write(install.join("crispasr").join(engine_exe_name()), b"package engine").unwrap();
}

fn write_managed_engine(engines: &Path) -> (String, PathBuf, PathBuf, EngineIdentity) {
    let crispasr_revision = "c".repeat(40);
    let ggml_revision = "d".repeat(40);
    let id = derive_engine_id(&crispasr_revision, &ggml_revision).unwrap();
    let directory = engines.join(&id);
    let crispasr = directory.join("crispasr");
    fs::create_dir_all(&crispasr).unwrap();
    fs::write(crispasr.join(engine_exe_name()), b"managed engine").unwrap();
    let file_bytes = b"managed engine";
    let identity = EngineIdentity {
        schema: 1,
        engine_id: id.clone(),
        version: "CrispASR 1.2.3".into(),
        crispasr_revision,
        ggml_revision,
        platform: local_asr::engine::current_platform().into(),
        min_app_version: "0.51.0".into(),
        files: vec![EngineFile {
            path: format!("crispasr/{}", engine_exe_name()),
            bytes: file_bytes.len() as u64,
            sha256: sha256(file_bytes),
            mode: None,
        }],
    };
    let identity_bytes = serde_json::to_vec(&identity).unwrap();
    fs::write(directory.join("engine.json"), &identity_bytes).unwrap();
    let pointer = ActiveEnginePointer {
        schema: 1,
        engine_id: id.clone(),
        directory: id.clone(),
        manifest_digest: sha256(&identity_bytes),
        previous_directory: None,
    };
    fs::write(
        engines.join("active.json"),
        serde_json::to_vec(&pointer).unwrap(),
    )
    .unwrap();
    let executable = directory.join("crispasr").join(engine_exe_name());
    (id, directory, executable, identity)
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let install = root.path().join("install");
    write_package_tree(&install);
    let engines = root.path().join("appdata/engines");
    fs::create_dir_all(&engines).unwrap();
    let (id, managed_dir, managed_executable, _) = write_managed_engine(&engines);
    Fixture {
        _root: root,
        package_exe: install.join("utterlane.exe"),
        engines,
        id,
        managed_dir,
        managed_executable,
    }
}

impl Fixture {
    fn corrupt(&self, corruption: Corruption) {
        match corruption {
            Corruption::MissingPointer => {
                fs::remove_file(self.engines.join("active.json")).unwrap();
            }
            Corruption::WrongDigest => {
                let mut pointer: ActiveEnginePointer =
                    serde_json::from_slice(&fs::read(self.engines.join("active.json")).unwrap())
                        .unwrap();
                pointer.manifest_digest = "0".repeat(64);
                fs::write(
                    self.engines.join("active.json"),
                    serde_json::to_vec(&pointer).unwrap(),
                )
                .unwrap();
            }
            Corruption::WrongPlatform => {
                let mut identity: EngineIdentity =
                    serde_json::from_slice(&fs::read(self.managed_dir.join("engine.json")).unwrap())
                        .unwrap();
                identity.platform = "other-platform".into();
                let bytes = serde_json::to_vec(&identity).unwrap();
                fs::write(self.managed_dir.join("engine.json"), &bytes).unwrap();
                let mut pointer: ActiveEnginePointer =
                    serde_json::from_slice(&fs::read(self.engines.join("active.json")).unwrap())
                        .unwrap();
                pointer.manifest_digest = sha256(&bytes);
                fs::write(
                    self.engines.join("active.json"),
                    serde_json::to_vec(&pointer).unwrap(),
                )
                .unwrap();
            }
            Corruption::DirectoryEscape => {
                let mut pointer: ActiveEnginePointer =
                    serde_json::from_slice(&fs::read(self.engines.join("active.json")).unwrap())
                        .unwrap();
                pointer.directory = "../escape".into();
                pointer.engine_id = "../escape".into();
                fs::write(
                    self.engines.join("active.json"),
                    serde_json::to_vec(&pointer).unwrap(),
                )
                .unwrap();
            }
            Corruption::MissingExecutable => {
                fs::remove_file(&self.managed_executable).unwrap();
            }
        }
    }
}

#[test]
fn valid_managed_engine_is_active_and_invalid_entries_fall_back_to_package() {
    let valid = fixture();
    let resolved = resolve_engine(
        &valid.package_exe,
        None,
        Some(&valid.engines),
        CpuFeatures::default(),
    )
    .unwrap();
    assert_eq!(
        resolved.source,
        EngineSource::Managed {
            engine_id: valid.id.clone()
        }
    );
    assert_eq!(resolved.executable, valid.managed_executable);
    assert!(resolved.executable.starts_with(valid.engines.join(&valid.id)));
    assert_eq!(resolved.identity.as_ref().unwrap().engine_id, valid.id);

    for corruption in [
        Corruption::MissingPointer,
        Corruption::WrongDigest,
        Corruption::WrongPlatform,
        Corruption::DirectoryEscape,
        Corruption::MissingExecutable,
    ] {
        let fixture = fixture();
        fixture.corrupt(corruption);
        let resolved = resolve_engine(
            &fixture.package_exe,
            None,
            Some(&fixture.engines),
            CpuFeatures::default(),
        )
        .unwrap();
        assert_eq!(resolved.source, EngineSource::Bundled, "{corruption:?}");
        assert!(
            resolved
                .executable
                .starts_with(fixture.package_exe.parent().unwrap()),
            "{corruption:?}"
        );
    }

    let linked = fixture();
    #[cfg(windows)]
    let linked_ok = std::os::windows::fs::symlink_dir(&linked.managed_dir, linked.engines.join("linked-engine")).is_ok();
    #[cfg(unix)]
    let linked_ok = {
        std::os::unix::fs::symlink(&linked.managed_dir, linked.engines.join("linked-engine")).is_ok()
    };
    if linked_ok {
        let mut pointer: ActiveEnginePointer =
            serde_json::from_slice(&fs::read(linked.engines.join("active.json")).unwrap()).unwrap();
        pointer.engine_id = "linked-engine".into();
        pointer.directory = "linked-engine".into();
        fs::write(
            linked.engines.join("active.json"),
            serde_json::to_vec(&pointer).unwrap(),
        )
        .unwrap();
        let resolved = resolve_engine(
            &linked.package_exe,
            None,
            Some(&linked.engines),
            CpuFeatures::default(),
        )
        .unwrap();
        assert_eq!(resolved.source, EngineSource::Bundled);
    }
}

#[test]
fn bundled_resolution_ignores_managed_pointer_and_pointer_snapshot_can_restore() {
    let fixture = fixture();
    let packaged = resolve_bundled_engine(&fixture.package_exe, CpuFeatures::default()).unwrap();
    assert_eq!(packaged.source, EngineSource::Bundled);
    assert_eq!(packaged.root, fixture.package_exe.parent().unwrap());
    assert_ne!(packaged.executable, fixture.managed_executable);
    assert!(packaged.executable.starts_with(fixture.package_exe.parent().unwrap()));
    assert_eq!(packaged.tier, CpuTier::Baseline);

    let store = ManagedEngines::at(&fixture.engines);
    let pointer = store.active_pointer().unwrap();
    store.use_bundled().unwrap();
    assert!(!fixture.engines.join("active.json").exists());
    store.restore_active_pointer(&pointer).unwrap();
    assert_eq!(store.active_pointer().unwrap(), pointer);
    assert_eq!(
        resolve_engine(
            &fixture.package_exe,
            None,
            Some(&fixture.engines),
            CpuFeatures::default(),
        )
        .unwrap()
        .source,
        EngineSource::Managed {
            engine_id: fixture.id.clone()
        }
    );
}

#[test]
fn external_engine_is_authoritative_and_fallbacks_stay_in_engine_then_package() {
    let fixture = fixture();
    let external = fixture.engines.parent().unwrap().join("custom-crispasr.exe");
    fs::write(&external, b"external").unwrap();
    let chosen = resolve_engine(
        &fixture.package_exe,
        Some(&external),
        Some(&fixture.engines),
        CpuFeatures::default(),
    )
    .unwrap();
    assert_eq!(chosen.source, EngineSource::External);
    assert_eq!(chosen.executable, external);
    let status = active_engine_status(Some(&external));
    assert_eq!(status.source, EngineSource::External);
    assert!(status.identity.is_none());

    let features = CpuFeatures::detect();
    let managed_root = fixture.engines.join(&fixture.id);
    let failed_tier = if features.supports(CpuTier::Avx2) {
        let directory = managed_root.join("crispasr/avx2");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(engine_exe_name());
        fs::write(&path, b"managed avx2").unwrap();
        CpuTier::Avx2
    } else {
        CpuTier::Baseline
    };
    let failed = if failed_tier == CpuTier::Baseline {
        fixture.managed_executable.clone()
    } else {
        managed_root.join("crispasr/avx2").join(engine_exe_name())
    };
    let chain = fallback_engines_for(&failed, Some(&fixture.package_exe), Some(&fixture.engines));
    assert!(chain.iter().any(|engine| {
        engine.executable.starts_with(&fixture.package_exe.parent().unwrap())
    }));
    if failed_tier > CpuTier::Baseline {
        assert!(chain.iter().any(|engine| engine.executable.starts_with(&managed_root)));
    }
    assert!(
        fallback_engines_for(
            &external,
            Some(&fixture.package_exe),
            Some(&fixture.engines)
        )
        .is_empty()
    );
}

#[test]
fn cpu_engine_in_root_and_fallback_in_root_prefer_supported_tiers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("install");
    for tier in [CpuTier::Baseline, CpuTier::Avx2, CpuTier::Avx512] {
        let base = match tier {
            CpuTier::Baseline => root.join("crispasr"),
            CpuTier::Avx2 => root.join("crispasr/avx2"),
            CpuTier::Avx512 => root.join("crispasr/avx512"),
        };
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join(engine_exe_name()), b"tier").unwrap();
    }
    let skylake = CpuFeatures::from_names(&["AVX", "AVX2", "FMA", "F16C", "BMI2", "AVX512F"]);
    let haswell = CpuFeatures::from_names(&["AVX", "AVX2", "FMA", "F16C", "BMI2"]);
    assert_eq!(engine_in_root(&root, skylake).unwrap().tier, CpuTier::Avx512);
    assert_eq!(engine_in_root(&root, haswell).unwrap().tier, CpuTier::Avx2);
    assert_eq!(
        engine_in_root(&root, CpuFeatures::default()).unwrap().tier,
        CpuTier::Baseline
    );
    fs::remove_file(root.join("crispasr/avx512").join(engine_exe_name())).unwrap();
    assert_eq!(engine_in_root(&root, skylake).unwrap().tier, CpuTier::Avx2);

    let failed = root.join("crispasr/avx2").join(engine_exe_name());
    let fallback = fallback_in_root(&root, &failed);
    assert!(fallback.iter().all(|engine| engine.tier < CpuTier::Avx2));
    assert!(fallback.iter().any(|engine| engine.tier == CpuTier::Baseline));
    assert!(fallback.iter().all(|engine| engine.executable.starts_with(&root)));
}

#[test]
fn active_status_speaker_stream_and_resident_follow_the_active_engine() {
    let _guard = GLOBAL.lock().unwrap_or_else(|error| error.into_inner());
    let fixture = fixture();
    let managed_crispasr = fixture.managed_dir.join("crispasr");
    fs::write(
        managed_crispasr.join(worker_exe_name()),
        b"worker",
    )
    .unwrap();
    fs::write(managed_crispasr.join(dll_name()), b"library").unwrap();
    fs::write(
        managed_crispasr.join(speaker_exe_name()),
        b"speaker",
    )
    .unwrap();
    configure_managed_root(Some(&fixture.engines));
    let status = active_engine_status(None);
    assert_eq!(
        status.source,
        EngineSource::Managed {
            engine_id: fixture.id.clone()
        }
    );
    assert_eq!(status.identity.as_ref().unwrap().version, "CrispASR 1.2.3");
    assert_eq!(status.executable.as_deref(), Some(fixture.managed_executable.as_path()));
    assert_eq!(
        local_asr::speaker_stream::active_speaker_stream().unwrap(),
        managed_crispasr.join(speaker_exe_name())
    );
    local_asr::resident::enable();
    assert!(local_asr::resident::available());
    local_asr::resident::shutdown();

    configure_managed_root(None);
    let status = active_engine_status(None);
    assert_eq!(status.source, EngineSource::Bundled);
    assert!(status.identity.is_none());
}

#[test]
fn retained_managed_tiers_are_accepted_as_packaged_candidates() {
    let fixture = fixture();
    let avx2 = fixture.managed_dir.join("crispasr/avx2");
    fs::create_dir_all(&avx2).unwrap();
    let executable = avx2.join(engine_exe_name());
    fs::write(&executable, b"avx2").unwrap();
    assert!(is_packaged_or_managed_executable(&fixture.managed_executable));
    assert!(is_packaged_or_managed_executable(&executable));
    let external = fixture.engines.parent().unwrap().join("external-crispasr.exe");
    fs::write(&external, b"x").unwrap();
    assert!(!is_packaged_or_managed_executable(&external));
    let root_file = fixture.engines.parent().unwrap().join("crispasr");
    fs::write(&root_file, b"x").unwrap();
    assert!(!is_packaged_or_managed_executable(&root_file));
}
