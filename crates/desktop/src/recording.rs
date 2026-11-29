//! Desktop capture and recovery. `root` is the existing private directory for the capture store. Run device setup, Stop, journal discovery, transcript replay and export off the GUI thread.

use crate::{
    live::{Live, LiveMonitor},
    transcription::EngineSelection,
};
use capture_store::{PcmFormat, Record, Recorder, State, Store, Summary, Tail};
use std::{
    fs, io,
    path::Path,
    sync::{Arc, Mutex},
};
pub use utterlane_audio_input::{InputFormat, InputStatus};
use utterlane_audio_input::{InputSession, start_input};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Evidence {
    Completed,
    Interrupted,
    Empty,
    /// Header damage (no summary), or damage after a validated prefix (summary available).
    Damaged,
    Busy,
    /// I/O or access failure; do not infer that the journal is empty or corrupt.
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Take {
    pub id: String,
    pub evidence: Evidence,
    pub summary: Option<Summary>,
    pub detail: Option<String>,
}

impl Take {
    pub fn can_export(&self) -> bool {
        self.summary.is_some_and(|s| s.frames > 0)
    }
    /// Eligibility for an explicit action. The store rechecks ownership at deletion time.
    pub fn can_discard(&self) -> bool {
        !matches!(self.evidence, Evidence::Busy | Evidence::Unavailable)
    }

    fn from_summary(id: String, summary: Summary) -> Self {
        let evidence = if matches!(summary.tail, Tail::Damaged(_)) {
            Evidence::Damaged
        } else if summary.frames == 0 {
            Evidence::Empty
        } else if summary.state == State::Completed {
            Evidence::Completed
        } else {
            Evidence::Interrupted
        };
        let detail = match summary.tail {
            Tail::Clean => None,
            Tail::Short(bytes) => Some(format!(
                "{bytes} bytes in an incomplete final record were retained and excluded from replay"
            )),
            Tail::Damaged(bytes) => Some(format!(
                "{bytes} bytes following the validated prefix were retained and excluded from replay"
            )),
        };
        Self {
            id,
            evidence,
            summary: Some(summary),
            detail,
        }
    }
}

fn inspect_in(store: &Store, id: String) -> Take {
    match store.recover(&id) {
        Ok(recovered) => Take::from_summary(id, recovered.summary()),
        Err(error) => {
            let evidence = match error.kind() {
                io::ErrorKind::WouldBlock => Evidence::Busy,
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Evidence::Damaged,
                _ => Evidence::Unavailable,
            };
            Take {
                id,
                evidence,
                summary: None,
                detail: Some(error.to_string()),
            }
        }
    }
}

/// Return one row per discovered ID. An unreadable, damaged or busy journal does not prevent inspection of its neighbors.
pub fn discover(root: &Path) -> io::Result<Vec<Take>> {
    let store = Store::open(root)?;
    Ok(store
        .discover()?
        .into_iter()
        .map(|id| inspect_in(&store, id))
        .collect())
}

pub fn inspect(root: &Path, id: &str) -> io::Result<Take> {
    Ok(inspect_in(&Store::open(root)?, id.to_owned()))
}

/// Read committed text on demand, in commit order. Frame ranges use the recorded source clock. Startup discovery needs only the count; it does not load every transcript.
pub fn visit_segments(
    root: &Path,
    id: &str,
    mut visitor: impl FnMut(u64, u64, &str) -> io::Result<()>,
) -> io::Result<()> {
    Store::open(root)?.recover(id)?.visit(|record| {
        if let Record::Segment {
            start_frame,
            end_frame,
            text,
        } = record
        {
            visitor(start_frame, end_frame, text)?;
        }
        Ok(())
    })
}

/// Export only verified frames. Publish once in the destination directory after a successful write and file sync; never overwrite another file, including one created by a racing export.
pub fn export_wav(root: &Path, id: &str, destination: &Path) -> io::Result<()> {
    match fs::symlink_metadata(destination) {
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut capture = Store::open(root)?.recover(id)?;
    if capture.summary().frames == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no recoverable audio frames to export",
        ));
    }
    publish_new(destination, |file| capture.write_wav(file))
}

