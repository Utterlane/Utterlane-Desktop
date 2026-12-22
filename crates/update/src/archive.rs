use crate::{ArchiveFormat, CancelToken, EngineRelease, UpdateError};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug)]
pub struct ArchiveLimits {
    pub max_entries: usize,
    pub max_expanded_bytes: u64,
    pub max_single_file_bytes: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_entries: 20_000,
            max_expanded_bytes: 8 * 1024 * 1024 * 1024,
            max_single_file_bytes: 4 * 1024 * 1024 * 1024,
        }
    }
}

pub struct Extractor {
    pub limits: ArchiveLimits,
}

pub struct ExtractedApp {
    pub payload_root: PathBuf,
    pub executable_rel: PathBuf,
    pub package_manifest: PathBuf,
}

pub struct ExtractedEngine {
    pub engine_root: PathBuf,
    pub identity: local_asr::engine::EngineIdentity,
}

#[derive(Clone, Copy, Debug)]
pub struct AppArchivePlan {
    pub expanded_bytes: u64,
    pub archive_bytes: u64,
    pub entry_count: usize,
}

#[derive(Clone, Debug)]
struct PlannedEntry {
    index: usize,
    rel: String,
    is_dir: bool,
    bytes: u64,
    mode: Option<u32>,
}

struct ArchivePlan {
    root_name: String,
    entries: Vec<PlannedEntry>,
    expanded_bytes: u64,
}

struct CreatedRoot {
    path: PathBuf,
    armed: bool,
}

