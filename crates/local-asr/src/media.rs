//! Desktop imports use the packaged FFmpeg worker. Its stdin is the already verified, seekable file, not a pathname or a URL. Its stdout contains only mono PCM16LE at 16 kHz.
use super::{
    AsrError, Cancellation, CrispAsr, DecodeProgress, Input, OwnedChild, SpeakerSegment, TimedWord, command, local_selection,
    open_gguf, pcm_header,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{Mutex, mpsc::{self, Receiver, SyncSender, TryRecvError}},
    task::Poll,
    thread,
    time::Duration,
};

pub const IMPORT_EXTENSIONS: &[&str] = &[
    "wav", "mp3", "m4a", "aac", "flac", "ogg", "oga", "opus", "webm", "3gp", "3gpp",
];
const RATE: usize = 16_000;

fn worker_path() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(format!(
        "utterlane-audio-codec{}",
        std::env::consts::EXE_SUFFIX
    )))
}

pub fn worker_available() -> io::Result<bool> {
    worker_path()?.try_exists()
}

/// Encode one verified PCM16LE source into a new seekable, caller-owned staging file. The caller publishes it only after this returns and storage has synchronized.
pub fn encode_m4a(
    output: &mut File,
    rate: u32,
    channels: u16,
    write_pcm: impl FnOnce(&mut std::process::ChildStdin) -> io::Result<()> + Send,
) -> io::Result<()> {
    encode_m4a_cancellable(output, rate, channels, &Cancellation::default(), write_pcm)
}

/// A blocked pipe can only be interrupted by closing the owned child, so the supervisor must not be the pipe writer.
pub fn encode_m4a_cancellable(
    output: &mut File,
    rate: u32,
    channels: u16,
    cancel: &Cancellation,
    write_pcm: impl FnOnce(&mut std::process::ChildStdin) -> io::Result<()> + Send,
) -> io::Result<()> {
    use std::io::Seek;
    let mut cmd = command(&worker_path()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000 | 0x00004000); // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS
    }
    cmd.arg("encode-m4a")
        .arg(rate.to_string())
        .arg(channels.to_string())
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null());
    cancel.check()?;
    let mut child = OwnedChild(cmd.spawn()?);
    let mut stdin = child.0.stdin.take().expect("piped PCM input");
    let status = thread::scope(|scope| {
        let writer = scope.spawn(move || write_pcm(&mut stdin));
        let status = wait_codec(&mut child, cancel);
        writer.join().map_err(|_| io::Error::other("PCM writer stopped unexpectedly."))??;
        status
    })?;
    if !status.success() {
        return Err(io::Error::other(
            "FFmpeg could not finalize the M4A/AAC recording.",
        ));
    }
    output.rewind()?;
    probe_file_cancellable(output.try_clone()?, cancel)
}

fn wait_codec(child: &mut OwnedChild, cancel: &Cancellation) -> io::Result<ExitStatus> {
    let result = loop {
        if let Err(error) = cancel.check() {
            break Err(error);
        }
        match child.0.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => break Err(error),
        }
    };
    child.terminate_and_reap()?;
    result
}

fn worker(mode: &str, input: File) -> io::Result<Command> {
    let path = worker_path()?;
    if !path.is_file() {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "The packaged FFmpeg audio worker is missing.",
        ));
    }
    let mut cmd = command(&path);
    cmd.arg(mode).stdin(input).stderr(Stdio::null());
    Ok(cmd)
}

/// Count decoded samples through EOF without allocating a recording-sized buffer. This is independent of the muxer's advertised duration.
pub fn decoded_frames_16k(file: File) -> io::Result<u64> {
    decoded_frames_16k_cancellable(file, &Cancellation::default())
}

pub fn decoded_frames_16k_cancellable(file: File, cancel: &Cancellation) -> io::Result<u64> {
    let mut command = worker("decode", file)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000 | 0x00004000);
    }
    cancel.check()?;
    let mut child = OwnedChild(command.stdout(Stdio::piped()).spawn()?);
    let mut stdout = child.0.stdout.take().unwrap();
    let (status, bytes) = thread::scope(|scope| {
        let reader = scope.spawn(move || io::copy(&mut stdout, &mut io::sink()));
        let status = wait_codec(&mut child, cancel);
        let bytes = reader.join().map_err(|_| io::Error::other("PCM reader stopped unexpectedly."))??;
        Ok::<_, io::Error>((status?, bytes))
    })?;
    if !status.success() || bytes == 0 || bytes % 2 != 0 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "The audio worker did not decode a complete PCM track.",
        ));
    }
    Ok(bytes / 2)
}

