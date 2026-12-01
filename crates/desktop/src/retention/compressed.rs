//! A live encoder owns an anonymous, delete-on-close file. Its result becomes a named History asset only after the input digest matches the corresponding verified journal and the complete output decodes on the original frame clock.
use super::{ArchiveOutcome, AudioFormat, exists, invalid};
use capture_store::{PcmFormat, Record, Recovered, Store};
use local_asr::Cancellation;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type ArchiveResult = io::Result<EncodedTrack>;
pub type PendingTrack = (u16, PendingArchive);

pub struct PendingArchive {
    result: Receiver<ArchiveResult>,
    cancel: Cancellation,
}

impl PendingArchive {
    #[cfg(test)]
    pub(crate) fn recv(&self) -> Result<ArchiveResult, mpsc::RecvError> {
        self.result.recv()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<ArchiveResult, RecvTimeoutError> {
        self.result.recv_timeout(timeout)
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for PendingArchive {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn pending_archive() -> (Sender<ArchiveResult>, Cancellation, PendingArchive) {
    let (send, result) = mpsc::channel();
    let cancel = Cancellation::default();
    (send, cancel.clone(), PendingArchive { result, cancel })
}

static QUALIFIED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn available() -> bool {
    QUALIFIED.get().copied().unwrap_or(false)
}

/// Qualify this installation off the capture/UI threads. A helper filename alone does not establish that its private libraries load and can encode and decode AAC.
pub fn qualify(root: &Path) -> bool {
    *QUALIFIED.get_or_init(|| {
        if !local_asr::media::worker_available().unwrap_or(false) {
            return false;
        }
        let root = root.to_owned();
        let (send, cancel, pending) = pending_archive();
        let worker = std::thread::Builder::new()
            .name("history-codec-check".into())
            .spawn(move || {
                let result = encode(
                    &root,
                    "qualification".into(),
                    0,
                    PcmFormat {
                        sample_rate: 16000,
                        channels: 1,
                    },
                    &[0u8; 8192][..],
                    &cancel,
                );
                let _ = send.send(result);
            });
        if let Ok(worker) = worker {
            let ready = matches!(pending.recv_timeout(Duration::from_secs(3)), Ok(Ok(_)));
            drop(pending);
            let _ = worker.join();
            ready
        } else {
            false
        }
    })
}

fn now() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Descriptor {
    version: u8,
    job: String,
    track: u16,
    format: AudioFormat,
    rate: u32,
    channels: u16,
    frames: u64,
    pcm_sha256: [u8; 32],
    asset_sha256: [u8; 32],
}

pub struct EncodedTrack {
    file: File,
    proof: Descriptor,
}

fn file_hash(file: &mut File) -> io::Result<[u8; 32]> {
    file.rewind()?;
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    file.rewind()?;
    Ok(hash.finalize().into())
}

pub(crate) fn encode(
    root: &Path,
    job: String,
    track: u16,
    format: PcmFormat,
    mut pcm: impl Read + Send,
    cancel: &Cancellation,
) -> io::Result<EncodedTrack> {
    let mut file = tempfile::tempfile_in(root)?;
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    local_asr::media::encode_m4a_cancellable(
        &mut file,
        format.sample_rate,
        format.channels,
        cancel,
        |sink| {
            let mut buffer = [0u8; 32768];
            loop {
                cancel.check()?;
                let read = pcm.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                sink.write_all(&buffer[..read])?;
                hash.update(&buffer[..read]);
                bytes += read as u64;
            }
            Ok(())
        },
    )?;
    let align = 2 * u64::from(format.channels);
    if bytes == 0 || !bytes.is_multiple_of(align) {
        return Err(invalid("Incomplete archive input."));
    }
    let frames = bytes / align;
    let decoded = local_asr::media::decoded_frames_16k_cancellable(file.try_clone()?, cancel)?;
    let expected = (u128::from(frames) * 16000).div_ceil(u128::from(format.sample_rate));
    // The edit list removes encoder priming. Permit rounding of one resampled frame and at most the final partial AAC packet.
    let aac_rate = match format.sample_rate {
        rate @ (96000 | 88200 | 64000 | 48000 | 44100 | 32000 | 24000 | 22050 | 16000 | 12000
        | 11025 | 8000 | 7350) => rate,
        _ => 48000,
    };
    let padding = (1024u128 * 16000).div_ceil(u128::from(aac_rate));
    if u128::from(decoded) + 1 < expected || u128::from(decoded) > expected + padding + 1 {
        return Err(invalid("AAC duration does not match the capture clock."));
    }
    let proof = Descriptor {
        version: 1,
        job,
        track,
        format: AudioFormat::M4aAacLc,
        rate: format.sample_rate,
        channels: format.channels,
        frames,
        pcm_sha256: hash.finalize().into(),
        asset_sha256: file_hash(&mut file)?,
    };
    Ok(EncodedTrack { file, proof })
}

pub(crate) fn descriptor_path(
    root: &Path,
    job: &str,
    track: u16,
) -> io::Result<std::path::PathBuf> {
    Ok(super::managed_dir(root, job)?.join(format!("track-{track}.aac.json")))
}

pub(crate) fn read_descriptor(dir: &Path, job: &str, track: u16) -> io::Result<Descriptor> {
    let path = dir.join(format!("track-{track}.aac.json"));
    if !exists(&path, false)? {
        return Err(invalid("Missing compressed track descriptor."));
    }
    let file = File::open(path)?;
    if file.metadata()?.len() > 4096 {
        return Err(invalid("Invalid compressed track descriptor."));
    }
    let desc: Descriptor = serde_json::from_reader(file)?;
    if desc.version != 1
        || desc.job != job
        || desc.track != track
        || desc.format != AudioFormat::M4aAacLc
        || desc.frames == 0
        || desc.channels == 0
        || desc.rate == 0
    {
        return Err(invalid("Compressed track identity does not match."));
    }
    Ok(desc)
}

impl Descriptor {
    pub(super) fn verify_asset(&self, file: &mut File) -> io::Result<()> {
        if file_hash(file)? != self.asset_sha256 {
            return Err(invalid("The compressed audio changed."));
        }
        Ok(())
    }

    pub(super) fn verify_playback(&self, file: &mut File, cancel: &Cancellation) -> io::Result<()> {
        file.rewind()?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 65536];
        loop {
            cancel.check()?;
            let count = file.read(&mut buffer)?;
            if count == 0 { break; }
            hash.update(&buffer[..count]);
        }
        file.rewind()?;
        if <[u8; 32]>::from(hash.finalize()) != self.asset_sha256 {
            return Err(invalid("The compressed audio changed."));
        }
        Ok(())
    }

    pub(crate) fn recognition_frames(&self) -> io::Result<u64> {
        (u128::from(self.frames) * 16000)
            .div_ceil(u128::from(self.rate))
            .try_into()
            .map_err(io::Error::other)
    }

    fn verify_source(&self, source: &mut Recovered) -> io::Result<()> {
        let summary = source.summary();
        if (
            summary.frames,
            summary.format.sample_rate,
            summary.format.channels,
        ) != (self.frames, self.rate, self.channels)
        {
            return Err(invalid(
                "Compressed track timing does not match the journal.",
            ));
        }
        let mut hash = Sha256::new();
        source.visit(|record| {
            if let Record::Pcm(bytes) = record {
                hash.update(bytes);
            }
            Ok(())
        })?;
        if <[u8; 32]>::from(hash.finalize()) != self.pcm_sha256 {
            return Err(invalid("The encoder input does not match the journal."));
        }
        Ok(())
    }
}

pub(crate) fn verify(
    root: &Path,
    job: &str,
    track: u16,
    file: &mut File,
    source: &mut Recovered,
) -> io::Result<()> {
    let desc = read_descriptor(&super::managed_dir(root, job)?, job, track)?;
    desc.verify_asset(file)?;
    desc.verify_source(source)
}

impl EncodedTrack {
    pub fn publish(&mut self, root: &Path, job: &str, track: u16) -> io::Result<ArchiveOutcome> {
        if self.proof.job != job || self.proof.track != track {
            return Err(invalid(
                "Encoded audio belongs to a different take or track.",
            ));
        }
        let dir = super::managed_dir(root, job)?;
        let Some(receipt) = super::read_receipt(&dir, job)? else {
            return Ok(ArchiveOutcome::NotRetained);
        };
        if receipt.policy.audio_format != AudioFormat::M4aAacLc
            || !receipt.allows_audio(&dir, now()?)?
        {
            return Ok(ArchiveOutcome::NotRetained);
        }
        let take = job
            .strip_prefix("take-")
            .ok_or_else(|| invalid("Expected a live take."))?;
        let group = crate::recording::tracks::load_receipt(root, take)?;
        let route = group
            .tracks
            .get(usize::from(track))
            .ok_or_else(|| invalid("Unknown track."))?;
        let mut source = Store::open(root)?.recover(&route.journal_id)?;
        self.proof.verify_source(&mut source)?;
        let _guard = super::writer(&dir, "audio.lock")?;
        let allowed = || -> io::Result<bool> {
            let Some(current) = super::read_receipt(&dir, job)? else {
                return Ok(false);
            };
            Ok(current.policy.audio_format == AudioFormat::M4aAacLc
                && current.allows_audio(&dir, now()?)?)
        };
        if !allowed()? {
            return Ok(ArchiveOutcome::NotRetained);
        }
        let dest = dir.join(format!("track-{track}.m4a"));
        if exists(&dest, false)? {
            verify(root, job, track, &mut File::open(dest)?, &mut source)?;
            return Ok(ArchiveOutcome::AlreadyStored);
        }
        if exists(&dir.join(super::track_name(track)), false)? {
            return Err(invalid("A WAV track already occupies this ordinal."));
        }
        let descriptor = dir.join(format!("track-{track}.aac.json"));
        // Commit the descriptor before the file that makes this asset visible. A crash between renames leaves metadata only; expiry and retries know both names.
        super::remove_regular(&descriptor)?;
        super::payload(&dir, "descriptor.part", &descriptor, |out| {
            serde_json::to_writer(out, &self.proof)?;
            Ok(ArchiveOutcome::Stored)
        })?;
        super::payload(&dir, "audio.part", &dest, |out| {
            self.file.rewind()?;
            io::copy(&mut self.file, out)?;
            if file_hash(out)? != self.proof.asset_sha256 {
                return Err(invalid(
                    "Compressed track copy failed integrity verification.",
                ));
            }
            Ok(if allowed()? {
                ArchiveOutcome::Stored
            } else {
                ArchiveOutcome::NotRetained
            })
        })
    }
}