impl Drop for CreatedRoot {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

fn safe_path(raw: &str) -> Result<String, UpdateError> {
    if raw.is_empty()
        || raw.len() > 4096
        || raw.starts_with('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.chars().any(char::is_control)
    {
        return Err(UpdateError::Archive("Unsafe archive entry path.".into()));
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(UpdateError::Archive("Unsafe archive entry path.".into()));
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(UpdateError::Archive("Unsafe archive entry path.".into()));
        }
        if segment.to_ascii_lowercase().ends_with(".gguf") {
            return Err(UpdateError::Archive(
                "Model weights are not allowed in update archives.".into(),
            ));
        }
    }
    Ok(trimmed.to_owned())
}

fn archive_format_for(platform: &str) -> Option<ArchiveFormat> {
    match platform {
        "windows-x64" => Some(ArchiveFormat::Zip),
        "linux-x64" | "macos-arm64" | "macos-x64" => Some(ArchiveFormat::TarGz),
        _ => None,
    }
}

fn is_unix_codec_library(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("lib") else {
        return false;
    };
    let Some((base, suffix)) = rest.split_once(".so").or_else(|| rest.split_once('.')) else {
        return false;
    };
    matches!(base, "avformat" | "avcodec" | "avutil" | "swresample")
        && (rest.contains(".so") || rest.contains(".dylib"))
        && (suffix.is_empty()
            || suffix.starts_with('.')
            || suffix.starts_with("-")
            || suffix.contains(".dylib"))
}

fn validate_app_path(platform: &str, rel: &str) -> Result<(), UpdateError> {
    if rel.is_empty() {
        return Err(UpdateError::Archive("Unexpected archive root entry.".into()));
    }
    match platform {
        "windows-x64" => {
            let first = rel.split('/').next().unwrap_or_default();
            let allowed_dir = matches!(first, "crispasr" | "licenses" | "hud");
            let allowed_file = matches!(
                rel,
                "manifest.json"
                    | "engine.json"
                    | "utterlane.exe"
                    | "utterlane-updater.exe"
                    | "utterlane-audio-codec.exe"
                    | "avcodec-62.dll"
                    | "avformat-62.dll"
                    | "avutil-60.dll"
                    | "swresample-6.dll"
                    | "NOTICE"
                    | "README.txt"
                    | "LICENSE"
            );
            (allowed_dir || allowed_file).then_some(()).ok_or_else(|| {
                UpdateError::Archive("Unexpected top-level entry in app archive.".into())
            })
        }
        "linux-x64" => {
            let first = rel.split('/').next().unwrap_or_default();
            let allowed_dir = matches!(first, "crispasr" | "licenses" | "hud" | "native");
            let allowed_file = matches!(
                rel,
                "manifest.json"
                    | "engine.json"
                    | "utterlane-updater"
                    | "utterlane-audio-codec"
                    | "utterlane"
                    | "NOTICE"
                    | "README.txt"
                    | "LICENSE"
            ) || (rel == first && is_unix_codec_library(rel));
            (allowed_dir || allowed_file).then_some(()).ok_or_else(|| {
                UpdateError::Archive("Unexpected top-level entry in app archive.".into())
            })
        }
        "macos-arm64" | "macos-x64" => {
            if rel == "manifest.json" {
                return Ok(());
            }
            let rest = rel
                .strip_prefix("Utterlane.app/Contents/")
                .ok_or_else(|| {
                    UpdateError::Archive("Unexpected top-level entry in app archive.".into())
                })?;
            if rest == "Info.plist"
                || rest.starts_with("MacOS/")
                || rest.starts_with("Resources/licenses/")
            {
                Ok(())
            } else {
                Err(UpdateError::Archive(
                    "Unexpected entry in macOS application bundle.".into(),
                ))
            }
        }
        _ => Err(UpdateError::Invalid("Unsupported update platform.".into())),
    }
}

fn validate_engine_path(rel: &str) -> Result<(), UpdateError> {
    if rel.is_empty() {
        return Err(UpdateError::Archive("Unexpected archive root entry.".into()));
    }
    if rel == "engine.json" || rel == "crispasr" || rel.starts_with("crispasr/") {
        Ok(())
    } else {
        Err(UpdateError::Archive(
            "Unexpected top-level entry in engine archive.".into(),
        ))
    }
}

fn validate_mode(mode: Option<u32>, is_dir: bool) -> Result<Option<u32>, UpdateError> {
    let Some(mode) = mode else {
        return Ok(None);
    };
    let kind = mode & 0o170000;
    let allowed_kind = match kind {
        0 => true,
        0o100000 => !is_dir,
        0o040000 => is_dir,
        _ => false,
    };
    if !allowed_kind || mode & 0o7000 != 0 {
        return Err(UpdateError::Archive(
            "Archive entry has a link or special file mode.".into(),
        ));
    }
    Ok(Some(mode & 0o777))
}

fn build_plan(
    raw_entries: Vec<(usize, String, bool, u64, Option<u32>)>,
    limits: ArchiveLimits,
    root_name: &str,
    layout: &dyn Fn(&str) -> Result<(), UpdateError>,
) -> Result<ArchivePlan, UpdateError> {
    if raw_entries.len() > limits.max_entries {
        return Err(UpdateError::Archive("Archive contains too many entries.".into()));
    }
    if raw_entries.is_empty() {
        return Err(UpdateError::Archive("Archive is empty.".into()));
    }
    let prefix = format!("{root_name}/");
    let mut entries = Vec::with_capacity(raw_entries.len());
    let mut expanded = 0u64;
    let mut keys: BTreeMap<String, bool> = BTreeMap::new();
    for (index, raw, is_dir, bytes, mode) in raw_entries {
        let normalized = safe_path(&raw)?;
        let rel = if normalized == root_name {
            if !is_dir {
                return Err(UpdateError::Archive("Archive root must be a directory.".into()));
            }
            String::new()
        } else if let Some(rest) = normalized.strip_prefix(&prefix) {
            if rest.is_empty() {
                if !is_dir {
                    return Err(UpdateError::Archive("Archive root must be a directory.".into()));
                }
                String::new()
            } else {
                rest.to_owned()
            }
        } else {
            return Err(UpdateError::Archive(
                "Archive entry is outside its single top-level root.".into(),
            ));
        };
        if !rel.is_empty() {
            layout(&rel)?;
        }
        let mode = validate_mode(mode, is_dir)?;
        if is_dir {
            if bytes != 0 {
                return Err(UpdateError::Archive("Directory entry has non-zero size.".into()));
            }
        } else {
            if bytes > limits.max_single_file_bytes {
                return Err(UpdateError::Archive("Archive file exceeds its size limit.".into()));
            }
            expanded = expanded
                .checked_add(bytes)
                .filter(|total| *total <= limits.max_expanded_bytes)
                .ok_or_else(|| UpdateError::Archive("Expanded archive exceeds its size limit.".into()))?;
            if mode == Some(0) {
                return Err(UpdateError::Archive("Invalid archive file mode.".into()));
            }
        }
        if !rel.is_empty() {
            let key = rel.to_ascii_lowercase();
            if keys.insert(key, is_dir).is_some() {
                return Err(UpdateError::Archive(
                    "Duplicate or case-colliding archive entries.".into(),
                ));
            }
        }
        entries.push(PlannedEntry {
            index,
            rel,
            is_dir,
            bytes,
            mode,
        });
    }
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        let key = entry.rel.to_ascii_lowercase();
        for (position, _) in key.match_indices('/') {
            if keys.get(&key[..position]) == Some(&false) {
                return Err(UpdateError::Archive("Colliding archive file and directory.".into()));
            }
        }
    }
    Ok(ArchivePlan {
        root_name: root_name.to_owned(),
        entries,
        expanded_bytes: expanded,
    })
}