/// Decode one frame to distinguish a supported audio track from an empty container, video-only 3GP or an unrelated file with a matching extension.
pub fn probe_file(file: File) -> io::Result<()> {
    probe_status(worker("probe", file)?.stdout(Stdio::null()).status()?)
}

fn probe_file_cancellable(file: File, cancel: &Cancellation) -> io::Result<()> {
    cancel.check()?;
    let mut child = OwnedChild(worker("probe", file)?.stdout(Stdio::null()).spawn()?);
    probe_status(wait_codec(&mut child, cancel)?)
}

fn probe_status(status: ExitStatus) -> io::Result<()> {
    if status.success() {
        Ok(())
    } else if status.code() == Some(3) {
        Err(io::Error::new(
            ErrorKind::InvalidData,
            "No supported audio track. Choose a recording containing speech.",
        ))
    } else {
        Err(io::Error::new(
            ErrorKind::InvalidData,
            "FFmpeg could not decode an audio track in this file.",
        ))
    }
}

/// Sample clock of the packaged worker's raw mono PCM output.
pub const PLAYBACK_PCM_RATE: u32 = RATE as u32;

/// Verify that the opened file contains supported audio. Playback of retained media can use its original recording duration instead of measuring codec padding.
pub fn probe_playback(file: File, cancel: &Cancellation) -> io::Result<()> {
    probe_file_cancellable(file, cancel)
}

/// A bounded streaming decode of an already verified file for playback. One stream per file description: `File::try_clone` shares the file cursor with the decoder.
pub struct PlaybackPcm {
    cancel: Cancellation,
    blocks: Option<Receiver<Vec<i16>>>,
    result: Receiver<io::Result<()>>,
    supervisor: Option<thread::JoinHandle<()>>,
    finished: bool,
}

impl PlaybackPcm {
    /// Begin decoding at a PCM frame. Retained M4A can try the newer codec worker's indexed seek; older helpers and unsupported seeks replay and discard the prefix in bounded memory.
    pub fn start(file: File, skip_frames: u64, retained_m4a: bool) -> io::Result<Self> {
        let cancel = Cancellation::default();
        let watch = cancel.clone();
        let (send_blocks, blocks) = mpsc::sync_channel(4);
        let (send_result, result) = mpsc::sync_channel(1);
        let supervisor = thread::Builder::new()
            .name("playback-codec".into())
            .spawn(move || {
                let result = (|| {
                    if retained_m4a
                        && (2 * RATE as u64 + 1..=i64::MAX as u64).contains(&skip_frames)
                        && decode_playback(&file, skip_frames, true, &watch, &send_blocks)?
                    {
                        return Ok(());
                    }
                    decode_playback(&file, skip_frames, false, &watch, &send_blocks).map(|_| ())
                })();
                let _ = send_result.send(result);
            })?;
        Ok(Self {
            cancel,
            blocks: Some(blocks),
            result,
            supervisor: Some(supervisor),
            finished: false,
        })
    }

    /// Never wait for the pipe or child. Decoder success is reported only after draining all blocks and observing its exit status.
    pub fn poll(&mut self) -> Poll<io::Result<Option<Vec<i16>>>> {
        if self.finished {
            return Poll::Ready(Ok(None));
        }
        match self.blocks.as_ref().expect("live PCM receiver").try_recv() {
            Ok(block) => return Poll::Ready(Ok(Some(block))),
            Err(TryRecvError::Empty) => return Poll::Pending,
            Err(TryRecvError::Disconnected) => {}
        }
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Poll::Pending,
            Err(TryRecvError::Disconnected) => Err(io::Error::other("The audio worker stopped unexpectedly.")),
        };
        self.finished = true;
        Poll::Ready(result.map(|()| None))
    }
}

