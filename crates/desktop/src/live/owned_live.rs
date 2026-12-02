use super::{
    Live, LiveMonitor, LivePhase, LiveSegment, WORDLESS_WINDOW, owned_seam::WindowText,
    owned_windows::OwnedWindows,
};
use crate::transcription::EngineSelection;
use crate::live_speakers::CaptureSpeakers;
use local_asr::{Cancellation, CrispAsr, TimedWord};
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
    pub(crate) speakers: Option<CaptureSpeakers>,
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
            speakers: None,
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
        let speakers = self.speakers.take();
        match thread::Builder::new()
            .name("utterlane-saved-asr".into())
            .spawn(move || {
                let result = read_and_recognize(
                    reader,
                    format,
                    &monitor,
                    &cancellation,
                    selection,
                    speakers,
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

    pub(crate) fn input_closed(&self) {
        self.monitor.0.timestamp_input_closed.store(true, Ordering::Release);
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
        // The timed route emitted no segments. Preserve its engine lease and cancellation, and leave the earlier PCM available for final recognition.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        drop(self);
        monitor.0.timestamp_owned.store(false, Ordering::Relaxed);
        {
            let mut state = monitor.state();
            state.worker_running = true;
            state.phase = LivePhase::Preparing;
            state.tentative = None;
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
    speakers: Option<CaptureSpeakers>,
    mut send: impl FnMut(SavedResult) -> io::Result<()>,
) -> io::Result<bool> {
    let Some(windows) = OwnedWindows::new(format) else {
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
    if let Some(language) = &selection.language {
        engine = engine.with_language(language).map_err(io::Error::other)?;
    }
    if !engine.supports_timed_words().map_err(io::Error::other)? {
        send(SavedResult::Untimed(UntimedRecognition(Some(engine))))?;
        return Ok(false);
    }
    let timed = recognize_windows(
        reader, format, windows, monitor, cancellation, speakers,
        |pcm| engine.transcribe_timed_pcm16(pcm, format.sample_rate, format.channels).map_err(io::Error::other),
        |pcm| {
            // A failed preview must not disable the authoritative decoder's lease.
            let draft = CrispAsr::new_with_cancellation(&selection.executable, &selection.model, cancellation.clone())
                .ok()?.with_resources(selection.resources.threads, selection.resources.processors);
            let draft = match selection.language.as_deref() {
                Some(language) => draft.with_language(language).ok()?,
                None => draft,
            };
            draft.draft_pcm16(pcm, format.sample_rate, format.channels).ok()
        },
        |segment| send(SavedResult::Recognized(segment)),
    )?;
    if !timed {
        cancellation.check()?;
        send(SavedResult::Untimed(UntimedRecognition(Some(engine))))?;
    }
    Ok(timed)
}

fn recognize_windows(
    reader: impl Read,
    format: InputFormat,
    mut windows: OwnedWindows,
    monitor: &LiveMonitor,
    cancellation: &Cancellation,
    mut speakers: Option<CaptureSpeakers>,
    mut decode: impl FnMut(&[i16]) -> io::Result<Option<Vec<TimedWord>>>,
    mut draft: impl FnMut(&[i16]) -> Option<String>,
    mut commit: impl FnMut(LiveSegment) -> io::Result<()>,
) -> io::Result<bool> {
    monitor.stage(LivePhase::Ready);
    let channels = usize::from(format.channels);
    let mut previous: Option<WindowText> = None;
    let mut checkpointed = false;
    let mut timing_unavailable = false;
    let mut draft_attempted = false;
    let mut have_speaker_text = false;
    let mut send_words = |speaker: &mut Option<CaptureSpeakers>, mut words: Vec<crate::live_speakers::SpeakerWord>| {
        if let Some(first) = words.first_mut() {
            if have_speaker_text {
                first.text.insert(0, ' ');
            }
            have_speaker_text = true;
        }
        if speaker.as_ref().is_some_and(|speaker| !speaker.words(words)) {
            speaker.take();
        }
    };
    let mut emit = |first: u64, owned: Range<u64>, pcm: &[i16]| {
        cancellation.check()?;
        if speakers.as_mut().is_some_and(|speaker| !speaker.audio(first, format, pcm)) {
            speakers.take();
        }
        monitor.stage(LivePhase::Recognizing);
        let started = Instant::now();
        let decoded = if pcm.iter().all(|&sample| sample == 0) {
            Vec::new()
        } else {
            let Some(words) = decode(pcm)? else {
                timing_unavailable = !checkpointed;
                return Err(io::Error::other("This speech result has no verified word timestamps."));
            };
            words
        };
        monitor.measure_decode(owned.end - owned.start, started.elapsed());
        let mut next = WindowText::new(first, owned, decoded);
        if let Some(prior) = previous.take() {
            let mut words = Vec::new();
            commit(prior.join(&mut next, format.sample_rate, speakers.is_some().then_some(&mut words))?)?;
            send_words(&mut speakers, words);
            checkpointed = true;
        }
        // The current hypothesis can paint immediately without launching a second decode.
        monitor.state().tentative = next.draft();
        previous = Some(next);
        monitor.stage(LivePhase::Ready);
        Ok(())
    };
    let pass = read_pcm(reader, channels, cancellation, |pcm| {
        windows.accept(pcm, &mut emit)?;
        if !draft_attempted && let Some((end_frame, prefix)) = windows.initial_draft() {
            draft_attempted = true;
            // A replaceable first caption must not compete with buffered work or be added during EOF drain.
            let live = || !monitor.0.timestamp_input_closed.load(Ordering::Acquire);
            let lag = monitor.state().captured_frames.saturating_sub(end_frame);
            if live() && lag <= u64::from(format.sample_rate) / 4
                && prefix.iter().any(|sample| sample.unsigned_abs() >= 200)
                && let Some(text) = draft(prefix)
                && live() && cancellation.check().is_ok()
            {
                monitor.state().tentative = Some(LiveSegment { start_frame: 0, end_frame, text });
            }
        }
        Ok(())
    }).and_then(|_| windows.finish(&mut emit));
    // The handshake checks the ABI, not whether the selected model can time this speech. Only switch schedulers before emitting any timed checkpoints; never join two different ownership schemes.
    if timing_unavailable {
        return Ok(false);
    }
    pass?;
    if let Some(last) = previous {
        let mut words = Vec::new();
        commit(last.finish(format.sample_rate, speakers.is_some().then_some(&mut words)))?;
        send_words(&mut speakers, words);
    }
    if let Some(speaker) = speakers {
        speaker.finish();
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
    use std::cell::Cell;

    #[test]
    fn a_first_draft_is_optional_and_never_owns_audio() {
        let format = InputFormat { sample_rate: 100, channels: 1 };
        for (samples, closed, sample, expected) in [
            (500, true, 1000_i16, 0),
            (600, false, 1000, 0),
            (400, false, 0, 0),
            (399, false, 1000, 0),
            (400, false, 1000, 1),
        ] {
            let pcm = sample.to_le_bytes().repeat(samples);
            let monitor = LiveMonitor::new(None);
            monitor.state().captured_frames = samples as u64;
            monitor.0.timestamp_input_closed.store(closed, Ordering::Release);
            let attempts = Cell::new(0);
            let mut commits = Vec::new();
            assert!(recognize_windows(
                pcm.as_slice(), format, OwnedWindows::new(format).unwrap(), &monitor,
                &Cancellation::default(), None,
                |_| Ok(Some(vec![TimedWord { start_frame: 0, end_frame: None, text: "authoritative".into() }])),
                |prefix| {
                    assert_eq!(prefix.len(), 400);
                    attempts.set(attempts.get() + 1);
                    Some("tentative".into())
                },
                |segment| { commits.push(segment); Ok(()) },
            ).unwrap());
            assert_eq!(attempts.get(), expected);
            let mut end = 0;
            for segment in commits {
                assert_eq!(segment.start_frame, end);
                assert_ne!(segment.text, "tentative");
                end = segment.end_frame;
            }
            assert_eq!(end, samples as u64);
        }
    }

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

    #[test]
    fn missing_timing_before_the_first_checkpoint_requests_untimed_recognition() {
        let format = InputFormat { sample_rate: 100, channels: 1 };
        let pcm = 1000_i16.to_le_bytes().repeat(1100);
        let timed = recognize_windows(
            pcm.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &LiveMonitor::new(None),
            &Cancellation::default(),
            None,
            |_| Ok(None),
            |_| None,
            |_| panic!("never checkpoint a result that has no native timing"),
        ).unwrap();
        assert!(!timed, "a model without usable timing must use the short-pause route");
    }

    #[test]
    fn missing_timing_after_a_checkpoint_requires_a_full_replay() {
        let format = InputFormat { sample_rate: 100, channels: 1 };
        let pcm = 1000_i16.to_le_bytes().repeat(3100);
        let mut calls = 0;
        let mut committed = Vec::new();
        let result = recognize_windows(
            pcm.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &LiveMonitor::new(None),
            &Cancellation::default(),
            None,
            |_| {
                calls += 1;
                Ok((calls < 3).then(|| vec![TimedWord { start_frame: 0, end_frame: None, text: "spoken".into() }]))
            },
            |_| None,
            |segment| { committed.push(segment); Ok(()) },
        );
        assert_eq!(committed.len(), 1);
        assert!(result.is_err(), "do not combine existing timed checkpoints with an untimed suffix");
    }
}