fn collect_zip(
    archive_path: &Path,
    limits: ArchiveLimits,
    root_name: &str,
    layout: &dyn Fn(&str) -> Result<(), UpdateError>,
    cancel: &CancelToken,
) -> Result<ArchivePlan, UpdateError> {
    cancel.check()?;
    let file = File::open(archive_path)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|_| UpdateError::Archive("Malformed ZIP archive.".into()))?;
    if archive.len() > limits.max_entries {
        return Err(UpdateError::Archive("Archive contains too many entries.".into()));
    }
    let mut raw = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        cancel.check()?;
        let entry = archive
            .by_index_raw(index)
            .map_err(|_| UpdateError::Archive("Malformed ZIP entry.".into()))?;
        if entry.encrypted() {
            return Err(UpdateError::Archive("Encrypted archives are not supported.".into()));
        }
        if !matches!(
            entry.compression(),
            zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
        ) {
            return Err(UpdateError::Archive("Unsupported ZIP compression method.".into()));
        }
        let name = std::str::from_utf8(entry.name_raw())
            .map_err(|_| UpdateError::Archive("Archive entry name is not UTF-8.".into()))?
            .to_owned();
        let is_dir = entry.is_dir() || name.ends_with('/');
        raw.push((index, name, is_dir, entry.size(), entry.unix_mode()));
    }
    build_plan(raw, limits, root_name, layout)
}

fn collect_tar(
    archive_path: &Path,
    limits: ArchiveLimits,
    root_name: &str,
    layout: &dyn Fn(&str) -> Result<(), UpdateError>,
    cancel: &CancelToken,
) -> Result<ArchivePlan, UpdateError> {
    cancel.check()?;
    let file = File::open(archive_path)?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let mut raw = Vec::new();
    let entries = archive
        .entries()
        .map_err(|_| UpdateError::Archive("Malformed tar.gz archive.".into()))?;
    for (index, entry) in entries.enumerate() {
        cancel.check()?;
        if index >= limits.max_entries {
            return Err(UpdateError::Archive("Archive contains too many entries.".into()));
        }
        let entry = entry.map_err(|_| UpdateError::Archive("Malformed tar entry.".into()))?;
        let header = entry.header();
        let entry_type = header.entry_type();
        let is_dir = match entry_type {
            tar::EntryType::Directory => true,
            tar::EntryType::Regular | tar::EntryType::Continuous => false,
            _ => {
                return Err(UpdateError::Archive(
                    "Archive entry has a link or special file type.".into(),
                ));
            }
        };
        let name = std::str::from_utf8(&entry.path_bytes())
            .map_err(|_| UpdateError::Archive("Archive entry name is not UTF-8.".into()))?
            .to_owned();
        let bytes = header
            .size()
            .map_err(|_| UpdateError::Archive("Malformed tar entry size.".into()))?;
        let mode = header
            .mode()
            .map_err(|_| UpdateError::Archive("Malformed tar entry mode.".into()))?;
        raw.push((index, name, is_dir, bytes, Some(mode)));
    }
    build_plan(raw, limits, root_name, layout)
}

fn ensure_archive_dir(root: &Path, rel: &str) -> Result<(), UpdateError> {
    if rel.is_empty() {
        return Ok(());
    }
    let mut current = root.to_path_buf();
    for segment in rel.split('/') {
        if segment.is_empty() {
            return Err(UpdateError::Archive("Invalid archive directory path.".into()));
        }
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link_or_reparse(&metadata) || !metadata.is_dir() {
                    return Err(UpdateError::Archive("Archive path collision.".into()));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&current, fs::Permissions::from_mode(0o755))?;
                }
            }
            Err(error) => return Err(UpdateError::Io(error)),
        }
    }
    Ok(())
}

fn write_file_from_reader(
    reader: &mut dyn Read,
    path: &Path,
    expected_bytes: u64,
    mode: Option<u32>,
    total: u64,
    processed: &mut u64,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &CancelToken,
) -> Result<(), UpdateError> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut buffer = [0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        cancel.check()?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        written = written
            .checked_add(read as u64)
            .filter(|count| *count <= expected_bytes)
            .ok_or_else(|| UpdateError::Archive("Archive entry is larger than declared.".into()))?;
        file.write_all(&buffer[..read])?;
        *processed = processed.saturating_add(read as u64).min(total);
        progress(*processed, total);
    }
    if written != expected_bytes {
        return Err(UpdateError::Archive("Archive entry is truncated.".into()));
    }
    file.flush()?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