impl Drop for PlaybackPcm {
    fn drop(&mut self) {
        // Release backpressure and terminate a blocked pipe read; join before the app can reuse the same file cursor for another decoder.
        self.cancel.cancel();
        self.blocks.take();
        if let Some(supervisor) = self.supervisor.take() {
            let _ = supervisor.join();
        }
    }
}

/// `false` means an older helper or an unavailable indexed seek; no PCM was published and the cursor is safe to reuse.
fn decode_playback(
    file: &File,
    skip_frames: u64,
    native_seek: bool,
    cancel: &Cancellation,
    send: &SyncSender<Vec<i16>>,
) -> io::Result<bool> {
    let mode = if native_seek { "decode-from" } else { "decode" };
    let mut cmd = worker(mode, file.try_clone()?)?;
    if native_seek {
        cmd.arg(skip_frames.to_string());
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000 | 0x00004000);
    }
    cancel.check()?;
    let mut child = OwnedChild(cmd.stdout(Stdio::piped()).spawn()?);
    let stdout = child.0.stdout.take().expect("piped PCM output");
    thread::scope(|scope| {
        let skip = if native_seek { 0 } else { skip_frames };
        let reader = scope.spawn(move || read_playback_pcm(stdout, skip, send));
        let status = wait_codec(&mut child, cancel);
        let decoded = reader
            .join()
            .map_err(|_| io::Error::other("PCM reader stopped unexpectedly."))??;
        let status = status?;
        if native_seek && decoded == 0 && matches!(status.code(), Some(2 | 4)) {
            return Ok(false);
        }
        probe_status(status)?;
        if decoded == 0 && skip == 0 {
            return Err(io::Error::new(ErrorKind::InvalidData, "The audio track is empty."));
        }
        Ok(true)
    })
}

fn read_playback_pcm(
    mut reader: impl Read,
    skip_frames: u64,
    send: &SyncSender<Vec<i16>>,
) -> io::Result<u64> {
    let skip = skip_frames.checked_mul(2).ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, "The audio seek offset is too large.")
    })?;
    if skip != 0 && io::copy(&mut reader.by_ref().take(skip), &mut io::sink())? != skip {
        return Err(io::Error::new(ErrorKind::UnexpectedEof, "The audio ended before the seek position."));
    }
    let mut total = 0u64;
    let mut bytes = [0; 4096];
    loop {
        let mut filled = 0;
        while filled < bytes.len() {
            match reader.read(&mut bytes[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        if filled % 2 != 0 {
            return Err(io::Error::new(ErrorKind::InvalidData, "The audio worker returned an incomplete PCM frame."));
        }
        if filled == 0 {
            return Ok(total);
        }
        let block = bytes[..filled]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        send.send(block).map_err(|_| io::Error::new(ErrorKind::BrokenPipe, "The PCM receiver closed."))?;
        total += (filled / 2) as u64;
    }
}

fn pcm_windows(
    mut reader: impl Read,
    mut consume: impl FnMut(&[i16]) -> Result<(), AsrError>,
) -> Result<Vec<i16>, AsrError> {
    let mut window = Vec::with_capacity(30 * RATE);
    let mut quiet = 0;
    let mut chunk = [0u8; 8192];
    let mut carry = None;
    loop {
        let offset = usize::from(carry.is_some());
        if let Some(byte) = carry.take() {
            chunk[0] = byte;
        }
        let count = match reader.read(&mut chunk[offset..]) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {
                carry = (offset == 1).then_some(chunk[0]);
                continue;
            }
            result => result.map_err(|e| AsrError::Io("Read decoded audio", e))?,
        };
        if count == 0 {
            if offset != 0 {
                return Err(AsrError::InvalidAudio(
                    "FFmpeg returned an incomplete PCM frame.",
                ));
            }
            return Ok(window);
        }
        let bytes = count + offset;
        let mut frames = chunk[..bytes].chunks_exact(2);
        for pair in &mut frames {
            let sample = i16::from_le_bytes([pair[0], pair[1]]);
            window.push(sample);
            quiet = if sample.unsigned_abs() <= 256 {
                quiet + 1
            } else {
                0
            };
            // Favor a pause over cutting a word. No frames are lost or duplicated at either a quiet boundary or the hard limit.
            if window.len() == 30 * RATE || (window.len() >= 12 * RATE && quiet >= RATE / 2) {
                consume(&window)?;
                window.clear();
                quiet = 0;
            }
        }
        carry = frames.remainder().first().copied();
    }
}

fn decode(
    file: File,
    cancellation: &Cancellation,
    mut consume: impl FnMut(&[i16]) -> Result<(), AsrError> + Send,
) -> Result<(), AsrError> {
    cancellation
        .check()
        .map_err(|e| AsrError::Io("Decode audio", e))?;
    let mut cmd =
        worker("decode", file).map_err(|e| AsrError::Io("Start FFmpeg audio worker", e))?;
    thread::scope(|scope| {
        let mut child = OwnedChild(
            cmd.spawn()
                .map_err(|e| AsrError::Io("Start FFmpeg audio worker", e))?,
        );
        let stdout = child.0.stdout.take().expect("piped stdout");
        let pcm = scope.spawn(move || {
            let tail = pcm_windows(stdout, &mut consume)?;
            Ok::<_, AsrError>((tail, consume))
        });
        while !pcm.is_finished() {
            cancellation
                .check()
                .map_err(|e| AsrError::Io("Decode audio", e))?;
            thread::sleep(Duration::from_millis(20));
        }
        let (tail, mut consume) = pcm.join()
            .map_err(|_| AsrError::InvalidOutput("Audio consumer stopped unexpectedly."))??;
        let status = wait_codec(&mut child, cancellation)
            .map_err(|e| AsrError::Io("Wait for FFmpeg", e))?;
        if !status.success() {
            return Err(AsrError::InvalidAudio(
                "FFmpeg could not finish decoding the audio track.",
            ));
        }
        // A short final window is only complete if the codec succeeded, not merely when its stdout closed.
        if !tail.is_empty() {
            consume(&tail)?;
        }
        Ok(())
    })
}

/// Identity of a complete PCM16LE prefix on the selected input path's frame clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MediaCheckpoint {
    pub frames: u64,
    pub pcm_sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaResumeOutcome {
    Completed,
    PrefixMismatch,
}

/// Normalize one recognition window's native slice pairs to cumulative audio offsets. Start is announced at
/// window entry; malformed or non-advancing pairs never advance the observer.
struct WindowProgress<'a> {
    observe: &'a (dyn Fn(Duration) + Sync),
    start: Duration,
    end: Duration,
    last: Mutex<Duration>,
}

