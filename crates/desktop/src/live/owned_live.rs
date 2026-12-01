use super::{
    LiveMonitor, LivePhase, LiveSegment, LiveTuning, WORDLESS_WINDOW, owned_seam::WindowText,
    owned_windows::OwnedWindows,
};
use crate::transcription::EngineSelection;
use local_asr::{Cancellation, CrispAsr};
use std::{
    io::{self, Read},
    ops::Range,
    sync::{
        atomic::Ordering,
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::Instant,
};
use utterlane_audio_input::InputFormat;

/// The recorder still commits every original sample first. Recognition follows those bytes at its own pace.
pub(crate) struct OwnedLive {
    pub(crate) monitor: LiveMonitor,
    selection: Option<EngineSelection>,
    cancellation: Cancellation,
    results: Option<Receiver<LiveSegment>>,
    worker: Option<JoinHandle<bool>>,
}

impl OwnedLive {
    pub(crate) fn requested(selection: &EngineSelection) -> bool {
        std::env::var("UTTERLANE_LIVE_TRIAL").as_deref() == Ok("mobile")
            && cfg!(windows) // The installed resident worker protocol currently has a Windows loader.
            && selection.resources.processors.is_none_or(|count| count <= 1)
            && local_asr::bundled_executable().is_some_and(|bundled| {
                selection.executable == bundled
                    || selection.executable.canonicalize().is_ok_and(|selected| selected == bundled)
            })
    }

    pub(crate) fn new(selection: EngineSelection) -> Self {
        let monitor = LiveMonitor::new(Some(&selection), LiveTuning::default());
        monitor.0.timestamp_owned.store(true, Ordering::Relaxed);
        let cancellation = Cancellation::default();
        *monitor.0.timestamp_cancel.lock().unwrap() = Some(cancellation.clone());
        Self {
            monitor,
            selection: Some(selection),
            cancellation,
            results: None,
            worker: None,
        }
    }

    pub(crate) fn needs_reader(&self) -> bool {
        self.selection.is_some()
    }

    pub(crate) fn attach(&mut self, format: InputFormat, reader: impl Read + Send + 'static) {
        let Some(selection) = self.selection.take() else {
            return;
        };
        let monitor = self.monitor.clone();
        let cancellation = self.cancellation.clone();
        let (send, results) = mpsc::sync_channel(2);
        match thread::Builder::new()
            .name("utterlane-saved-asr".into())
            .spawn(move || {
                let result = read_and_recognize(
                    reader,
                    format,
                    &monitor,
                    cancellation,
                    selection,
                    |segment| {
                        send.send(segment)
                            .map_err(|_| io::ErrorKind::Interrupted.into())
                    },
                );
                let complete = match result {
                    Ok(()) => true,
                    Err(error) => {
                        if error.kind() != io::ErrorKind::Interrupted {
                            monitor.fail(error.to_string());
                        }
                        false
                    }
                };
                monitor.state().worker_running = false;
                complete
            }) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.results = Some(results);
            }
            Err(error) => {
                self.monitor.fail(error.to_string());
                self.monitor.state().worker_running = false;
            }
        }
    }

    pub(crate) fn captured(&self, frames: u64) {
        self.monitor.state().captured_frames = frames;
    }

    pub(crate) fn drain(&mut self, mut write: impl FnMut(&LiveSegment) -> io::Result<()>) {
        while let Some(segment) = self
            .results
            .as_ref()
            .and_then(|results| results.try_recv().ok())
        {
            if !self.commit(segment, &mut write) {
                break;
            }
        }
    }

    /// The caller has stopped writing input and released the follower. Drain EOF before sealing the journal.
    pub(crate) fn finish(mut self, mut write: impl FnMut(&LiveSegment) -> io::Result<()>) {
        while let Some(segment) = self
            .results
            .as_ref()
            .and_then(|results| results.recv().ok())
        {
            if !self.commit(segment, &mut write) {
                break;
            }
        }
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().unwrap_or(false))
            && self.monitor.state().error.is_none()
        {
            self.monitor.0.timestamp_eof.store(true, Ordering::Relaxed);
        }
    }

    fn commit(
        &mut self,
        segment: LiveSegment,
        write: &mut impl FnMut(&LiveSegment) -> io::Result<()>,
    ) -> bool {
        let start = self.monitor.state().committed_frames;
        if segment.start_frame != start || write(&segment).is_err() {
            self.monitor
                .fail("Could not checkpoint owned audio in the capture journal.".into());
            self.cancellation.cancel();
            self.results.take();
            return false;
        }
        let mut status = self.monitor.state();
        status.committed_frames = segment.end_frame;
        status.committed_segments += 1;
        if status
            .tentative
            .as_ref()
            .is_some_and(|draft| draft.end_frame <= segment.end_frame)
        {
            status.tentative = None;
        }
        if segment.text.trim().is_empty() {
            status.last_skipped = Some(super::SkippedRange {
                start_frame: segment.start_frame,
                end_frame: segment.end_frame,
                reason: WORDLESS_WINDOW,
            });
        } else {
            status.latest = Some(segment);
        }
        true
    }
}