fn extract_zip(
    archive_path: &Path,
    plan: &ArchivePlan,
    destination: &Path,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &CancelToken,
) -> Result<PathBuf, UpdateError> {
    let file = File::open(archive_path)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|_| UpdateError::Archive("Malformed ZIP archive.".into()))?;
    if archive.len() != plan.entries.len() {
        return Err(UpdateError::Archive("Archive changed during extraction.".into()));
    }
    let root_path = destination.join(&plan.root_name);
    fs::create_dir(&root_path)?;
    let mut guard = CreatedRoot {
        path: root_path.clone(),
        armed: true,
    };
    let mut processed = 0u64;
    progress(0, plan.expanded_bytes);
    for planned in &plan.entries {
        cancel.check()?;
        if planned.index >= archive.len() {
            return Err(UpdateError::Archive("Archive changed during extraction.".into()));
        }
        let mut entry = archive
            .by_index(planned.index)
            .map_err(|_| UpdateError::Archive("Malformed ZIP entry.".into()))?;
        let name = std::str::from_utf8(entry.name_raw())
            .map_err(|_| UpdateError::Archive("Archive entry name is not UTF-8.".into()))?
            .trim_end_matches('/')
            .to_owned();
        let rel = if name == plan.root_name {
            ""
        } else {
            name.strip_prefix(&format!("{}/", plan.root_name))
                .ok_or_else(|| UpdateError::Archive("Archive changed during extraction.".into()))?
        };
        let entry_is_dir = entry.is_dir() || entry.name_raw().ends_with(b"/");
        if rel != planned.rel
            || entry_is_dir != planned.is_dir
            || entry.size() != planned.bytes
            || validate_mode(entry.unix_mode(), entry_is_dir)? != planned.mode
        {
            return Err(UpdateError::Archive("Archive changed during extraction.".into()));
        }
        if planned.is_dir {
            ensure_archive_dir(&root_path, &planned.rel)?;
            continue;
        }
        let parent = planned.rel.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
        ensure_archive_dir(&root_path, parent)?;
        let path = root_path.join(&planned.rel);
        write_file_from_reader(
            &mut entry,
            &path,
            planned.bytes,
            planned.mode,
            plan.expanded_bytes,
            &mut processed,
            progress,
            cancel,
        )?;
        let metadata = fs::symlink_metadata(&path)?;
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return Err(UpdateError::Archive("Extracted entry is not a regular file.".into()));
        }
    }
    guard.armed = false;
    Ok(root_path)
}

fn extract_tar(
    archive_path: &Path,
    plan: &ArchivePlan,
    destination: &Path,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &CancelToken,
) -> Result<PathBuf, UpdateError> {
    let file = File::open(archive_path)?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|_| UpdateError::Archive("Malformed tar.gz archive.".into()))?;
    let root_path = destination.join(&plan.root_name);
    fs::create_dir(&root_path)?;
    let mut guard = CreatedRoot {
        path: root_path.clone(),
        armed: true,
    };
    let mut processed = 0u64;
    progress(0, plan.expanded_bytes);
    let mut seen = 0usize;
    for (index, entry) in entries.enumerate() {
        cancel.check()?;
        let mut entry = entry.map_err(|_| UpdateError::Archive("Malformed tar entry.".into()))?;
        let planned = plan
            .entries
            .get(index)
            .ok_or_else(|| UpdateError::Archive("Archive changed during extraction.".into()))?;
        if planned.index != index {
            return Err(UpdateError::Archive("Archive changed during extraction.".into()));
        }
        let header = entry.header();
        let is_dir = match header.entry_type() {
            tar::EntryType::Directory => true,
            tar::EntryType::Regular | tar::EntryType::Continuous => false,
            _ => {
                return Err(UpdateError::Archive(
                    "Archive entry has a link or special file type.".into(),
                ));
            }
        };
        let name = std::str::from_utf8(&entry.path_bytes())
            .map_err(|_| UpdateError::Archive("Archive entry name is not UTF-8.".into()))?
            .trim_end_matches('/')
            .to_owned();
        let rel = if name == plan.root_name {
            ""
        } else {
            name.strip_prefix(&format!("{}/", plan.root_name))
                .ok_or_else(|| UpdateError::Archive("Archive changed during extraction.".into()))?
        };
        let size = header
            .size()
            .map_err(|_| UpdateError::Archive("Malformed tar entry size.".into()))?;
        let mode = header
            .mode()
            .map_err(|_| UpdateError::Archive("Malformed tar entry mode.".into()))?;
        if rel != planned.rel
            || is_dir != planned.is_dir
            || size != planned.bytes
            || validate_mode(Some(mode), is_dir)? != planned.mode
        {
            return Err(UpdateError::Archive("Archive changed during extraction.".into()));
        }
        if planned.is_dir {
            ensure_archive_dir(&root_path, &planned.rel)?;
            seen += 1;
            continue;
        }
        let parent = planned.rel.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
        ensure_archive_dir(&root_path, parent)?;
        let path = root_path.join(&planned.rel);
        write_file_from_reader(
            &mut entry,
            &path,
            planned.bytes,
            planned.mode,
            plan.expanded_bytes,
            &mut processed,
            progress,
            cancel,
        )?;
        let metadata = fs::symlink_metadata(&path)?;
        if is_link_or_reparse(&metadata) || !metadata.is_file() {
            return Err(UpdateError::Archive("Extracted entry is not a regular file.".into()));
        }
        seen += 1;
    }
    if seen != plan.entries.len() {
        return Err(UpdateError::Archive("Archive changed during extraction.".into()));
    }
    guard.armed = false;
    Ok(root_path)
}