impl<'a> WindowProgress<'a> {
    fn started(observe: &'a (dyn Fn(Duration) + Sync), start: Duration, end: Duration) -> Self {
        observe(start);
        Self {
            observe,
            start,
            end,
            last: Mutex::new(start),
        }
    }

    fn advance(&self, sample: DecodeProgress) {
        if sample.completed == 0
            || sample.total == 0
            || sample.completed > sample.total
            || self.start >= self.end
        {
            return;
        }
        let offset = (self.end - self.start).mul_f64(sample.completed as f64 / sample.total as f64);
        let at = self.start.checked_add(offset).unwrap_or(self.end).min(self.end);
        let mut last = self.last.lock().unwrap_or_else(|error| error.into_inner());
        if at <= *last {
            return;
        }
        *last = at;
        drop(last);
        (self.observe)(at);
    }

    fn complete(&self) {
        let mut last = self.last.lock().unwrap_or_else(|error| error.into_inner());
        if self.end <= *last {
            return;
        }
        *last = self.end;
        drop(last);
        (self.observe)(self.end);
    }
}

/// Consume the exact decoded PCM clock used by media recognition and check the codec's EOF status.
pub fn visit_pcm16(
    file: File,
    cancellation: &Cancellation,
    mut visit: impl FnMut(&[i16]) -> io::Result<()> + Send,
) -> Result<(), AsrError> {
    decode(file, cancellation, |pcm| visit(pcm).map_err(|error| AsrError::Io("Read import audio", error)))
}

pub fn hash_pcm16(digest: &mut Sha256, window: &[i16]) {
    let mut bytes = [0; 4096];
    for block in window.chunks(bytes.len() / 2) {
        for (pair, sample) in bytes.chunks_exact_mut(2).zip(block) {
            pair.copy_from_slice(&sample.to_le_bytes());
        }
        digest.update(&bytes[..2 * block.len()]);
    }
}

