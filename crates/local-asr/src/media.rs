//! Desktop imports use the packaged FFmpeg worker. Its stdin is the already verified, seekable file, not a pathname or a URL. Its stdout contains only mono PCM16LE at 16 kHz.
use super::{
    AsrError, Cancellation, CrispAsr, Input, OwnedChild, SpeakerSegment, command, local_selection,
    open_gguf, pcm_header,
};
use std::{
    fs::File,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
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
    write_pcm: impl FnOnce(&mut std::process::ChildStdin) -> io::Result<()>,
) -> io::Result<()> {
    use std::io::Seek;
    let mut cmd = command(&worker_path()?);
    cmd.arg("encode-m4a")
        .arg(rate.to_string())
        .arg(channels.to_string())
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null());
    let mut child = OwnedChild(cmd.spawn()?);
    let mut stdin = child.0.stdin.take().expect("piped PCM input");
    let sent = write_pcm(&mut stdin);
    drop(stdin);
    sent?;
    if !child.0.wait()?.success() {
        return Err(io::Error::other(
            "FFmpeg could not finalize the M4A/AAC recording.",
        ));
    }
    output.rewind()?;
    probe_file(output.try_clone()?)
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

/// Decode one frame to distinguish a supported audio track from an empty container, video-only 3GP or an unrelated file with a matching extension.
pub fn probe_file(file: File) -> io::Result<()> {
    let status = worker("probe", file)?.stdout(Stdio::null()).status()?;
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

fn pcm_windows(
    mut reader: impl Read,
    mut consume: impl FnMut(&[i16]) -> Result<(), AsrError>,
) -> Result<(), AsrError> {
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
            if !window.is_empty() {
                consume(&window)?;
            }
            return Ok(());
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
    consume: impl FnMut(&[i16]) -> Result<(), AsrError> + Send,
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
        let pcm = scope.spawn(move || pcm_windows(stdout, consume));
        while !pcm.is_finished() {
            cancellation
                .check()
                .map_err(|e| AsrError::Io("Decode audio", e))?;
            thread::sleep(Duration::from_millis(20));
        }
        pcm.join()
            .map_err(|_| AsrError::InvalidOutput("Audio consumer stopped unexpectedly."))??;
        let status = child
            .0
            .wait()
            .map_err(|e| AsrError::Io("Wait for FFmpeg", e))?;
        if !status.success() {
            return Err(AsrError::InvalidAudio(
                "FFmpeg could not finish decoding the audio track.",
            ));
        }
        Ok(())
    })
}

impl CrispAsr {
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
        let mut text = String::new();
        decode(file, &self.cancellation, |window| {
            if window.iter().all(|&s| s == 0) {
                return Ok(());
            }
            match self.transcribe_pcm16(window, RATE as u32, 1) {
                Ok(words) => {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&words);
                    Ok(())
                }
                Err(AsrError::NoTranscript) => Ok(()),
                Err(error) => Err(error),
            }
        })?;
        if text.is_empty() {
            Err(AsrError::NoTranscript)
        } else {
            Ok(text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        pcm_windows(OddReads(&bytes), |pcm| {
            assert!(pcm.len() <= 30 * 16_000);
            assert_eq!(pcm, &original[position..position + pcm.len()]);
            position += pcm.len();
            windows += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!((position, windows), (original.len(), 3));
    }

    #[test]
    fn incomplete_last_sample_is_an_error_not_a_successful_transcript() {
        let result = pcm_windows(&[12, 0, 1][..], |_| Ok(()));
        assert!(matches!(result, Err(AsrError::InvalidAudio(_))));
    }
}