fn discover_engine_root(
    archive: &Path,
    format: ArchiveFormat,
    platform: &str,
    cancel: &CancelToken,
) -> Result<String, UpdateError> {
    cancel.check()?;
    let first = match format {
        ArchiveFormat::Zip => {
            let file = File::open(archive)?;
            let mut zip = zip::ZipArchive::new(file)
                .map_err(|_| UpdateError::Archive("Malformed ZIP archive.".into()))?;
            if zip.is_empty() {
                return Err(UpdateError::Archive("Archive is empty.".into()));
            }
            let entry = zip
                .by_index_raw(0)
                .map_err(|_| UpdateError::Archive("Malformed ZIP entry.".into()))?;
            std::str::from_utf8(entry.name_raw())
                .map_err(|_| UpdateError::Archive("Archive entry name is not UTF-8.".into()))?
                .to_owned()
        }
        ArchiveFormat::TarGz => {
            let file = File::open(archive)?;
            let decoder = GzDecoder::new(file);
            let mut archive = tar::Archive::new(decoder);
            let mut entries = archive
                .entries()
                .map_err(|_| UpdateError::Archive("Malformed tar.gz archive.".into()))?;
            let entry = entries
                .next()
                .ok_or_else(|| UpdateError::Archive("Archive is empty.".into()))?
                .map_err(|_| UpdateError::Archive("Malformed tar entry.".into()))?;
            std::str::from_utf8(&entry.path_bytes())
                .map_err(|_| UpdateError::Archive("Archive entry name is not UTF-8.".into()))?
                .to_owned()
        }
    };
    let first = safe_path(&first)?;
    let root = first.split('/').next().unwrap_or_default();
    let suffix = format!("-{platform}");
    let middle = root
        .strip_prefix("Utterlane-CrispASR-")
        .and_then(|rest| rest.strip_suffix(&suffix))
        .ok_or_else(|| UpdateError::Archive("Unexpected engine archive root.".into()))?;
    if !middle.starts_with("crispasr-")
        || !middle.contains("-ggml-")
        || !middle
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
    {
        return Err(UpdateError::Archive("Unexpected engine archive root.".into()));
    }
    Ok(root.to_owned())
}

impl Default for Extractor {
    fn default() -> Self {
        Self::new()
    }
}

fn platform_paths(platform: &str) -> Option<(PathBuf, PathBuf, PathBuf)> {
    match platform {
        "windows-x64" => Some((
            PathBuf::from("utterlane.exe"),
            PathBuf::from("Utterlane-Desktop"),
            PathBuf::from("engine.json"),
        )),
        "linux-x64" => Some((
            PathBuf::from("utterlane"),
            PathBuf::from("Utterlane-Desktop"),
            PathBuf::from("engine.json"),
        )),
        "macos-arm64" | "macos-x64" => Some((
            PathBuf::from("Utterlane.app/Contents/MacOS/utterlane"),
            PathBuf::from("Utterlane.app/Contents/MacOS"),
            PathBuf::from("Utterlane.app/Contents/MacOS/engine.json"),
        )),
        _ => None,
    }
}

impl Extractor {
    pub fn new() -> Self {
        Self {
            limits: ArchiveLimits::default(),
        }
    }

    pub fn extract_app(
        &self,
        archive: &Path,
        format: ArchiveFormat,
        platform: &str,
        version: &str,
        destination: &Path,
        progress: &mut dyn FnMut(u64, u64),
        cancel: &CancelToken,
    ) -> Result<ExtractedApp, UpdateError> {
        cancel.check()?;
        let expected_format = archive_format_for(platform)
            .ok_or_else(|| UpdateError::Invalid("Unsupported update platform.".into()))?;
        if format != expected_format {
            return Err(UpdateError::Archive("Archive format does not match the platform.".into()));
        }
        if version.is_empty()
            || version.len() > 64
            || version
                .chars()
                .any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+')))
        {
            return Err(UpdateError::Invalid("Invalid app version.".into()));
        }
        let destination_meta = fs::symlink_metadata(destination)?;
        if is_link_or_reparse(&destination_meta) || !destination_meta.is_dir() {
            return Err(UpdateError::Archive(
                "Extraction destination must be a regular directory.".into(),
            ));
        }
        let root_name = format!("Utterlane-Desktop-{version}-{platform}");
        let layout = |rel: &str| validate_app_path(platform, rel);
        let plan = match format {
            ArchiveFormat::Zip => collect_zip(archive, self.limits, &root_name, &layout, cancel)?,
            ArchiveFormat::TarGz => collect_tar(archive, self.limits, &root_name, &layout, cancel)?,
        };
        if fs::symlink_metadata(destination.join(&root_name)).is_ok() {
            return Err(UpdateError::Archive(
                "Extraction destination already contains the payload root.".into(),
            ));
        }
        let root = match format {
            ArchiveFormat::Zip => extract_zip(archive, &plan, destination, progress, cancel)?,
            ArchiveFormat::TarGz => extract_tar(archive, &plan, destination, progress, cancel)?,
        };
        let (executable_rel, _, _) = platform_paths(platform)
            .ok_or_else(|| UpdateError::Invalid("Unsupported update platform.".into()))?;
        Ok(ExtractedApp {
            package_manifest: root.join("manifest.json"),
            payload_root: root,
            executable_rel,
        })
    }