impl CrispAsr {
    /// Validated selection paths and resolved backend used to bind application-owned import checkpoints.
    pub fn media_recovery_inputs(&self, codec: bool) -> io::Result<(&str, Vec<PathBuf>)> {
        let mut files = vec![
            std::env::current_exe()?,
            self.executable.clone(),
            self.model.clone(),
        ];
        if codec {
            files.push(worker_path()?);
        }
        if let Some(resident) = &self.resident {
            // The bundled lease may run the selected backend through these images instead of invoking the CLI.
            files.extend(resident.recovery_inputs());
        }
        Ok((&self.backend, files))
    }

    /// Re-decode verified input from its origin, but only send windows after the verified checkpoint to ASR. Container timestamps and indexed seeks cannot establish this exact resampled frame boundary.
    pub fn transcribe_media_windows(
        &self,
        file: File,
        mut resume: Option<MediaCheckpoint>,
        want_timing: bool,
        mut commit: impl FnMut(MediaCheckpoint, &str, Option<Vec<TimedWord>>) -> io::Result<()> + Send,
        observe: Option<&(dyn Fn(Duration) + Sync)>,
    ) -> Result<MediaResumeOutcome, AsrError> {
        self.wait_for_background()?;
        let mut frames = 0u64;
        let mut digest = Sha256::new();
        let mut mismatch = false;
        let decoded = decode(file, &self.cancellation, |window| {
            self.wait_for_background()?;
            self.cancellation.check().map_err(|e| AsrError::Io("Decode audio", e))?;
            let start_frames = frames;
            frames += window.len() as u64;
            hash_pcm16(&mut digest, window);
            if resume.is_some_and(|checkpoint| frames < checkpoint.frames) {
                return Ok(());
            }
            let checkpoint = MediaCheckpoint { frames, pcm_sha256: digest.clone().finalize().into() };
            if let Some(expected) = resume.take() {
                if checkpoint != expected {
                    mismatch = true;
                    return Err(AsrError::InvalidAudio("The decoded prefix no longer matches the committed frame boundary."));
                }
                return Ok(());
            }
            let start = Duration::from_secs_f64(start_frames as f64 / RATE as f64);
            let end = Duration::from_secs_f64(frames as f64 / RATE as f64);
            let reporter = observe.map(|observe| WindowProgress::started(observe, start, end));
            let (words, timing) = if window.iter().any(|&sample| sample != 0) {
                let result = if let Some(reporter) = &reporter {
                    let progress = |sample| reporter.advance(sample);
                    self.transcribe_import_pcm16(window, PLAYBACK_PCM_RATE, 1, want_timing, Some(&progress))
                } else {
                    self.transcribe_import_pcm16(window, PLAYBACK_PCM_RATE, 1, want_timing, None)
                };
                match result {
                    Ok(result) => result,
                    Err(AsrError::NoTranscript) => (String::new(), None),
                    Err(error) => return Err(error),
                }
            } else {
                (String::new(), None)
            };
            self.cancellation.check().map_err(|e| AsrError::Io("Decode audio", e))?;
            commit(checkpoint, &words, timing).map_err(|e| AsrError::Io("Commit import recognition", e))
        });
        if mismatch {
            return Ok(MediaResumeOutcome::PrefixMismatch);
        }
        decoded?;
        Ok(if resume.is_some() { MediaResumeOutcome::PrefixMismatch } else { MediaResumeOutcome::Completed })
    }

    /// Sortformer identities are recording-global. Do not concatenate unrelated speaker IDs across windows or stage a decoded file. Bound the optional pass until the engine supports streaming global labeling.
    pub fn label_media_file(
        &self,
        file: File,
        model: &Path,
        plain: &str,
    ) -> Result<Vec<SpeakerSegment>, AsrError> {
        let path = local_selection(model)?;
        let model = open_gguf(&path)?;
        self.label_verified_media_file(file, &path, &model, plain)
    }

