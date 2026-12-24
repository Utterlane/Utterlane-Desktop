//! Speaker-label retry intent and fresh relabel audio binding.

use crate::{
    live_speakers::SpeakerSource,
    retention::{self, RetentionPolicy},
    transcription::{EngineSelection, ImportReference, ImportVersion, JobStore},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io,
    path::{Path, PathBuf},
};

/// The request survives both an unstarted worker and a completed recognition
/// whose label attempt has not yet finished. It contains no transcript text.
#[derive(Clone, Serialize, Deserialize)]
pub enum SpeakerIntent {
    Automatic(PathBuf),
    Manual {
        model: PathBuf,
        selection: Option<EngineSelection>,
        policy: RetentionPolicy,
    },
    One,
    /// The attempt depends on ephemeral live evidence; losing it does not authorize a new decode or source.
    LiveAttempt,
    /// The attempt is terminal; only the ordinary journal-release confirmation remains.
    Release,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum RelabelAudio {
    Journal(SpeakerSource),
    Archive(ImportVersion),
}

pub(super) fn with_relabel_audio<T>(
    store: &JobStore,
    take: &str,
    audio: Option<&RelabelAudio>,
    scratch: &Path,
    read: impl FnOnce(&ImportReference) -> io::Result<T>,
) -> io::Result<T> {
    match audio.ok_or_else(|| invalid("The fresh job has no verified audio."))? {
        RelabelAudio::Journal(source) => {
            source.check(&store.root, take)?;
            let mut recovered = capture_store::Store::open(&store.root)?.recover(take)?;
            let summary = recovered.summary();
            if summary.frames == 0 {
                return Err(invalid("Take has no PCM frames."));
            }
            let mut wav = if scratch.ends_with("speaker-work") {
                private_scratch(scratch)?;
                tempfile::Builder::new()
                    .prefix("pass-")
                    .rand_bytes(12)
                    .suffix(".wav")
                    .tempfile_in(scratch)?
            } else {
                match fs::remove_file(scratch.join("working.wav")) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    other => other?,
                }
                tempfile::Builder::new()
                    .prefix("working")
                    .suffix(".wav")
                    .rand_bytes(0)
                    .tempfile_in(scratch)?
            };
            recovered.write_wav(wav.as_file_mut())?;
            drop(recovered);
            let wav = wav.into_temp_path();
            source.check(&store.root, take)?;
            store.cancellation.check()?;
            let value = read(&ImportReference::inspect(
                crate::transcription::checked_path_for_import(&wav.to_path_buf())?,
            )?)?;
            source.check(&store.root, take)?;
            wav.close()?;
            Ok(value)
        }
        RelabelAudio::Archive(version) => {
            let reference = retained_relabel_audio(store, take)?;
            if reference.version() != Some(version) {
                return Err(crate::live_speakers::changed_source());
            }
            let value = read(&reference)?;
            if retained_relabel_audio(store, take)?.version() != Some(version) {
                return Err(crate::live_speakers::changed_source());
            }
            Ok(value)
        }
    }
}

fn private_scratch(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || crate::transcription::is_link(&meta) {
        return Err(invalid("Unexpected speaker workspace."));
    }
    Ok(())
}

fn retained_relabel_audio(store: &JobStore, take: &str) -> io::Result<ImportReference> {
    let id = format!("take-{take}");
    let (format, file, _) =
        retention::verified_asset(&store.root, &id, 0, unix_now()?)?
            .ok_or_else(|| invalid("The take's primary audio is no longer available."))?;
    let dir = retention::managed_dir(&store.root, &id)?;
    let name = match format {
        retention::AudioFormat::Wav => "track-0.wav",
        retention::AudioFormat::M4aAacLc => "track-0.m4a",
    };
    let source = ImportReference::inspect(crate::transcription::checked_path_for_import(
        &dir.join(name),
    )?)?;
    source.verify(&file)?;
    Ok(source)
}

fn unix_now() -> io::Result<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(io::Error::other)
}

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}