    pub fn extract_engine(
        &self,
        archive: &Path,
        format: ArchiveFormat,
        platform: &str,
        destination: &Path,
        progress: &mut dyn FnMut(u64, u64),
        cancel: &CancelToken,
    ) -> Result<ExtractedEngine, UpdateError> {
        cancel.check()?;
        let expected_format = archive_format_for(platform)
            .ok_or_else(|| UpdateError::Invalid("Unsupported update platform.".into()))?;
        if format != expected_format {
            return Err(UpdateError::Archive("Archive format does not match the platform.".into()));
        }
        let destination_meta = fs::symlink_metadata(destination)?;
        if is_link_or_reparse(&destination_meta) || !destination_meta.is_dir() {
            return Err(UpdateError::Archive(
                "Extraction destination must be a regular directory.".into(),
            ));
        }
        let root_name = discover_engine_root(archive, format, platform, cancel)?;
        let layout = |rel: &str| validate_engine_path(rel);
        let plan = match format {
            ArchiveFormat::Zip => collect_zip(archive, self.limits, &root_name, &layout, cancel)?,
            ArchiveFormat::TarGz => collect_tar(archive, self.limits, &root_name, &layout, cancel)?,
        };
        if fs::symlink_metadata(destination.join(&root_name)).is_ok() {
            return Err(UpdateError::Archive(
                "Extraction destination already contains the payload root.".into(),
            ));
        }
        let root = match format {
            ArchiveFormat::Zip => extract_zip(archive, &plan, destination, progress, cancel)?,
            ArchiveFormat::TarGz => extract_tar(archive, &plan, destination, progress, cancel)?,
        };
        let identity = local_asr::engine::read_identity_for_platform(&root, platform)
            .map_err(|_| UpdateError::Verification("Extracted engine identity is invalid.".into()))?;
        let expected_root = format!("Utterlane-CrispASR-{}-{platform}", identity.engine_id);
        if root.file_name().and_then(|name| name.to_str()) != Some(expected_root.as_str()) {
            let _ = fs::remove_dir_all(&root);
            return Err(UpdateError::Verification(
                "Engine archive root does not match its identity.".into(),
            ));
        }
        Ok(ExtractedEngine {
            engine_root: root,
            identity,
        })
    }

    pub fn inspect_app(
        &self,
        archive: &Path,
        format: ArchiveFormat,
        platform: &str,
        version: &str,
    ) -> Result<AppArchivePlan, UpdateError> {
        let expected_format = archive_format_for(platform)
            .ok_or_else(|| UpdateError::Invalid("Unsupported update platform.".into()))?;
        if format != expected_format {
            return Err(UpdateError::Archive("Archive format does not match the platform.".into()));
        }
        let archive_bytes = fs::metadata(archive)?.len();
        let root_name = format!("Utterlane-Desktop-{version}-{platform}");
        let layout = |rel: &str| validate_app_path(platform, rel);
        let cancel = CancelToken::new();
        let plan = match format {
            ArchiveFormat::Zip => collect_zip(archive, self.limits, &root_name, &layout, &cancel)?,
            ArchiveFormat::TarGz => collect_tar(archive, self.limits, &root_name, &layout, &cancel)?,
        };
        Ok(AppArchivePlan {
            expanded_bytes: plan.expanded_bytes,
            archive_bytes,
            entry_count: plan.entries.len(),
        })
    }
}

