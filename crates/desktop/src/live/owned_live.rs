use super::{
    Live, LiveMonitor, LivePhase, LiveSegment, WORDLESS_WINDOW, owned_seam::WindowText,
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
    results: Option<Receiver<SavedResult>>,
    worker: Option<JoinHandle<bool>>,
}

enum SavedResult {
    Recognized(LiveSegment),
    Untimed(UntimedRecognition),
}

pub(crate) struct UntimedRecognition(Option<CrispAsr>);

impl OwnedLive {
    pub(crate) fn can_try(selection: &EngineSelection) -> bool {
        #[cfg(windows)]
        {
            selection.resources.processors.is_none_or(|count| count <= 1)
                && local_asr::resident::available()
                && local_asr::bundled_executable().is_some_and(|bundled| {
                    selection.executable == bundled
                        || selection.executable.canonicalize().is_ok_and(|selected| selected == bundled)
                })
        }
        #[cfg(not(windows))]
        {
            let _ = selection;
            false
        }
    }

    pub(crate) fn new(selection: EngineSelection) -> Self {
        let monitor = LiveMonitor::new(Some(&selection));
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
                    &cancellation,
                    selection,
                    |segment| {
                        send.send(segment)
                            .map_err(|_| io::ErrorKind::Interrupted.into())
                    },
                );
                let complete = match result {
                    Ok(complete) => complete,
                    Err(error) => {
                        if error.kind() != io::ErrorKind::Interrupted && cancellation.check().is_ok() {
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

    pub(crate) fn drain(&mut self, mut write: impl FnMut(&LiveSegment) -> io::Result<()>) -> Option<UntimedRecognition> {
        while let Some(result) = self
            .results
            .as_ref()
            .and_then(|results| results.try_recv().ok())
        {
            match result {
                SavedResult::Untimed(fallback) => return self.cancellation.check().is_ok().then_some(fallback),
                SavedResult::Recognized(segment) => {
                    if !self.commit(segment, &mut write) {
                        break;
                    }
                }
            }
        }
        None
    }

    pub(crate) fn into_untimed(mut self, fallback: UntimedRecognition) -> Live {
        let monitor = self.monitor.clone();
        let selection = monitor.0.selection.clone().expect("saved recognition has a selection");
        let cancellation = self.cancellation.clone();
        // The probe has handed back its engine and emitted no segments. Preserve its lease and cancellation so a failed handshake cannot repeat here.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        drop(self);
        monitor.0.timestamp_owned.store(false, Ordering::Relaxed);
        {
            let mut state = monitor.state();
            state.worker_running = true;
            state.phase = LivePhase::Preparing;
        }
        Live::start_with_monitor(selection, monitor, cancellation, fallback.0)
    }

    /// The caller has stopped writing input and released the follower. Drain EOF before sealing the journal.
    pub(crate) fn finish(mut self, mut write: impl FnMut(&LiveSegment) -> io::Result<()>) {
        while let Some(result) = self
            .results
            .as_ref()
            .and_then(|results| results.recv().ok())
        {
            let SavedResult::Recognized(segment) = result else {
                break;
            };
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
        self.results.take();
        if let Some(worker) = self.worker.take() {
            self.cancellation.cancel();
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
    cancellation: &Cancellation,
    selection: EngineSelection,
    mut send: impl FnMut(SavedResult) -> io::Result<()>,
) -> io::Result<bool> {
    let Some(mut windows) = OwnedWindows::new(format) else {
        send(SavedResult::Untimed(UntimedRecognition(None)))?;
        return Ok(false);
    };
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
    if !engine.supports_timed_words().map_err(io::Error::other)? {
        send(SavedResult::Untimed(UntimedRecognition(Some(engine))))?;
        return Ok(false);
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
            send(SavedResult::Recognized(prior.join(&mut next, format.sample_rate)?))?;
        }
        // The current hypothesis can paint immediately without launching a second decode.
        monitor.state().tentative = next.draft();
        previous = Some(next);
        monitor.stage(LivePhase::Ready);
        Ok(())
    };
    read_pcm(reader, channels, cancellation, |pcm| {
        windows.accept(pcm, &mut emit)
    })?;
    windows.finish(&mut emit)?;
    if let Some(last) = previous {
        send(SavedResult::Recognized(last.finish()))?;
    }
    Ok(true)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_survives_the_transition_to_untimed_recognition() {
        let selection = EngineSelection {
            executable: "unused-engine".into(),
            model: "unused-model".into(),
            language: None,
            resources: Default::default(),
        };
        let live = OwnedLive::new(selection);
        live.monitor.cancel_saved_audio_drain();
        let fallback = live.into_untimed(UntimedRecognition(None));
        assert_eq!(fallback.cancellation.check().unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}