    /// Use the speaker model already opened and verified by the caller.
    pub fn label_verified_media_file(
        &self,
        file: File,
        speaker_path: &Path,
        speaker_file: &File,
        plain: &str,
    ) -> Result<Vec<SpeakerSegment>, AsrError> {
        const MAX_FRAMES: usize = 5 * 60 * RATE;
        let mut samples = Vec::new();
        decode(file, &self.cancellation, |window| {
            if window.len() > MAX_FRAMES - samples.len() {
                return Err(AsrError::InvalidAudio(
                    "Global speaker labeling for compressed imports currently supports up to five minutes. The plain transcript is still available.",
                ));
            }
            samples.extend_from_slice(window);
            Ok(())
        })?;
        let header = pcm_header(samples.len(), RATE as u32, 1)?;
        self.label_opened_input(
            Input::Pcm {
                header,
                samples: &samples,
            },
            speaker_path,
            speaker_file,
            plain,
        )
    }

    /// No decoded file is staged. Wait for both the decoder's final status and recognition before the caller can publish any words.
    pub fn transcribe_media_file(&self, file: File) -> Result<String, AsrError> {
        self.transcribe_media_prefix(file,None)
    }

    /// The decoded stream is still consumed to EOF to observe decoder failures. A retained AAC track supplies its original frame clock so trailing packet padding is not passed to recognition.
    pub fn transcribe_media_prefix(&self, file: File, frames: Option<u64>) -> Result<String, AsrError> {
        self.transcribe_media_inner(file, frames, None)
    }

    /// Report verified audio time after each recognition window. The container does not always declare a reliable duration.
    pub fn transcribe_media_file_with_progress(
        &self,
        file: File,
        observe: &(dyn Fn(Duration) + Sync),
    ) -> Result<String, AsrError> {
        self.transcribe_media_inner(file, None, Some(observe))
    }

