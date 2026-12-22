use crate::{Cancellation, OwnedChild, command};
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const SPEAKER_CHANNELS: usize = 8;
pub const MAX_SPEAKER_PUSH: usize = 192_000;
type Probability = [f32; SPEAKER_CHANNELS];

/// This companion is discovered beside the active engine, matching the resident speech worker.
pub fn active_speaker_stream() -> Option<PathBuf> {
    let executable = crate::engine::active_executable()?;
    let path = executable.with_file_name(if cfg!(windows) {
        "utterlane-speaker-stream.exe"
    } else {
        "utterlane-speaker-stream"
    });
    let canonical_exe = executable.canonicalize().ok()?;
    let canonical_path = path.canonicalize().ok()?;
    (canonical_path.is_file() && canonical_path.parent() == canonical_exe.parent()).then_some(path)
}

pub fn bundled_speaker_stream() -> Option<PathBuf> {
    active_speaker_stream()
}

pub struct SpeakerStream {
    child: SpeakerChild,
    writer: ChildStdin,
    frames: Option<Receiver<io::Result<Vec<Probability>>>>,
    reader: Option<JoinHandle<()>>,
    cancellation: Cancellation,
}

// File or decoder reads in the caller may stall while the native child is idle. Its lifetime must not depend on that caller reaching the next transport operation.
struct SpeakerChild {
    stop: Sender<()>,
    reaper: Option<JoinHandle<io::Result<()>>>,
}

impl SpeakerChild {
    fn supervise(mut child: OwnedChild, cancel: Cancellation) -> io::Result<Self> {
        let (stop, signal) = mpsc::channel();
        let reaper = thread::Builder::new().name("utterlane-speaker-reaper".into()).spawn(move || {
            while cancel.check().is_ok() {
                if !matches!(signal.recv_timeout(Duration::from_millis(25)), Err(RecvTimeoutError::Timeout)) {
                    break;
                }
            }
            child.terminate_and_reap()
        })?;
        Ok(Self { stop, reaper: Some(reaper) })
    }

    fn terminate_and_reap(&mut self) -> io::Result<()> {
        if let Some(reaper) = self.reaper.take() {
            let _ = self.stop.send(());
            reaper.join().map_err(|_| io::Error::other("Speaker process supervisor panicked."))??;
        }
        Ok(())
    }
}

impl Drop for SpeakerChild {
    fn drop(&mut self) {
        let _ = self.terminate_and_reap();
    }
}

