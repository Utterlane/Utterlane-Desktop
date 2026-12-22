use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};
use update::{
    ArchiveFormat, ArchiveLimits, CancelToken, EngineFile, EngineIdentity, EngineRelease,
    Extractor, UpdateError, ensure_free_space, verify_app_payload, verify_engine_payload,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FixtureKind {
    WindowsZip,
    LinuxTarGz,
    MacosTarGz,
}

impl FixtureKind {
    fn platform(self) -> &'static str {
        match self {
            Self::WindowsZip => "windows-x64",
            Self::LinuxTarGz => "linux-x64",
            Self::MacosTarGz => "macos-arm64",
        }
    }

    fn format(self) -> ArchiveFormat {
        match self {
            Self::WindowsZip => ArchiveFormat::Zip,
            Self::LinuxTarGz | Self::MacosTarGz => ArchiveFormat::TarGz,
        }
    }

    fn executable(self) -> &'static str {
        match self {
            Self::WindowsZip => "utterlane.exe",
            Self::LinuxTarGz => "utterlane",
            Self::MacosTarGz => "Utterlane.app/Contents/MacOS/utterlane",
        }
    }

    fn helper(self) -> &'static str {
        match self {
            Self::WindowsZip => "utterlane-updater.exe",
            Self::LinuxTarGz => "utterlane-updater",
            Self::MacosTarGz => "Utterlane.app/Contents/MacOS/utterlane-updater",
        }
    }

    fn engine_prefix(self) -> &'static str {
        match self {
            Self::MacosTarGz => "Utterlane.app/Contents/MacOS/",
            _ => "",
        }
    }

    fn engine_exe(self) -> &'static str {
        match self {
            Self::WindowsZip => "crispasr/crispasr.exe",
            _ => "crispasr/crispasr",
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

struct AppFixture {
    files: BTreeMap<String, (Vec<u8>, Option<u32>)>,
    identity: EngineIdentity,
    version: String,
    platform: String,
    format: ArchiveFormat,
}

fn executable_mode(platform: &str, rel: &str) -> Option<u32> {
    if platform == "windows-x64" {
        return None;
    }
    if rel.contains("utterlane") || rel.ends_with("/crispasr") || rel == "crispasr" {
        Some(0o755)
    } else {
        Some(0o644)
    }
}

fn app_fixture(kind: FixtureKind, version: &str) -> AppFixture {
    let platform = kind.platform().to_string();
    let mut files: BTreeMap<String, (Vec<u8>, Option<u32>)> = BTreeMap::new();
    let main = kind.executable().as_bytes().to_vec();
    let helper = b"helper executable".to_vec();
    let engine_file_rel = kind.engine_exe().to_string();
    let engine_data = b"engine executable bytes".to_vec();
    let identity = EngineIdentity {
        schema: 1,
        engine_id: update::derive_engine_id(&"a".repeat(40), &"bb".repeat(20)).unwrap(),
        version: "CrispASR 1.2.3".into(),
        crispasr_revision: "a".repeat(40),
        ggml_revision: "bb".repeat(20),
        platform: platform.clone(),
        min_app_version: "0.51.0".into(),
        files: vec![EngineFile {
            path: engine_file_rel.clone(),
            bytes: engine_data.len() as u64,
            sha256: sha256(&engine_data),
            mode: if platform == "windows-x64" { None } else { Some(0o755) },
        }],
    };
    let identity_bytes = serde_json::to_vec_pretty(&identity).unwrap();
    let mut add = |rel: &str, data: Vec<u8>, mode: Option<u32>| {
        files.insert(rel.to_string(), (data, mode));
    };
    if kind == FixtureKind::MacosTarGz {
        let mut ec = identity.clone();
        ec.files[0].mode = Some(0o755);
        let ec_bytes = serde_json::to_vec_pretty(&ec).unwrap();
        add(
            "Utterlane.app/Contents/MacOS/engine.json",
            ec_bytes,
            Some(0o644),
        );
        add("Utterlane.app/Contents/MacOS/crispasr/crispasr", engine_data, Some(0o755));
        add("Utterlane.app/Contents/MacOS/utterlane", main, Some(0o755));
        add("Utterlane.app/Contents/MacOS/utterlane-updater", helper, Some(0o755));
        add("Utterlane.app/Contents/Info.plist", b"<plist/>".to_vec(), Some(0o644));
        add(
            "Utterlane.app/Contents/Resources/licenses/Notice.txt",
            b"notice".to_vec(),
            Some(0o644),
        );
    } else {
        add("engine.json", identity_bytes, executable_mode(&platform, "engine.json"));
        add(&engine_file_rel, engine_data, executable_mode(&platform, &engine_file_rel));
        add(kind.executable(), main, executable_mode(&platform, kind.executable()));
        add(kind.helper(), helper, executable_mode(&platform, kind.helper()));
        add("licenses/Notice.txt", b"notice".to_vec(), executable_mode(&platform, "licenses/Notice.txt"));
    }
    if kind == FixtureKind::WindowsZip {
        add("NOTICE", b"notice".to_vec(), None);
    }
    let manifest = if platform == "windows-x64" {
        let entries: Vec<_> = files
            .iter()
            .map(|(path, (data, _))| {
                serde_json::json!({
                    "path": path, "bytes": data.len() as u64, "sha256": sha256(data)
                })
            })
            .collect();
        serde_json::json!({
            "schema": 1, "version": version, "platform": platform, "files": entries
        })
    } else {
        let entries: BTreeMap<_, _> = files
            .iter()
            .map(|(path, (data, mode))| {
                (
                    path.clone(),
                    serde_json::json!({
                        "mode": mode.unwrap(), "bytes": data.len() as u64, "sha256": sha256(data)
                    }),
                )
            })
            .collect();
        serde_json::json!({
            "schema": 1, "version": version, "platform": platform, "files": entries
        })
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    files.insert("manifest.json".into(), (manifest_bytes, executable_mode(&platform, "manifest.json")));
    AppFixture {
        files,
        identity,
        version: version.to_string(),
        platform,
        format: kind.format(),
    }
}

fn write_zip(path: &Path, root: &str, entries: &[(String, Vec<u8>, Option<u32>)]) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    for (rel, data, mode) in entries {
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        if let Some(mode) = mode {
            options = options.unix_permissions(*mode);
        }
        zip.start_file(format!("{root}/{rel}"), options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

fn raw_tar_entry<W: std::io::Write>(
    builder: &mut tar::Builder<W>,
    name: &str,
    data: &[u8],
    mode: u32,
    kind: tar::EntryType,
    link: Option<&str>,
) {
    let mut header = tar::Header::new_gnu();
    {
        let old = header.as_old_mut();
        let name_bytes = name.as_bytes();
        assert!(name_bytes.len() < 100, "fixture name too long");
        old.name[..name_bytes.len()].copy_from_slice(name_bytes);
        if let Some(link) = link {
            let link_bytes = link.as_bytes();
            old.linkname[..link_bytes.len()].copy_from_slice(link_bytes);
        }
    }
    header.set_mode(mode);
    header.set_size(data.len() as u64);
    header.set_entry_type(kind);
    header.set_cksum();
    builder.append(&header, data).unwrap();
}

fn write_tar_gz(path: &Path, root: &str, entries: &[(String, Vec<u8>, Option<u32>)]) {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (rel, data, mode) in entries {
            raw_tar_entry(
                &mut builder,
                &format!("{root}/{rel}"),
                data,
                mode.unwrap_or(0o644),
                tar::EntryType::Regular,
                None,
            );
        }
        builder.finish().unwrap();
    }
    let mut encoder = GzEncoder::new(fs::File::create(path).unwrap(), Compression::default());
    encoder.write_all(&tar_bytes).unwrap();
    encoder.finish().unwrap();
}

fn build_app_archive(dir: &Path, kind: FixtureKind, fixture: &AppFixture) -> PathBuf {
    let root = format!("Utterlane-Desktop-{}-{}", fixture.version, fixture.platform);
    let path = dir.join(format!(
        "app-{}.{}",
        fixture.platform,
        if kind.format() == ArchiveFormat::Zip { "zip" } else { "tar.gz" }
    ));
    let entries: Vec<_> = fixture
        .files
        .iter()
        .map(|(rel, (data, mode))| (rel.clone(), data.clone(), *mode))
        .collect();
    match kind.format() {
        ArchiveFormat::Zip => write_zip(&path, &root, &entries),
        ArchiveFormat::TarGz => write_tar_gz(&path, &root, &entries),
    }
    path
}

fn engine_entry(identity: &EngineIdentity, platform: &str) -> EngineRelease {
    let format = if platform == "windows-x64" {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    };
    EngineRelease {
        engine_id: identity.engine_id.clone(),
        version: identity.version.clone(),
        crispasr_revision: identity.crispasr_revision.clone(),
        ggml_revision: identity.ggml_revision.clone(),
        asset: update::engine_asset_name(&identity.engine_id, platform, format),
        bytes: 123,
        sha256: sha256(b"engine archive placeholder"),
        format,
        min_app_version: identity.min_app_version.clone(),
        data_migrations: vec![],
    }
}

fn valid_engine_archive(
    dir: &Path,
    platform: &str,
    mutate_identity: Option<fn(&mut EngineIdentity)>,
) -> (PathBuf, EngineRelease, ArchiveFormat) {
    let format = if platform == "windows-x64" {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    };
    let exe_name = if platform == "windows-x64" {
        "crispasr/crispasr.exe"
    } else {
        "crispasr/crispasr"
    };
    let data = b"engine bytes".to_vec();
    let mut identity = EngineIdentity {
        schema: 1,
        engine_id: update::derive_engine_id(&"c".repeat(40), &"d".repeat(40)).unwrap(),
        version: "CrispASR 1.2.3".into(),
        crispasr_revision: "c".repeat(40),
        ggml_revision: "d".repeat(40),
        platform: platform.to_string(),
        min_app_version: "0.51.0".into(),
        files: vec![EngineFile {
            path: exe_name.to_string(),
            bytes: data.len() as u64,
            sha256: sha256(&data),
            mode: if platform == "windows-x64" { None } else { Some(0o755) },
        }],
    };
    if let Some(mutate) = mutate_identity {
        mutate(&mut identity);
    }
    if platform != "windows-x64" {
        identity.files[0].mode = Some(0o755);
    }
    let identity_bytes = serde_json::to_vec_pretty(&identity).unwrap();
    let root = format!("Utterlane-CrispASR-{}-{platform}", identity.engine_id);
    let mut entries = vec![
        ("engine.json".to_string(), identity_bytes, if platform == "windows-x64" { None } else { Some(0o644) }),
        (exe_name.to_string(), data, if platform == "windows-x64" { None } else { Some(0o755) }),
    ];
    let path = dir.join(format!(
        "engine-{platform}.{}",
        if format == ArchiveFormat::Zip { "zip" } else { "tar.gz" }
    ));
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    match format {
        ArchiveFormat::Zip => write_zip(&path, &root, &entries),
        ArchiveFormat::TarGz => write_tar_gz(&path, &root, &entries),
    }
    let entry = EngineRelease {
        engine_id: identity.engine_id.clone(),
        version: identity.version.clone(),
        crispasr_revision: identity.crispasr_revision.clone(),
        ggml_revision: identity.ggml_revision.clone(),
        asset: update::engine_asset_name(&identity.engine_id, platform, format),
        bytes: fs::metadata(&path).unwrap().len(),
        sha256: sha256(&fs::read(&path).unwrap()),
        format,
        min_app_version: identity.min_app_version.clone(),
        data_migrations: vec![],
    };
    (path, entry, format)
}

#[test]
fn valid_windows_zip_and_unix_tar_roundtrip_with_modes_and_inventory() {
    for kind in [
        FixtureKind::WindowsZip,
        FixtureKind::LinuxTarGz,
        FixtureKind::MacosTarGz,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let fixture = app_fixture(kind, "0.51.0");
        let archive = build_app_archive(dir.path(), kind, &fixture);
        let plan = Extractor::new()
            .inspect_app(&archive, fixture.format, &fixture.platform, "0.51.0")
            .unwrap();
        assert!(plan.archive_bytes > 0 && plan.expanded_bytes > 0 && plan.entry_count > 0);
        let dest = tempfile::tempdir().unwrap();
        let mut progress = Vec::new();
        let extracted = Extractor::new()
            .extract_app(
                &archive,
                fixture.format,
                &fixture.platform,
                "0.51.0",
                dest.path(),
                &mut |done, total| {
                    progress.push((done, total));
                    assert!(done <= total);
                },
                &CancelToken::new(),
            )
            .unwrap();
        assert!(extracted.payload_root.is_dir());
        assert!(extracted.executable_rel.to_str().unwrap().contains("utterlane"));
        assert!(extracted.package_manifest.is_file());
        verify_app_payload(&extracted, &fixture.platform, "0.51.0").unwrap();
        assert!(!progress.is_empty());
        assert!(progress.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        assert_eq!(progress.last().unwrap().0, plan.expanded_bytes);

        let (engine_path, entry, format) =
            valid_engine_archive(dir.path(), kind.platform(), None);
        let edest = tempfile::tempdir().unwrap();
        let engine = Extractor::new()
            .extract_engine(
                &engine_path,
                format,
                kind.platform(),
                edest.path(),
                &mut |_, _| {},
                &CancelToken::new(),
            )
            .unwrap();
        verify_engine_payload(&engine, &entry, kind.platform()).unwrap();
    }
}

#[derive(Clone, Copy, Debug)]
enum Case {
    Traversal,
    Absolute,
    BackslashDrive,
    Duplicate,
    CaseCollision,
    Symlink,
    Hardlink,
    ReparseFlag,
    UnexpectedTopLevel,
    ExtraPayloadFile,
    Gguf,
    TooManyEntries,
    TooLargeExpanded,
    SingleFileTooLarge,
    PerFileHashMismatch,
    PackageManifestMismatch,
    WrongEngineIdentity,
}

fn bad_archive(dir: &Path, case: Case) -> (PathBuf, AppFixture, ArchiveLimits) {
    let kind = FixtureKind::WindowsZip;
    let mut fixture = app_fixture(kind, "0.51.0");
    let root = format!("Utterlane-Desktop-0.51.0-{}", fixture.platform);
    let mut limits = ArchiveLimits::default();
    let mut zip_entries: Option<Vec<(String, Vec<u8>, Option<u32>)>> = None;
    let mut tar_entries: Option<Vec<(String, Vec<u8>, u32, tar::EntryType, Option<&'static str>)>> = None;
    let mut extra_entry: Option<(String, Vec<u8>, Option<u32>)> = None;
    match case {
        Case::Traversal => {
            extra_entry = Some(("../escape.txt".into(), b"escape".to_vec(), None));
        }
        Case::Absolute => {
            extra_entry = Some(("/abs-escape.txt".into(), b"escape".to_vec(), None));
        }
        Case::BackslashDrive => {
            extra_entry = Some(("C:\\escape.txt".into(), b"escape".to_vec(), None));
        }
        Case::Duplicate => {
            let fixture = app_fixture(FixtureKind::LinuxTarGz, "0.51.0");
            let root = format!("Utterlane-Desktop-0.51.0-{}", fixture.platform);
            let mut entries: Vec<_> = fixture
                .files
                .iter()
                .map(|(rel, (data, mode))| (rel.clone(), data.clone(), *mode))
                .collect();
            entries.push(entries[0].clone());
            let path = dir.join("bad-duplicate.tar.gz");
            write_tar_gz(&path, &root, &entries);
            return (path, fixture, limits);
        }
        Case::CaseCollision => {
            extra_entry = Some(("Utterlane.exe".into(), b"collision".to_vec(), None));
        }
        Case::Symlink => {
            let fixture = app_fixture(FixtureKind::LinuxTarGz, "0.51.0");
            let root = format!("Utterlane-Desktop-0.51.0-{}", fixture.platform);
            let path = dir.join("bad-symlink.tar.gz");
            let mut tar_bytes = Vec::new();
            {
                let mut builder = tar::Builder::new(&mut tar_bytes);
                for (rel, (data, mode)) in &fixture.files {
                    raw_tar_entry(
                        &mut builder,
                        &format!("{root}/{rel}"),
                        data,
                        mode.unwrap_or(0o644),
                        tar::EntryType::Regular,
                        None,
                    );
                }
                raw_tar_entry(
                    &mut builder,
                    &format!("{root}/link"),
                    b"",
                    0o777,
                    tar::EntryType::Symlink,
                    Some("/etc/passwd"),
                );
                builder.finish().unwrap();
            }
            let mut encoder =
                GzEncoder::new(fs::File::create(&path).unwrap(), Compression::default());
            encoder.write_all(&tar_bytes).unwrap();
            encoder.finish().unwrap();
            return (path, fixture, limits);
        }
        Case::Hardlink => {
            let fixture = app_fixture(FixtureKind::LinuxTarGz, "0.51.0");
            let root = format!("Utterlane-Desktop-0.51.0-{}", fixture.platform);
            let path = dir.join("bad-hardlink.tar.gz");
            let mut tar_bytes = Vec::new();
            {
                let mut builder = tar::Builder::new(&mut tar_bytes);
                for (rel, (data, mode)) in &fixture.files {
                    raw_tar_entry(
                        &mut builder,
                        &format!("{root}/{rel}"),
                        data,
                        mode.unwrap_or(0o644),
                        tar::EntryType::Regular,
                        None,
                    );
                }
                raw_tar_entry(
                    &mut builder,
                    &format!("{root}/link"),
                    b"",
                    0o644,
                    tar::EntryType::Link,
                    Some("utterlane.exe"),
                );
                builder.finish().unwrap();
            }
            let mut encoder =
                GzEncoder::new(fs::File::create(&path).unwrap(), Compression::default());
            encoder.write_all(&tar_bytes).unwrap();
            encoder.finish().unwrap();
            return (path, fixture, limits);
        }
        Case::ReparseFlag => {
            let fixture = app_fixture(FixtureKind::LinuxTarGz, "0.51.0");
            let root = format!("Utterlane-Desktop-0.51.0-{}", fixture.platform);
            let path = dir.join("bad-fifo.tar.gz");
            let mut tar_bytes = Vec::new();
            {
                let mut builder = tar::Builder::new(&mut tar_bytes);
                for (rel, (data, mode)) in &fixture.files {
                    raw_tar_entry(
                        &mut builder,
                        &format!("{root}/{rel}"),
                        data,
                        mode.unwrap_or(0o644),
                        tar::EntryType::Regular,
                        None,
                    );
                }
                raw_tar_entry(
                    &mut builder,
                    &format!("{root}/fifo"),
                    b"",
                    0o644,
                    tar::EntryType::Fifo,
                    None,
                );
                builder.finish().unwrap();
            }
            let mut encoder =
                GzEncoder::new(fs::File::create(&path).unwrap(), Compression::default());
            encoder.write_all(&tar_bytes).unwrap();
            encoder.finish().unwrap();
            return (path, fixture, limits);
        }
        Case::UnexpectedTopLevel => {
            extra_entry = Some(("evil.txt".into(), b"evil".to_vec(), None));
        }
        Case::ExtraPayloadFile => {
            extra_entry = Some(("crispasr/extra.bin".into(), b"extra".to_vec(), None));
        }
        Case::Gguf => {
            extra_entry = Some(("crispasr/model.gguf".into(), b"GGUF".to_vec(), None));
        }
        Case::TooManyEntries => {
            limits.max_entries = 1;
        }
        Case::TooLargeExpanded => {
            limits.max_expanded_bytes = 1;
        }
        Case::SingleFileTooLarge => {
            limits.max_single_file_bytes = 1;
        }
        Case::PerFileHashMismatch => {
            let manifest = fixture.files.get_mut("manifest.json").unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&manifest.0).unwrap();
            value["files"][0]["sha256"] = serde_json::json!("0".repeat(64));
            manifest.0 = serde_json::to_vec(&value).unwrap();
        }
        Case::PackageManifestMismatch => {
            let manifest = fixture.files.get_mut("manifest.json").unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&manifest.0).unwrap();
            value["version"] = serde_json::json!("0.50.0");
            manifest.0 = serde_json::to_vec(&value).unwrap();
        }
        Case::WrongEngineIdentity => {
            let path = dir.join("bad-engine.zip");
            let (path_entry, mut entry, format) =
                valid_engine_archive(dir, "windows-x64", None);
            // Rebuild with an identity that is valid but does not match the manifest entry.
            let mut bogus = entry.clone();
            bogus.engine_id = update::derive_engine_id(&"e".repeat(40), &"f".repeat(40)).unwrap();
            let _ = path_entry;
            let _ = format;
            let (wrong_path, _, _) = valid_engine_archive(dir, "windows-x64", Some(|id| {
                id.engine_id = update::derive_engine_id(&"e".repeat(40), &"f".repeat(40)).unwrap();
                id.crispasr_revision = "e".repeat(40);
                id.ggml_revision = "f".repeat(40);
            }));
            // Keep the old manifest entry while extracting the new archive root name.
            return (wrong_path, fixture, limits);
        }
    }
    if let Some(entries) = zip_entries {
        let path = dir.join("bad.zip");
        write_zip(&path, &root, &entries);
        return (path, fixture, limits);
    }
    if let Some((rel, data, mode)) = extra_entry {
        let path = dir.join("bad.zip");
        let mut entries: Vec<_> = fixture
            .files
            .iter()
            .map(|(rel, (data, mode))| (rel.clone(), data.clone(), *mode))
            .collect();
        entries.push((rel, data, mode));
        write_zip(&path, &root, &entries);
        return (path, fixture, limits);
    }
    let path = build_app_archive(dir, kind, &fixture);
    let _ = tar_entries;
    (path, fixture, limits)
}

#[test]
fn archive_rejects_unsafe_entries_bounds_weights_and_corruption() {
    for case in [
        Case::Traversal,
        Case::Absolute,
        Case::BackslashDrive,
        Case::Duplicate,
        Case::CaseCollision,
        Case::Symlink,
        Case::Hardlink,
        Case::ReparseFlag,
        Case::UnexpectedTopLevel,
        Case::ExtraPayloadFile,
        Case::Gguf,
        Case::TooManyEntries,
        Case::TooLargeExpanded,
        Case::SingleFileTooLarge,
        Case::PerFileHashMismatch,
        Case::PackageManifestMismatch,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (path, fixture, limits) = bad_archive(dir.path(), case);
        let dest = tempfile::tempdir().unwrap();
        let format = if path.extension().and_then(|value| value.to_str()) == Some("zip") {
            ArchiveFormat::Zip
        } else {
            ArchiveFormat::TarGz
        };
        let platform = fixture.platform.as_str();
        let extractor = Extractor { limits };
        let extracted = extractor.extract_app(
            &path,
            format,
            platform,
            "0.51.0",
            dest.path(),
            &mut |_, _| {},
            &CancelToken::new(),
        );
        let extraction_failed = extracted.is_err();
        let result = extracted.and_then(|app| {
            verify_app_payload(&app, &fixture.platform, "0.51.0").map(|()| app)
        });
        assert!(result.is_err(), "{case:?} should be rejected");
        if extraction_failed {
            let leftovers: Vec<_> = fs::read_dir(dest.path())
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert!(leftovers.is_empty(), "{case:?} left staging content: {leftovers:?}");
        }
        assert!(!dir.path().join("escape.txt").exists());
    }
    // Wrong engine identity is verified against the engine entry, not as an app archive.
    let dir = tempfile::tempdir().unwrap();
    let (path, entry, format) = valid_engine_archive(dir.path(), "windows-x64", Some(|id| {
        id.engine_id = update::derive_engine_id(&"e".repeat(40), &"f".repeat(40)).unwrap();
        id.crispasr_revision = "e".repeat(40);
        id.ggml_revision = "f".repeat(40);
    }));
    let dest = tempfile::tempdir().unwrap();
    let engine = Extractor::new()
        .extract_engine(
            &path,
            format,
            "windows-x64",
            dest.path(),
            &mut |_, _| {},
            &CancelToken::new(),
        )
        .unwrap();
    let mut mismatched = entry;
    mismatched.engine_id = update::derive_engine_id(&"1".repeat(40), &"2".repeat(40)).unwrap();
    assert!(verify_engine_payload(&engine, &mismatched, "windows-x64").is_err());

    let mut cancelled = CancelToken::new();
    cancelled.cancel();
    let valid_dir = tempfile::tempdir().unwrap();
    let fixture = app_fixture(FixtureKind::WindowsZip, "0.51.0");
    let archive = build_app_archive(valid_dir.path(), FixtureKind::WindowsZip, &fixture);
    let dest = tempfile::tempdir().unwrap();
    assert!(matches!(
        Extractor::new().extract_app(
            &archive,
            ArchiveFormat::Zip,
            "windows-x64",
            "0.51.0",
            dest.path(),
            &mut |_, _| {},
            &cancelled,
        ),
        Err(UpdateError::Cancelled)
    ));
    assert!(ensure_free_space(Path::new("Z:/definitely/missing"), 1).is_err());
    assert!(ensure_free_space(&tempfile::tempdir().unwrap().path(), u64::MAX).is_err());
    assert!(ensure_free_space(&tempfile::tempdir().unwrap().path(), 1).is_ok());
}