impl Drop for OwnedLive {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.results.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.monitor.state().worker_running = false;
        self.monitor.settle(true);
    }
}

fn read_and_recognize(
    reader: impl Read,
    format: InputFormat,
    monitor: &LiveMonitor,
    cancellation: Cancellation,
    selection: EngineSelection,
    mut send: impl FnMut(LiveSegment) -> io::Result<()>,
) -> io::Result<()> {
    let mut windows = OwnedWindows::new(format)
        .ok_or_else(|| io::Error::other("Live word timing does not support this input format."))?;
    let mut engine = CrispAsr::new_with_cancellation(
        &selection.executable,
        &selection.model,
        cancellation.clone(),
    )
    .map_err(io::Error::other)?
    .with_resources(selection.resources.threads, selection.resources.processors);
    if let Some(language) = selection.language {
        engine = engine.with_language(&language).map_err(io::Error::other)?;
    }
    if !engine.has_resident_session() {
        return Err(io::Error::other(
            "This speech backend has no resident word timing.",
        ));
    }
    monitor.stage(LivePhase::Ready);
    let channels = usize::from(format.channels);
    let mut previous: Option<WindowText> = None;
    let mut emit = |first: u64, owned: Range<u64>, pcm: &[i16]| {
        cancellation.check()?;
        monitor.stage(LivePhase::Recognizing);
        let started = Instant::now();
        let decoded = if pcm.iter().all(|&sample| sample == 0) {
            Vec::new()
        } else {
            engine
                .transcribe_timed_pcm16(pcm, format.sample_rate, format.channels)
                .map_err(io::Error::other)?
                .ok_or_else(|| {
                    io::Error::other("This speech result has no verified word timestamps.")
                })?
        };
        monitor.measure_decode(owned.end - owned.start, started.elapsed());
        let mut next = WindowText::new(first, owned, decoded);
        if let Some(prior) = previous.take() {
            send(prior.join(&mut next, format.sample_rate)?)?;
        }
        // The current hypothesis can paint immediately without launching a second decode.
        monitor.state().tentative = next.draft();
        previous = Some(next);
        monitor.stage(LivePhase::Ready);
        Ok(())
    };
    read_pcm(reader, channels, &cancellation, |pcm| {
        windows.accept(pcm, &mut emit)
    })?;
    windows.finish(&mut emit)?;
    if let Some(last) = previous {
        send(last.finish())?;
    }
    Ok(())
}

fn read_pcm(
    mut reader: impl Read,
    channels: usize,
    cancellation: &Cancellation,
    mut consume: impl FnMut(&[i16]) -> io::Result<()>,
) -> io::Result<()> {
    let frame_bytes = channels * 2;
    let mut buffer = vec![0; 320 * frame_bytes];
    let mut pcm = Vec::with_capacity(buffer.len() / 2);
    let mut carry = 0;
    loop {
        cancellation.check()?;
        let read = reader.read(&mut buffer[carry..])?;
        if read == 0 {
            return if carry == 0 {
                Ok(())
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        let end = read + carry;
        let aligned = end - end % frame_bytes;
        pcm.extend(
            buffer[..aligned]
                .chunks_exact(2)
                .map(|p| i16::from_le_bytes([p[0], p[1]])),
        );
        consume(&pcm)?;
        pcm.clear();
        buffer.copy_within(aligned..end, 0);
        carry = end - aligned;
    }
}