    fn transcribe_media_inner(
        &self,
        file: File,
        mut frames: Option<u64>,
        observe: Option<&(dyn Fn(Duration) + Sync)>,
    ) -> Result<String, AsrError> {
        self.wait_for_background()?;
        let mut text = String::new();
        let mut consumed = 0_u64;
        decode(file, &self.cancellation, |window| {
            self.wait_for_background()?;
            let window = if let Some(left) = frames.as_mut() {
                let length = (*left).min(window.len() as u64) as usize;
                *left -= length as u64;
                &window[..length]
            } else { window };
            let start = Duration::from_secs_f64(consumed as f64 / RATE as f64);
            let end = Duration::from_secs_f64((consumed + window.len() as u64) as f64 / RATE as f64);
            let reporter = observe.map(|observe| WindowProgress::started(observe, start, end));
            let words = if let Some(reporter) = &reporter {
                let progress = |sample| reporter.advance(sample);
                self.recognize_media_window(window, Some(&progress))?
            } else {
                self.recognize_media_window(window, None)?
            };
            if !words.is_empty() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&words);
            }
            consumed += window.len() as u64;
            if let Some(reporter) = &reporter {
                reporter.complete();
            }
            Ok(())
        })?;
        if text.is_empty() {
            Err(AsrError::NoTranscript)
        } else {
            Ok(text)
        }
    }

    fn recognize_media_window(
        &self,
        window: &[i16],
        progress: Option<&(dyn Fn(DecodeProgress) + Sync)>,
    ) -> Result<String, AsrError> {
        if !window.iter().any(|&sample| sample != 0) {
            return Ok(String::new());
        }
        let result = if let Some(progress) = progress {
            let observe = |sample: DecodeProgress| progress(sample);
            self.transcribe_pcm16_with_progress(window, RATE as u32, 1, &observe)
        } else {
            self.transcribe_pcm16(window, RATE as u32, 1)
        };
        match result {
            Err(AsrError::NoTranscript) => Ok(String::new()),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_window_progress_reports_start_monotone_samples_and_completion() {
        let seen = Mutex::new(Vec::new());
        let observe = |at| seen.lock().unwrap().push(at);
        let reporter = WindowProgress::started(
            &observe,
            Duration::from_secs(10),
            Duration::from_secs(20),
        );
        reporter.advance(DecodeProgress { completed: 1, total: 4 });
        reporter.advance(DecodeProgress { completed: 1, total: 4 });
        reporter.advance(DecodeProgress { completed: 2, total: 4 });
        reporter.advance(DecodeProgress { completed: 5, total: 4 });
        reporter.advance(DecodeProgress { completed: 1, total: 0 });
        reporter.complete();
        reporter.complete();
        assert_eq!(
            seen.into_inner().unwrap(),
            [
                Duration::from_secs(10),
                Duration::from_millis(12_500),
                Duration::from_secs(15),
                Duration::from_secs(20),
            ]
        );
    }

    #[test]
    fn playback_discards_only_the_requested_prefix_across_short_pipe_reads() {
        let samples: Vec<i16> = (0..4_200).collect();
        let bytes: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
        let (send, receive) = std::sync::mpsc::sync_channel(4);
        let frames = read_playback_pcm(OddReads(&bytes), 123, &send).unwrap();
        drop(send);
        let decoded: Vec<_> = receive.into_iter().flatten().collect();
        assert_eq!(frames, 4_077);
        assert_eq!(decoded, samples[123..]);
    }

    #[test]
    fn playback_distinguishes_incomplete_pcm_and_a_seek_beyond_eof() {
        let (send, _receive) = std::sync::mpsc::sync_channel(4);
        assert_eq!(
            read_playback_pcm(&[12, 0, 1][..], 0, &send).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            read_playback_pcm(&[12, 0][..], 2, &send).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
    }

    /// OS pipe reads need not end on a PCM sample boundary.
    struct OddReads<'a>(&'a [u8]);

    impl Read for OddReads<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(127);
            self.0.read(&mut buf[..n])
        }
    }

    #[test]
    fn uneven_reads_and_window_boundaries_preserve_every_frame_in_order() {
        let mut original = vec![-321i16; 30 * 16_000 + 7];
        original.extend(std::iter::repeat_n(0, 12 * 16_000));
        original.extend_from_slice(&[123, -456]);
        let bytes: Vec<u8> = original.iter().flat_map(|x| x.to_le_bytes()).collect();
        let mut position = 0;
        let mut windows = 0;
        let tail = pcm_windows(OddReads(&bytes), |pcm| {
            assert!(pcm.len() <= 30 * 16_000);
            assert_eq!(pcm, &original[position..position + pcm.len()]);
            position += pcm.len();
            windows += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!((position, windows), (original.len() - 9, 2));
        assert_eq!(tail, [0, 0, 0, 0, 0, 0, 0, 123, -456]);
    }

    #[test]
    fn incomplete_last_sample_is_an_error_not_a_successful_transcript() {
        let result = pcm_windows(&[12, 0, 1][..], |_| Ok(()));
        assert!(matches!(result, Err(AsrError::InvalidAudio(_))));
    }

    #[test]
    fn codec_cancellation_reaps_a_child_with_a_blocked_pcm_pipe() {
        use std::io::{BufRead, Write};
        const STALLED: &str = "UTTERLANE_TEST_STALLED_CODEC_CHILD";
        if std::env::var_os(STALLED).is_some() {
            println!("stalled codec ready");
            io::stdout().flush().unwrap();
            loop {
                thread::park();
            }
        }
        let mut child = OwnedChild(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "media::tests::codec_cancellation_reaps_a_child_with_a_blocked_pcm_pipe", "--nocapture"])
                .env(STALLED, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.take().unwrap();
        assert!(io::BufReader::new(stdout).lines().any(|line| line.unwrap().ends_with("stalled codec ready")));
        let mut input = child.0.stdin.take().unwrap();
        let cancel = Cancellation::default();
        let (started, writing) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            let writer = scope.spawn(move || {
                input.write_all(&[0; 512]).unwrap();
                started.send(()).unwrap();
                input.write_all(&vec![0; 1024 * 1024])
            });
            let cancel_pipe = cancel.clone();
            scope.spawn(move || {
                let started = writing.recv_timeout(Duration::from_secs(3));
                cancel_pipe.cancel();
                started.unwrap();
            });
            assert_eq!(wait_codec(&mut child, &cancel).unwrap_err().kind(), ErrorKind::Interrupted);
            assert!(writer.join().unwrap().is_err());
        });
        assert!(child.0.try_wait().unwrap().is_some());
    }
}