fn hash_regular_file(path: &Path, expected_bytes: u64) -> Result<String, UpdateError> {
    let metadata = fs::symlink_metadata(path)?;
    if is_link_or_reparse(&metadata) || !metadata.is_file() {
        return Err(UpdateError::Verification(
            "Update payload file is not a regular file.".into(),
        ));
    }
    if metadata.len() != expected_bytes {
        return Err(UpdateError::Verification(
            "Update payload file size differs from its manifest.".into(),
        ));
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > expected_bytes {
            return Err(UpdateError::Verification(
                "Update payload file grew while verifying.".into(),
            ));
        }
        hasher.update(&buffer[..read]);
    }
    if total != expected_bytes {
        return Err(UpdateError::Verification(
            "Update payload file was truncated while verifying.".into(),
        ));
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn insert_expected(
    expected: &mut BTreeMap<String, (u64, String, Option<u32>)>,
    platform: &str,
    path: &str,
    bytes: u64,
    sha256: &str,
    mode: Option<u32>,
) -> Result<(), UpdateError> {
    let normalized = safe_path(path)?;
    if normalized != path {
        return Err(UpdateError::Verification(
            "Package manifest contains an unsafe path.".into(),
        ));
    }
    if path == "manifest.json" {
        return Err(UpdateError::Verification(
            "Package manifest must not list itself.".into(),
        ));
    }
    validate_app_path(platform, path)
        .map_err(|_| UpdateError::Verification("Package manifest contains an unexpected path.".into()))?;
    if bytes == 0 {
        return Err(UpdateError::Verification("Package contains an empty file.".into()));
    }
    if let Some(mode) = mode
        && !matches!(mode, 0o644 | 0o755)
    {
        return Err(UpdateError::Verification("Invalid package file mode.".into()));
    }
    if expected
        .insert(path.to_owned(), (bytes, sha256.to_owned(), mode))
        .is_some()
    {
        return Err(UpdateError::Verification(
            "Package manifest lists a duplicate path.".into(),
        ));
    }
    Ok(())
}

fn valid_lower_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn verify_app_payload(
    app: &ExtractedApp,
    platform: &str,
    version: &str,
) -> Result<(), UpdateError> {
    let (executable_rel, _engine_root_rel, engine_json_rel) = platform_paths(platform)
        .ok_or_else(|| UpdateError::Invalid("Unsupported update platform.".into()))?;
    let manifest = fs::read(&app.package_manifest)
        .map_err(|_| UpdateError::Verification("Package manifest is missing.".into()))?;
    if manifest.len() > 8 * 1024 * 1024 {
        return Err(UpdateError::Verification("Package manifest is too large.".into()));
    }
    let value: serde_json::Value = serde_json::from_slice(&manifest)
        .map_err(|_| UpdateError::Verification("Package manifest is malformed.".into()))?;
    if value.get("version").and_then(serde_json::Value::as_str) != Some(version) {
        return Err(UpdateError::Verification(
            "Package manifest version differs from the release.".into(),
        ));
    }
    if let Some(claimed_platform) = value.get("platform").and_then(serde_json::Value::as_str)
        && claimed_platform != platform
    {
        return Err(UpdateError::Verification(
            "Package manifest platform differs from the release.".into(),
        ));
    }
    let files = value
        .get("files")
        .ok_or_else(|| UpdateError::Verification("Package manifest has no file list.".into()))?;
    let mut expected: BTreeMap<String, (u64, String, Option<u32>)> = BTreeMap::new();
    if let Some(array) = files.as_array() {
        for entry in array {
            let path = entry
                .get("path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| UpdateError::Verification("Invalid package manifest entry.".into()))?;
            let bytes = entry
                .get("bytes")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| UpdateError::Verification("Invalid package manifest size.".into()))?;
            let sha256 = entry
                .get("sha256")
                .and_then(serde_json::Value::as_str)
                .filter(|hash| valid_lower_sha(hash))
                .ok_or_else(|| UpdateError::Verification("Invalid package manifest hash.".into()))?;
            let mode = match entry.get("mode") {
                Some(value) => Some(
                    u32::try_from(
                        value
                            .as_u64()
                            .ok_or_else(|| UpdateError::Verification("Invalid package file mode.".into()))?,
                    )
                    .map_err(|_| UpdateError::Verification("Invalid package file mode.".into()))?,
                ),
                None => None,
            };
            insert_expected(&mut expected, platform, path, bytes, sha256, mode)?;
        }
    } else if let Some(object) = files.as_object() {
        for (path, entry) in object {
            let bytes = entry
                .get("bytes")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| UpdateError::Verification("Invalid package manifest size.".into()))?;
            let sha256 = entry
                .get("sha256")
                .and_then(serde_json::Value::as_str)
                .filter(|hash| valid_lower_sha(hash))
                .ok_or_else(|| UpdateError::Verification("Invalid package manifest hash.".into()))?;
            let mode = u32::try_from(
                entry
                    .get("mode")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or_else(|| UpdateError::Verification("Invalid package file mode.".into()))?,
            )
            .map_err(|_| UpdateError::Verification("Invalid package file mode.".into()))?;
            insert_expected(&mut expected, platform, path, bytes, sha256, Some(mode))?;
        }
    } else {
        return Err(UpdateError::Verification("Invalid package file list.".into()));
    }
    let helper = match platform {
        "windows-x64" => "utterlane-updater.exe",
        "linux-x64" => "utterlane-updater",
        "macos-arm64" | "macos-x64" => "Utterlane.app/Contents/MacOS/utterlane-updater",
        _ => return Err(UpdateError::Invalid("Unsupported update platform.".into())),
    };
    let executable_rel = executable_rel
        .to_str()
        .ok_or_else(|| UpdateError::Verification("Invalid executable path.".into()))?
        .replace('\\', "/");
    let engine_json_rel = engine_json_rel
        .to_str()
        .ok_or_else(|| UpdateError::Verification("Invalid engine identity path.".into()))?
        .replace('\\', "/");
    for required in [executable_rel.as_str(), helper, engine_json_rel.as_str()] {
        if !expected.contains_key(required) {
            return Err(UpdateError::Verification(
                "Package manifest is missing a required executable or engine identity.".into(),
            ));
        }
    }
    if platform != "windows-x64" {
        for (path, (_, _, mode)) in &expected {
            let Some(mode) = mode else {
                return Err(UpdateError::Verification(
                    "Package manifest is missing file modes.".into(),
                ));
            };
            if path == &executable_rel
                || path == helper
                || path.ends_with("/utterlane")
                || path.ends_with("/utterlane-updater")
                || path.ends_with("/crispasr")
            {
                if *mode != 0o755 {
                    return Err(UpdateError::Verification(
                        "Executable mode does not match the package layout.".into(),
                    ));
                }
            }
        }
    } else if expected.values().any(|(_, _, mode)| mode.is_some()) {
        return Err(UpdateError::Verification(
            "Windows package manifests do not carry Unix modes.".into(),
        ));
    }
    let mut seen_files = BTreeSet::new();
    let mut seen_dirs = BTreeSet::new();
    let mut stack = vec![app.payload_root.clone()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if is_link_or_reparse(&metadata) {
                return Err(UpdateError::Verification(
                    "Links are not allowed in an update payload.".into(),
                ));
            }
            let rel = path
                .strip_prefix(&app.payload_root)
                .ok()
                .and_then(|value| value.to_str())
                .map(|value| value.replace('\\', "/"))
                .ok_or_else(|| UpdateError::Verification("Invalid payload path.".into()))?;
            if metadata.is_dir() {
                seen_dirs.insert(rel);
                stack.push(path);
            } else if metadata.is_file() {
                if rel.to_ascii_lowercase().ends_with(".gguf") {
                    return Err(UpdateError::Verification(
                        "Model weights are not allowed in update payloads.".into(),
                    ));
                }
                seen_files.insert(rel);
            } else {
                return Err(UpdateError::Verification(
                    "Special files are not allowed in an update payload.".into(),
                ));
            }
        }
    }
    for file in &seen_files {
        if file != "manifest.json" && !expected.contains_key(file) {
            return Err(UpdateError::Verification(
                "Update payload contains an unexpected file.".into(),
            ));
        }
    }
    for file in expected.keys() {
        if !seen_files.contains(file) {
            return Err(UpdateError::Verification(
                "Update payload is missing a manifest-listed file.".into(),
            ));
        }
    }
    let mut allowed_dirs = BTreeSet::new();
    for file in expected.keys().map(String::as_str).chain(std::iter::once("manifest.json")) {
        let parts: Vec<&str> = file.split('/').collect();
        let mut prefix = String::new();
        for part in &parts[..parts.len().saturating_sub(1)] {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            allowed_dirs.insert(prefix.clone());
        }
    }
    if seen_dirs.iter().any(|dir| !allowed_dirs.contains(dir)) {
        return Err(UpdateError::Verification(
            "Update payload contains an unexpected directory.".into(),
        ));
    }
    for (rel, (bytes, sha256, mode)) in &expected {
        let path = app.payload_root.join(rel);
        let actual = hash_regular_file(&path, *bytes)?;
        if &actual != sha256 {
            return Err(UpdateError::Verification(
                "Update payload file hash differs from its manifest.".into(),
            ));
        }
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            let actual_mode = fs::symlink_metadata(&path)?.permissions().mode() & 0o777;
            if actual_mode != *mode {
                return Err(UpdateError::Verification(
                    "Update payload file mode differs from its manifest.".into(),
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    Ok(())
}

pub fn verify_engine_payload(
    engine: &ExtractedEngine,
    manifest_entry: &EngineRelease,
    platform: &str,
) -> Result<(), UpdateError> {
    let expected_format = archive_format_for(platform)
        .ok_or_else(|| UpdateError::Invalid("Unsupported update platform.".into()))?;
    if manifest_entry.format != expected_format {
        return Err(UpdateError::Verification(
            "Engine archive format does not match the platform.".into(),
        ));
    }
    let identity = &engine.identity;
    if identity.platform != platform
        || identity.engine_id != manifest_entry.engine_id
        || identity.version != manifest_entry.version
        || identity.crispasr_revision != manifest_entry.crispasr_revision
        || identity.ggml_revision != manifest_entry.ggml_revision
        || identity.min_app_version != manifest_entry.min_app_version
    {
        return Err(UpdateError::Verification(
            "Engine identity differs from the update manifest.".into(),
        ));
    }
    local_asr::engine::verify_inventory_for_platform(&engine.engine_root, identity, platform)
        .map_err(|_| UpdateError::Verification("Engine file inventory verification failed.".into()))?;
    let mut stack = vec![engine.engine_root.clone()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if is_link_or_reparse(&metadata) {
                return Err(UpdateError::Verification(
                    "Links are not allowed in an engine archive.".into(),
                ));
            }
            if entry.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".gguf") {
                return Err(UpdateError::Verification(
                    "Model weights are not allowed in engine archives.".into(),
                ));
            }
            if metadata.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}
