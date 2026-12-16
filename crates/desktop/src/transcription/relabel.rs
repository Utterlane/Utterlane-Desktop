use super::*;
use crate::live_speakers::LiveSpeakerResult;
use sha2::{Digest, Sha256};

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

#[derive(Serialize, Deserialize)]
pub(super) enum RelabelAudio {
    Journal(SpeakerSource),
    Archive(ImportVersion),
}

impl JobStore {
    pub fn save_speaker_intent(&self, id: &str, intent: &SpeakerIntent) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut manifest = self.relabel_manifest(&dir)?;
        if manifest.speaker_intent.is_none() && manifest.relabel_speaker_model.is_none() {
            manifest.speaker_request_generation = manifest.speaker_request_generation.checked_add(1)
                .ok_or_else(|| invalid("Speaker request counter is exhausted."))?;
        }
        manifest.speaker_intent = Some(intent.clone());
        publish(&dir, "job.json", &manifest, true)
    }

    pub fn speaker_intent(&self, id: &str) -> io::Result<Option<SpeakerIntent>> {
        let manifest = self.relabel_manifest(&self.directory(id)?)?;
        Ok(manifest.speaker_intent.or_else(|| manifest.relabel_speaker_model.map(SpeakerIntent::Automatic)))
    }

    pub fn finish_speaker_intent(&self, id: &str) -> io::Result<()> {
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let mut manifest = self.relabel_manifest(&dir)?;
        let requested = manifest.speaker_intent.take().is_some();
        let fresh = manifest.relabel_speaker_model.take().is_some();
        if requested || fresh {
            publish(&dir, "job.json", &manifest, true)?;
        }
        Ok(())
    }

    pub fn import_relabel_parent(&self, id: &str) -> io::Result<Option<String>> {
        let manifest = self.relabel_manifest(&self.directory(id)?)?;
        Ok(match manifest.source {
            JobSource::RecoveredTake(take) => manifest.relabel_parent.filter(|parent| parent == &format!("take-{take}")),
            _ => None,
        })
    }

    pub fn import_relabel_model(&self, id: &str) -> io::Result<Option<PathBuf>> {
        Ok(self.relabel_manifest(&self.directory(id)?)?.relabel_speaker_model)
    }

    pub fn enqueue_import_relabel(
        &self,
        id: &str,
        selection: Option<&EngineSelection>,
        policy: RetentionPolicy,
        speaker_model: &Path,
    ) -> io::Result<Option<Job>> {
        self.enqueue_speaker_relabel(id, selection, policy, speaker_model, None)
    }

    /// Once the old result cannot be attributed from its own clock, enqueue a
    /// separate import. Recognition and attribution then share that new clock.
    pub fn enqueue_speaker_relabel(
        &self,
        id: &str,
        selection: Option<&EngineSelection>,
        policy: RetentionPolicy,
        speaker_model: &Path,
        live: Option<&LiveSpeakerResult>,
    ) -> io::Result<Option<Job>> {
        self.cancellation.check()?;
        let dir = self.directory(id)?;
        let _lock = lock_job(&dir)?;
        let parent = self.relabel_manifest(&dir)?;
        if parent.relabel_parent.is_some() || parent.relabel_speaker_model.is_some() {
            return Ok(None);
        }
        let plain = self.result(id)?.ok_or_else(|| invalid("Plain transcript is no longer retained."))?;
        if self.speaker_labels(id, &plain)?.is_some() {
            return Ok(None);
        }
        let (source, import_version, import_duration, relabel_audio) = match &parent.source {
            JobSource::File(_) => {
                let mut original = parent.import_reference().expect("file source");
                if original.version.is_some() {
                    original.open_verified()?;
                    match retention::read_import_timing(&self.root, id, unix_now()?) {
                        Ok(Some(mut timing)) => {
                            if timing.checked_words(&plain.raw).is_ok() {
                                return Ok(None);
                            }
                        }
                        Ok(None) => {}
                        Err(error) if matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => {}
                        Err(error) => return Err(error),
                    }
                } else {
                    // This identity binds the new decode only; it cannot bless the old clock.
                    original = ImportReference::inspect(checked_path(original.path())?)?;
                }
                (JobSource::File(original.path), original.version, original.duration, None)
            }
            JobSource::Take(take) if id.strip_prefix("take-") == Some(take) => {
                let (fresh, pinned) = live.map_or(Ok((true, None)), |live| live.fresh_take_source(id))?;
                if !fresh {
                    return Ok(None);
                }
                let audio = if let Some(source) = pinned {
                    source.check(&self.root, take)?;
                    RelabelAudio::Journal(source)
                } else {
                    match SpeakerSource::read(&self.root, take) {
                        Ok(source) => RelabelAudio::Journal(source),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            let archive = self.retained_relabel_audio(take)?;
                            RelabelAudio::Archive(archive.version.expect("verified retained audio"))
                        }
                        Err(error) => return Err(error),
                    }
                };
                (JobSource::RecoveredTake(take.clone()), None, None, Some(audio))
            }
            _ => return Ok(None),
        };
        if policy.text.is_none() {
            return Err(invalid("A freshly labeled import requires text retention."));
        }
        let selection = selection.or_else(|| matches!(source, JobSource::RecoveredTake(_)).then_some(&parent.selection))
            .ok_or_else(|| invalid("Select a speech model and engine to transcribe this audio again."))?;
        validate_selection(selection)?;
        policy.validate()?;

        // The parent lock covers retries of the transfer. If Quit lands after
        // job publication, the same parent request resolves to that exact job.
        let fresh_id = format!("file-relabel-{:x}", Sha256::digest(format!("{id}:{}", parent.speaker_request_generation)));
        let fresh = self.directory(&fresh_id)?;
        if let Ok(existing) = self.relabel_manifest(&fresh) {
            if existing.relabel_parent.as_deref() != Some(id) {
                return Err(invalid("The fresh relabel slot belongs to a different source."));
            }
            return self.get(&fresh_id).map(Some);
        }
        self.cancellation.check()?;
        private_directory(&fresh)?;
        publish(&fresh, "job.json", &Manifest {
            source,
            selection: selection.clone(),
            live_coverage: None,
            retention: Some(policy.for_import()),
            import_version,
            import_duration,
            import_cancelled: false,
            relabel_speaker_model: Some(speaker_model.to_path_buf()),
            speaker_intent: None,
            speaker_request_generation: 0,
            relabel_parent: Some(id.to_owned()),
            relabel_audio,
            primary_timing: None,
            playback_tracks: Vec::new(),
            stream_final: false,
            one_speaker: false,
        }, false)?;
        sync_dir(&self.jobs)?;
        self.get(&fresh_id).map(Some)
    }

    fn relabel_manifest(&self, dir: &Path) -> io::Result<Manifest> {
        Ok(serde_json::from_reader(regular_file(&dir.join("job.json"))?)?)
    }

    fn retained_relabel_audio(&self, take: &str) -> io::Result<ImportReference> {
        let id = format!("take-{take}");
        let (format, file, _) = retention::verified_asset(&self.root, &id, 0, unix_now()?)?
            .ok_or_else(|| invalid("The take's primary audio is no longer available."))?;
        let dir = retention::managed_dir(&self.root, &id)?;
        let name = match format {
            retention::AudioFormat::Wav => "track-0.wav",
            retention::AudioFormat::M4aAacLc => "track-0.m4a",
        };
        let source = ImportReference::inspect(checked_path(&dir.join(name))?)?;
        source.verify(&file)?;
        Ok(source)
    }

    pub(super) fn with_relabel_audio<T>(
        &self,
        take: &str,
        audio: Option<&RelabelAudio>,
        scratch: &Path,
        read: impl FnOnce(&ImportReference) -> io::Result<T>,
    ) -> io::Result<T> {
        match audio.ok_or_else(|| invalid("The fresh job has no verified audio."))? {
            RelabelAudio::Journal(source) => {
                source.check(&self.root, take)?;
                let mut recovered = Store::open(&self.root)?.recover(take)?;
                check_take_size(recovered.summary())?;
                // The caller holds its worker lock; discovery knows how to reclaim
                // these working files after a hard exit. No second audio asset is retained.
                let mut wav = if scratch.ends_with("speaker-work") {
                    private_directory(scratch)?;
                    speaker_temp(scratch, ".wav")?
                } else {
                    remove_export(scratch)?;
                    tempfile::Builder::new().prefix("working").suffix(".wav").rand_bytes(0).tempfile_in(scratch)?
                };
                recovered.write_wav(wav.as_file_mut())?;
                drop(recovered);
                let wav = wav.into_temp_path(); // Close the write handle before opening a verified read-only import on Windows.
                source.check(&self.root, take)?;
                self.cancellation.check()?;
                let value = read(&ImportReference::inspect(wav.to_path_buf())?)?;
                source.check(&self.root, take)?;
                wav.close()?;
                Ok(value)
            }
            RelabelAudio::Archive(version) => {
                let reference = self.retained_relabel_audio(take)?;
                if reference.version.as_ref() != Some(version) {
                    return Err(changed_source());
                }
                let value = read(&reference)?;
                if self.retained_relabel_audio(take)?.version.as_ref() != Some(version) {
                    return Err(changed_source());
                }
                Ok(value)
            }
        }
    }
}