impl SpeakerStream {
    pub fn open(worker: &Path, model: &Path, cancellation: Cancellation) -> io::Result<Self> {
        let _engine_gate = crate::engine::engine_use_gate()
            .map_err(|_| io::Error::other("The CrispASR engine is being updated."))?;
        let mut child = cancellation
            .spawn(
                command(worker)
                    .arg(model)
                    .arg("16")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null()),
            )
            .map_err(io::Error::other)?;
        let writer = child.0.stdin.take().expect("piped speaker input");
        let mut stdout = child.0.stdout.take().expect("piped speaker output");
        let child = SpeakerChild::supervise(child, cancellation.clone())?;
        let (send, frames) = mpsc::sync_channel(1);
        let reader = thread::Builder::new()
            .name("utterlane-speaker-results".into())
            .spawn(move || {
                let handshake = (|| {
                    let mut header = [0; 8];
                    stdout.read_exact(&mut header)?;
                    if &header != b"ULSP\x01\0\0\0" {
                        return Err(invalid_response());
                    }
                    Ok(Vec::new())
                })();
                let ok = handshake.is_ok();
                if send.send(handshake).is_err() || !ok {
                    return;
                }
                loop {
                    let response = read_rows(&mut stdout);
                    let ok = response.is_ok();
                    if send.send(response).is_err() || !ok {
                        break;
                    }
                }
            })?;
        let connection = Self {
            child,
            writer,
            frames: Some(frames),
            reader: Some(reader),
            cancellation,
        };
        connection.receive()?;
        Ok(connection)
    }

    /// One block of fresh 16 kHz mono PCM. Empty closes input and drains the native tail exactly once.
    pub fn push(&mut self, pcm: &[i16]) -> io::Result<Vec<Probability>> {
        if pcm.len() > MAX_SPEAKER_PUSH {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.cancellation.check()?;
        let mut request = Vec::with_capacity(4 + 2 * pcm.len());
        request.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        for &sample in pcm {
            request.extend_from_slice(&sample.to_le_bytes());
        }
        let Self {
            child,
            writer,
            frames,
            cancellation,
            ..
        } = self;
        thread::scope(|scope| {
            let (sent, written) = mpsc::sync_channel(1);
            let deadline = Instant::now() + REQUEST_TIMEOUT;
            scope.spawn(move || {
                let _ = sent.send(writer.write_all(&request));
            });
            let response = receive(
                frames.as_ref().expect("connected speaker output"),
                cancellation,
                deadline,
            )
            .and_then(|rows| {
                // A reply alone is not progress if an incompatible helper has
                // stopped consuming its input. Shut down the child before joining a blocked write.
                receive(&written, cancellation, deadline)?;
                Ok(rows)
            });
            if response.is_err() {
                child.terminate_and_reap()?;
            }
            response
        })
    }

    fn receive(&self) -> io::Result<Vec<Probability>> {
        receive(
            self.frames.as_ref().expect("connected speaker output"),
            &self.cancellation,
            Instant::now() + REQUEST_TIMEOUT,
        )
    }
}

impl Drop for SpeakerStream {
    fn drop(&mut self) {
        let _ = self.child.terminate_and_reap();
        self.frames.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

fn receive<T>(
    frames: &Receiver<io::Result<T>>,
    cancel: &Cancellation,
    deadline: Instant,
) -> io::Result<T> {
    loop {
        cancel.check()?;
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match frames.recv_timeout(Duration::from_millis(25)) {
            Ok(response) => return response,
            Err(RecvTimeoutError::Disconnected) => return Err(invalid_response()),
            Err(RecvTimeoutError::Timeout) => (),
        }
    }
}

fn invalid_response() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid speaker worker response.",
    )
}

fn read_rows(input: &mut impl Read) -> io::Result<Vec<Probability>> {
    let mut header = [0; 12];
    input.read_exact(&mut header)?;
    let rows = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    if header[..4] != [0; 4] || rows > 1400 {
        return Err(invalid_response());
    }
    let mut bytes = vec![0; rows * SPEAKER_CHANNELS * 4];
    input.read_exact(&mut bytes)?;
    bytes
        .chunks_exact(SPEAKER_CHANNELS * 4)
        .map(|row| {
            let mut output = [0.0; SPEAKER_CHANNELS];
            for (probability, data) in output.iter_mut().zip(row.chunks_exact(4)) {
                *probability = f32::from_le_bytes(data.try_into().unwrap());
                if !(0.0..=1.0).contains(probability) {
                    return Err(invalid_response());
                }
            }
            Ok(output)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffering_and_failed_inference_are_different_responses() {
        assert!(read_rows(&mut &([0; 12])[..]).unwrap().is_empty());
        let failed = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            read_rows(&mut failed.as_slice()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn non_finite_probabilities_and_truncated_frames_are_rejected() {
        let mut bytes = vec![0; 12 + SPEAKER_CHANNELS * 4];
        bytes[4] = 1;
        bytes[12..16].copy_from_slice(&0.75_f32.to_le_bytes());
        assert_eq!(read_rows(&mut bytes.as_slice()).unwrap()[0][0], 0.75);
        bytes[12..16].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(read_rows(&mut bytes.as_slice()).is_err());
        assert_eq!(
            read_rows(&mut &bytes[..13]).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