fn publish_new(
    destination: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    write(staged.as_file_mut())?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(destination)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// Explicit user action only. Leaving recovery or failing export does not call this.
pub fn discard(root: &Path, id: &str) -> io::Result<()> {
    Store::open(root)?.discard(id)
}

/// Writable end of one take. The first real PCM block supplies its format. There is no synthetic rate, silence, extra queue, or finish-on-drop.
pub struct PcmSink {
    store: Store,
    id: String,
    active: Option<(PcmFormat, Recorder)>,
    frames: u64,
    segments: u64,
    failed: bool,
    live: Option<Live>,
}

impl PcmSink {
    pub fn new(root: &Path, id: &str) -> io::Result<Self> {
        Ok(Self {
            store: Store::open(root)?,
            id: id.to_owned(),
            active: None,
            frames: 0,
            segments: 0,
            failed: false,
            live: None,
        })
    }

    pub fn new_with_live(root: &Path, id: &str, selection: EngineSelection) -> io::Result<Self> {
        let mut sink = Self::new(root, id)?;
        sink.live = Some(Live::start(selection));
        Ok(sink)
    }

    pub fn live_monitor(&self) -> Option<LiveMonitor> {
        self.live.as_ref().map(|live| live.monitor.clone())
    }

    /// Apply already-computed live results on the sole journal writer. This may synchronize a segment to disk; it never waits for inference. Normal audio callbacks drive this automatically via the storage consumer.
    pub fn poll_live(&mut self) {
        if let Some(mut live) = self.live.take() {
            live.drain(|s| self.commit_segment(s.start_frame, s.end_frame, &s.text));
            self.live = Some(live);
        }
    }

    /// Used directly by the bounded audio-input consumer worker. `Ok` means every sample in this block has been committed. An error terminates this sink; a later block cannot bridge missing audio.
    pub fn accept(&mut self, format: InputFormat, samples: &[i16]) -> io::Result<()> {
        self.ensure_healthy()?;
        let result = self.write_pcm(format, samples);
        if result.is_err() {
            self.failed = true;
        } else if self.live.is_some() {
            self.poll_live();
            if let Some(live) = &mut self.live {
                live.offer(format, self.frames, samples);
            }
        }
        result
    }

    fn ensure_healthy(&self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other(
                "capture stopped; inspect the retained prefix",
            ));
        }
        Ok(())
    }

    fn write_pcm(&mut self, format: InputFormat, samples: &[i16]) -> io::Result<()> {
        let format = PcmFormat {
            sample_rate: format.sample_rate,
            channels: format.channels,
        };
        let (original, recorder) = match &mut self.active {
            Some(active) => active,
            None => self
                .active
                .insert((format, self.store.start(&self.id, format)?)),
        };
        if *original != format {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "microphone format changed during this take",
            ));
        }
        self.frames = recorder.append_pcm(samples)?;
        Ok(())
    }

    pub fn commit_segment(
        &mut self,
        start_frame: u64,
        end_frame: u64,
        text: &str,
    ) -> io::Result<()> {
        self.ensure_healthy()?;
        let (_, recorder) = self.active.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no audio has been committed")
        })?;
        recorder.commit_segment(start_frame, end_frame, text)?;
        self.segments += 1;
        Ok(())
    }

    /// Called only after native input successfully stopped and drained. Does not rescan a long recording merely to report this writer's known committed counts.
    pub fn finish(mut self) -> io::Result<Take> {
        self.poll_live();
        drop(self.live.take());
        self.ensure_healthy()?;
        let (format, recorder) = self
            .active
            .ok_or_else(|| io::Error::other("capture stopped before the first block"))?;
        recorder.finish()?;
        Ok(Take::from_summary(
            self.id,
            Summary {
                format,
                frames: self.frames,
                segments: self.segments,
                state: State::Completed,
                tail: Tail::Clean,
            },
        ))
    }
}

/// Native controller. `start` can return before the first sample; report recording only when `status()` is `Ready`. Dropping the controller drains native input without writing an explicit Stop marker.
#[must_use = "dropping the handle ends microphone capture"]
pub struct RunningTake {
    input: InputSession,
    sink: Arc<Mutex<PcmSink>>,
    live: Option<LiveMonitor>,
}

fn worker_failed() -> io::Error {
    io::Error::other("capture storage worker panicked; inspect retained audio")
}

impl RunningTake {
    pub fn start(root: &Path, id: &str, mic: Option<&str>) -> io::Result<Self> {
        Self::start_sink(PcmSink::new(root, id)?, mic)
    }

    /// Explicit opt-in for dictation or a meeting. Missing/incompatible models disable captions only, and do not gate microphone startup.
    pub fn start_with_live(
        root: &Path,
        id: &str,
        mic: Option<&str>,
        selection: EngineSelection,
    ) -> io::Result<Self> {
        Self::start_sink(PcmSink::new_with_live(root, id, selection)?, mic)
    }

    pub fn live_monitor(&self) -> Option<LiveMonitor> {
        self.live.clone()
    }

    fn start_sink(sink: PcmSink, mic: Option<&str>) -> io::Result<Self> {
        let live = sink.live_monitor();
        let sink = Arc::new(Mutex::new(sink));
        let writer = Arc::clone(&sink);
        let input = start_input(mic, move |format, samples| {
            writer
                .lock()
                .map_err(|_| worker_failed().to_string())?
                .accept(format, samples)
                .map_err(|e| e.to_string())
        })
        .map_err(io::Error::other)?;
        Ok(Self { input, sink, live })
    }

    /// Nonblocking; `Ready` is reported by audio-input after the consumer has returned success.
    pub fn status(&self) -> InputStatus {
        self.input.status()
    }
    pub fn accepted_frames(&self) -> u64 {
        self.input.accepted_frames()
    }

    /// May wait for the current storage write; call on a recognition/storage worker, not a device or GUI callback.
    pub fn commit_segment(&self, start_frame: u64, end_frame: u64, text: &str) -> io::Result<()> {
        self.sink
            .lock()
            .map_err(|_| worker_failed())?
            .commit_segment(start_frame, end_frame, text)
    }

    pub fn stop(self) -> io::Result<Take> {
        // On source loss/overrun/storage failure, leave the valid prefix interrupted. Never mask a device error by sealing a partially drained session as complete.
        self.input.stop().map_err(io::Error::other)?;
        let sink = Arc::try_unwrap(self.sink)
            .map_err(|_| io::Error::other("capture worker is still attached"))?;
        sink.into_inner().map_err(|_| worker_failed())?.finish()
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn failure_after_partial_write_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("chosen.wav");
        let error = publish_new(&destination, |staged| {
            staged.write_all(b"partial audio")?;
            assert!(!destination.exists());
            Err(io::ErrorKind::StorageFull.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn file_created_by_someone_else_while_streaming_wins_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("chosen.wav");
        let error = publish_new(&destination, |staged| {
            staged.write_all(b"exported audio")?;
            fs::write(&destination, b"other file")
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(destination).unwrap(), b"other file");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
