use super::{
    DEFAULT_QUIET_JOIN_MS, Live, LiveMonitor, LivePhase, LiveSegment, QUIET_PEAK, WORDLESS_WINDOW,
    final_decode::WindowCommitValidation,
    owned_seam::{JoinConflict, WindowText},
    owned_windows::OwnedWindows, preprocessing::Preprocessing,
};
use crate::transcription::{EngineSelection, SpeechInputs};
use crate::live_speakers::SpeakerFeed;
use crate::settings::LiveJoinMode;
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
    pub(crate) speaker_feed: SpeakerFeed,
    pub(crate) pre_normalize_audio: bool,
    pub(crate) join_mode: LiveJoinMode,
    /// End of the last accepted or deliberately skipped timed span. This can differ
    /// from the covered-frame total when a disputed join leaves an explicit gap.
    frontier_end: u64,
}

enum SavedResult {
    Recognized(LiveSegment),
    Untimed(UntimedRecognition),
}

pub(crate) struct UntimedRecognition(Option<CrispAsr>);

impl OwnedLive {
    pub(crate) fn can_try(selection: &EngineSelection) -> bool {
        selection.resources.processors.is_none_or(|count| count <= 1)
            && local_asr::resident::available()
            && local_asr::engine::is_packaged_or_managed_executable(&selection.executable)
    }

    pub(crate) fn new(selection: EngineSelection, speaker_feed: SpeakerFeed) -> Self {
        let monitor = LiveMonitor::for_recording(&selection);
        monitor.0.timestamp_owned.store(true, Ordering::Relaxed);
        let cancellation = Cancellation::default();
        *monitor.0.timestamp_cancel.lock().unwrap() = Some(cancellation.clone());
        Self {
            monitor,
            selection: Some(selection),
            cancellation,
            results: None,
            worker: None,
            speaker_feed,
            pre_normalize_audio: false,
            join_mode: LiveJoinMode::DesktopBoundarySafe,
            frontier_end: 0,
        }
    }

    pub(crate) fn needs_reader(&self) -> bool {
        self.selection.is_some()
    }

    pub(crate) fn attach(&mut self, format: InputFormat, reader: impl Read + Send + 'static) {
        let Some(selection) = self.selection.take() else {
            return;
        };
        self.monitor.state().sample_rate = format.sample_rate;
        let monitor = self.monitor.clone();
        let cancellation = self.cancellation.clone();
        let pre_normalize_audio = self.pre_normalize_audio;
        let (send, results) = mpsc::sync_channel(2);
        let speakers = self.speaker_feed.clone();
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
                    pre_normalize_audio,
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
        self.monitor.input_closed();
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
        // A recovery segment may start after an explicitly skipped dispute gap. It
        // must never start before the accepted frontier, which would duplicate or
        // reorder words already published.
        if segment.start_frame < self.frontier_end || write(&segment).is_err() {
            self.monitor
                .fail("Could not checkpoint owned audio in the capture journal.".into());
            self.cancellation.cancel();
            self.results.take();
            return false;
        }
        self.frontier_end = segment.end_frame;
        let mut status = self.monitor.state();
        // Covered frames stay a sum: the scheduler reports the gap as skipped, so a
        // later timestamp proof cannot mistake a sparse journal for a complete one.
        status.committed_frames += segment.end_frame - segment.start_frame;
        self.speaker_feed.committed(segment.end_frame);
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
    speakers: SpeakerFeed,
    pre_normalize_audio: bool,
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
    .with_resources(selection.resources.threads, selection.resources.processors)
    .for_recording(monitor.0.recording_priority.clone());
    if let Some(language) = selection.language {
        engine = engine.with_language(&language).map_err(io::Error::other)?;
    }
    let (_, paths) = engine.media_recovery_inputs(false)?;
    let inputs = SpeechInputs::read(paths)?;
    if !engine.supports_timed_words().map_err(io::Error::other)? {
        send(SavedResult::Untimed(UntimedRecognition(Some(engine))))?;
        return Ok(false);
    }
    inputs.verify()?;
    *monitor.0.timed_inputs.lock().unwrap() = Some(inputs.clone());
    let timed = recognize_windows(
        reader, format, windows, monitor, cancellation, speakers, pre_normalize_audio,
        |pcm, input_format| {
            inputs.verify()?;
            let words = engine.transcribe_timed_pcm16(pcm, input_format.sample_rate, input_format.channels).map_err(io::Error::other)?;
            inputs.verify()?;
            Ok(words)
        },
        |segment| send(SavedResult::Recognized(segment)),
    )?;
    if !timed {
        cancellation.check()?;
        monitor.note_timing_unavailable();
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
    speakers: SpeakerFeed,
    pre_normalize_audio: bool,
    mut decode: impl FnMut(&[i16], InputFormat) -> io::Result<Option<Vec<TimedWord>>>,
    mut commit: impl FnMut(LiveSegment) -> io::Result<()>,
) -> io::Result<bool> {
    monitor.stage(LivePhase::Ready);
    let channels = usize::from(format.channels);
    let mut previous: Option<WindowText> = None;
    let mut checkpointed = false;
    let mut timing_unavailable = false;
    let mut preprocessing = Preprocessing::new(format, pre_normalize_audio);
    let mut have_speaker_text = false;
    // The accepted-or-explicitly-skipped frontier. A disputed join never advances
    // it by accepting a hypothesis; the gap is reported as skipped and the next
    // bounded window starts a fresh chain at its own boundary.
    let mut frontier = 0_u64;
    let mut recovering = false;
    let mut send_words = |speakers: &SpeakerFeed, mut words: Vec<crate::live_speakers::SpeakerWord>, boundary| {
        if let Some(first) = words.first_mut() {
            if have_speaker_text {
                first.text.insert(0, ' ');
            }
            have_speaker_text = true;
        }
        speakers.words(words, boundary);
    };
    let mut emit = |first: u64, owned: Range<u64>, pcm: &[i16], eof: bool| {
        cancellation.check()?;
        monitor.stage(LivePhase::Recognizing);
        let started = Instant::now();
        let submitted = pcm.iter().any(|&sample| sample != 0);
        let decoded = {
            let _priority = speakers.has_feeds().then(|| speakers.prioritize_speech());
            let prepared = preprocessing.prepare(first, pcm, eof, cancellation)?;
            if !submitted {
                Vec::new()
            } else {
                let Some(mut words) = decode(prepared.pcm, prepared.format)? else {
                    timing_unavailable = !checkpointed;
                    if timing_unavailable {
                        monitor.note_timing_unavailable();
                    }
                    return Err(io::Error::other("This speech result has no verified word timestamps."));
                };
                prepared.restore_clock(&mut words);
                words
            }
        };
        if submitted {
            monitor.measure_decode((pcm.len() / channels) as u64, started.elapsed());
        }
        let seam = owned.start;
        let mut next = WindowText::new(first, owned, decoded);
        if monitor.join_mode() == LiveJoinMode::MobileTimestamp {
            // Mobile-style windows own words by start timestamp and commit each
            // window immediately, with no adjacent-hypothesis comparison or veto.
            // The draft must not repeat left-context words from before the owned range.
            next.start_owned();
            let draft = next.draft();
            let speaker_draft = (!eof && speakers.has_feeds())
                .then(|| next.speaker_draft(format.sample_rate));
            let mut mobile_words = Vec::new();
            let (segment, receipt) =
                next.timestamp_owned_sealed(format.sample_rate, Some(&mut mobile_words));
            frontier = segment.end_frame;
            let receipt = receipt.seal_with_segment_text(&segment.text);
            if let Some(speaker_draft) = speaker_draft {
                speakers.draft(speaker_draft);
            }
            commit(segment)?;
            monitor.record_window_receipt(receipt);
            send_words(&speakers, mobile_words, frontier);
            checkpointed = true;
            monitor.state().tentative = draft;
            monitor.stage(LivePhase::Ready);
            return Ok(());
        }
        if recovering && previous.is_none() {
            // The first window after a dispute starts a fresh chain. Drop its
            // overlap context; those frames are frozen or explicitly skipped.
            next.start_owned();
            recovering = false;
        }
        if let Some(prior) = previous.take() {
            // This proof deliberately uses the original source PCM and restored source-clock words. First verify a ±250 ms quiet buffer on both sides of the seam; then require both decodes to keep every word start outside that guard. Ownership is by start, so a native end estimate may bleed into the pause without making the seam unsafe.
            let rate = u64::from(format.sample_rate);
            let quiet = (rate * u64::from(DEFAULT_QUIET_JOIN_MS)).div_ceil(1000);
            monitor.record_safe_seam_candidate();
            let quiet_samples = (seam >= first + quiet).then(|| {
                let from = (seam - first - quiet) as usize;
                let to = (seam - first + quiet) as usize;
                from.checked_mul(channels)
                    .zip(to.checked_mul(channels))
                    .and_then(|(from, to)| pcm.get(from..to))
            });
            let pcm_quiet = quiet_samples
                .as_ref()
                .and_then(|window| window.as_ref())
                .is_some_and(|samples| {
                    samples
                        .iter()
                        .all(|sample| sample.unsigned_abs() <= QUIET_PEAK)
                });
            let rejection = match quiet_samples {
                None | Some(None) => Some(super::owned_seam::SafeSeamRejection::Timing),
                Some(Some(samples))
                    if !samples
                        .iter()
                        .all(|sample| sample.unsigned_abs() <= QUIET_PEAK) =>
                {
                    Some(super::owned_seam::SafeSeamRejection::Pcm)
                }
                Some(Some(_))
                    if !prior.clears_boundary(
                        seam,
                        quiet,
                        rate / 2,
                        format.sample_rate,
                    ) || !next.clears_boundary(
                        seam,
                        quiet,
                        rate / 2,
                        format.sample_rate,
                    ) =>
                {
                    Some(super::owned_seam::SafeSeamRejection::Words)
                }
                Some(Some(_)) => None,
            };
            if let Some(reason) = rejection {
                monitor.record_safe_seam_rejection(reason);
            }
            let independently_quiet = rejection.is_none();
            let mut words = Vec::new();
            monitor.record_join_attempt();
            let conflict_prior = prior.clone();
            let quiet_boundary = pcm_quiet
                && prior.places_words_clear_of_seam(seam, quiet)
                && next.places_words_clear_of_seam(seam, quiet);
            let join_result = if quiet_boundary {
                prior.join_sealed_quiet(&mut next, format.sample_rate, Some(&mut words))
            } else {
                prior.join_sealed(&mut next, format.sample_rate, Some(&mut words))
            };
            let (segment, receipt) = match join_result {
                Ok(pair) => pair,
                Err(JoinConflict(cause)) => {
                    // Commit the already left-validated prior window, keep only
                    // the conflicting next window's owned span locally unresolved,
                    // and continue instead of setting a sticky take-wide veto.
                    monitor.record_join_conflict(cause);
                    let mut conflict_words = Vec::new();
                    let (segment, receipt) = conflict_prior.finish_sealed(
                        format.sample_rate,
                        Some(&mut conflict_words),
                        WindowCommitValidation::ConflictRecovery,
                    );
                    let boundary = segment.end_frame;
                    let receipt = receipt.seal_with_segment_text(&segment.text);
                    commit(segment)?;
                    monitor.record_window_receipt(receipt);
                    frontier = boundary;
                    send_words(&speakers, conflict_words, boundary);
                    checkpointed = true;
                    if frontier < next.owned_end() {
                        monitor.skip(
                            frontier,
                            next.owned_end(),
                            "Disputed timed join; live text resumes from the next window.",
                        );
                    }
                    frontier = next.owned_end();
                    recovering = true;
                    {
                        let mut state = monitor.state();
                        state.tentative = None;
                    }
                    monitor.stage(LivePhase::Ready);
                    return Ok(());
                }
            };
            let boundary = segment.end_frame;
            let receipt = receipt.seal_with_segment_text(&segment.text);
            commit(segment)?;
            monitor.record_window_receipt(receipt);
            frontier = boundary;
            if independently_quiet {
                // The worker has sent this checkpoint. Stop also requires the writer to have committed it and the sealed source to prove the same boundary.
                monitor.0.quiet_prefix.store(boundary, Ordering::Relaxed);
                monitor.record_safe_seam(boundary);
            }
            send_words(&speakers, words, boundary);
            checkpointed = true;
        }
        // The current hypothesis can paint immediately without launching a second decode.
        if !eof && speakers.has_feeds() {
            speakers.draft(next.speaker_draft(format.sample_rate));
        }
        monitor.state().tentative = next.draft();
        previous = Some(next);
        monitor.stage(LivePhase::Ready);
        Ok(())
    };
    let pass = read_pcm(reader, channels, cancellation, |pcm| {
        windows.accept(pcm, &mut |first, owned, pcm| emit(first, owned, pcm, false))
    }).and_then(|_| windows.finish(&mut |first, owned, pcm| emit(first, owned, pcm, true)));
    // The handshake checks the ABI, not whether the selected model can time this speech. Only switch schedulers before emitting any timed checkpoints; never join two different ownership schemes.
    if timing_unavailable {
        return Ok(false);
    }
    pass?;
    if let Some(last) = previous {
        let mut words = Vec::new();
        let (segment, receipt) = last.finish_sealed(
            format.sample_rate,
            Some(&mut words),
            WindowCommitValidation::FinalTail,
        );
        let boundary = segment.end_frame;
        let receipt = receipt.seal_with_segment_text(&segment.text);
        commit(segment)?;
        monitor.record_window_receipt(receipt);
        send_words(&speakers, words, boundary);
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
    use std::{cell::Cell, io::Cursor};

    struct MeetingFeed<'a> {
        pcm: Cursor<&'a [u8]>,
        frame_bytes: u64,
        monitor: &'a LiveMonitor,
        draft_at: &'a Cell<Option<u64>>,
        read_frame: &'a Cell<u64>,
        eof: &'a Cell<bool>,
    }

    impl Read for MeetingFeed<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.draft_at.get().is_none() && self.monitor.state().tentative.is_some() {
                self.draft_at.set(Some(self.read_frame.get()));
            }
            let count = self.pcm.read(buffer)?;
            self.read_frame.set(self.pcm.position() / self.frame_bytes);
            self.eof.set(count == 0);
            Ok(count)
        }
    }

    #[test]
    fn accepted_clock_meeting_feasibility() {
        use crate::live_speakers::CaptureSpeakers;
        use crate::live_speakers::backend_tests::{SERIAL, broken_pipe_factory};

        let _serial = SERIAL.lock().unwrap();
        let mut quiet_requests = None;
        // The real reader, windower and seam decide what can become authoritative. The decoder
        // returns an unambiguous timed word each second and completes with no simulated delay.
        // A segment sent by the recognizer is only a lower bound: the writer must also commit it.
        for (case, rate, channels, duration, quiet_cuts, first_draft, first_segment, pre_stop) in [
            ("quiet control", 16_000, 1, 9, true, 64_000, 112_000, true),
            ("quiet with failing speaker", 16_000, 1, 9, true, 64_000, 112_000, true),
            ("short", 16_000, 1, 9, false, 96_000, 144_000, false),
            ("continuous mono", 16_000, 1, 18, false, 96_000, 256_000, true),
            ("continuous stereo", 48_000, 2, 18, false, 288_000, 716_480, true),
        ] {
            let format = InputFormat { sample_rate: rate, channels };
            let rate = u64::from(rate);
            let channels = usize::from(channels);
            let total = duration * rate;
            let stop = total - rate / 2;
            let source: Vec<i16> = (0..total)
                .flat_map(|frame| {
                    let ms = frame * 1000 / rate;
                    let sample = if quiet_cuts && ((2400..3100).contains(&ms) || (5400..6100).contains(&ms)) {
                        0
                    } else {
                        // Marks the absolute window origin for the decoder without making a quiet cut.
                        i16::try_from(1000 + frame / 32).unwrap()
                    };
                    (0..channels).map(move |channel| if channel == 0 { sample } else { -sample })
                })
                .collect();
            let pcm: Vec<_> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            let monitor = LiveMonitor::new(None);
            let draft_at = Cell::new(None);
            let read_frame = Cell::new(0);
            let eof = Cell::new(false);
            let mut requests = Vec::new();
            let mut segments = Vec::new();
            let (speaker_input, optional_result) = if case == "quiet with failing speaker" {
                let (mut speaker, result) = CaptureSpeakers::start_with(
                    "pipe-failure", Default::default(), broken_pipe_factory(), std::time::Duration::from_secs(2),
                ).unwrap();
                speaker.audio(0, format, &vec![1; 12_800]);
                (Some(speaker), Some(result))
            } else {
                (None, None)
            };
            assert!(recognize_windows(
                MeetingFeed {
                    pcm: Cursor::new(pcm.as_slice()),
                    frame_bytes: 2 * channels as u64,
                    monitor: &monitor,
                    draft_at: &draft_at,
                    read_frame: &read_frame,
                    eof: &eof,
                },
                format,
                OwnedWindows::new(format).unwrap(),
                &monitor,
                &Cancellation::default(),
                speaker_input.as_ref().map(CaptureSpeakers::word_output).into(),
                false,
                |window, _| {
                    let first = u64::try_from(window[0] - 1000).unwrap() * 32;
                    let end = first + (window.len() / channels) as u64;
                    assert_eq!(window, &source[first as usize * channels..end as usize * channels]);
                    requests.push((first, end));
                    let words = (0..duration)
                        .filter_map(|ordinal| {
                            let at = ordinal * rate + rate / 4;
                            let until = at + rate / 10;
                            (first <= at && until <= end).then(|| TimedWord {
                                start_frame: (at - first) as u32,
                                end_frame: Some((until - first) as u32),
                                text: format!(" word{ordinal}"),
                            })
                        })
                        .collect();
                    Ok(Some(words))
                },
                |segment| {
                    segments.push((read_frame.get(), eof.get(), segment));
                    Ok(())
                },
            ).unwrap(), "{case}");

            let first = &segments[0];
            eprintln!("{case}: rate={rate} channels={channels} stop={stop} eof={total} draft={:?} first_segment={} segment_at_eof={} requests={requests:?}",
                draft_at.get(), first.0, first.1);
            assert_eq!(first.2.start_frame, 0, "{case}: first owned interval");
            assert!(!first.2.text.trim().is_empty(), "{case}: first interval contains words");
            assert_eq!(draft_at.get(), Some(first_draft), "{case}: live draft");
            assert_eq!(first.0, first_segment, "{case}: earliest word handoff");
            assert_eq!(first.1, !pre_stop, "{case}: EOF at first handoff");
            assert_eq!(first.0 < stop, pre_stop, "{case}: pre-Stop clock");
            assert_eq!(segments.last().unwrap().2.end_frame, total);
            for pair in segments.windows(2) {
                assert_eq!(pair[0].2.end_frame, pair[1].2.start_frame, "{case}: owned frames");
            }
            let actual: Vec<_> = segments.iter().flat_map(|(_, _, segment)| segment.text.split_whitespace()).collect();
            let expected: Vec<_> = (0..duration).map(|word| format!("word{word}")).collect();
            assert_eq!(actual, expected, "{case}: ordered raw words");
            assert_eq!(read_frame.get(), total, "{case}: synthetic PCM frames");
            assert_eq!(requests.len(), 3 - usize::from(case == "short"), "{case}: speech requests");
            if let Some(result) = optional_result {
                speaker_input.unwrap().finish();
                assert!(result.wait(&Cancellation::default()).is_err());
                assert_eq!(quiet_requests.as_ref().unwrap(), &requests, "a speaker failure must not change ASR input");
            } else if case == "quiet control" {
                quiet_requests = Some(requests);
            }
        }
    }

    #[test]
    fn short_and_continuous_meetings_show_activity_and_draft_labels_before_stop() {
        use crate::live_speakers::{CaptureSpeakers, LiveSpeakerResult, SpeakerActivity, backend_tests::{SERIAL, TimedVoiceFixture}};
        use capture_store::{PcmFormat, Store};
        use std::{sync::mpsc, time::Duration};

        fn await_live<T>(
            duration: u64,
            phase: &str,
            speakers: &LiveSpeakerResult,
            observed: &std::sync::atomic::AtomicU64,
            mut witness: impl FnMut() -> Option<T>,
        ) -> T {
            // The scripted Stop depends on input-clock evidence. Give a progressing follower time to consume the burst, with separate bounds for stalls and overall fixture runtime.
            let started = Instant::now();
            let mut last_progress = started;
            let mut frames = observed.load(Ordering::Acquire);
            loop {
                if let Some(value) = witness() {
                    return value;
                }
                let now = Instant::now();
                let current = observed.load(Ordering::Acquire);
                if current > frames {
                    last_progress = now;
                    frames = current;
                }
                assert!(
                    now.duration_since(last_progress) < Duration::from_secs(12)
                        && now.duration_since(started) < Duration::from_secs(30),
                    "{duration} s Meeting: missing {phase}; activity {:?}, caption {:?}, unavailable words {}, speaker input frames {}",
                    speakers.activity(),
                    speakers.caption(),
                    speakers.word_labels_unavailable(),
                    frames,
                );
                thread::sleep(Duration::from_millis(10));
            }
        }

        let _serial = SERIAL.lock().unwrap();
        let format = InputFormat { sample_rate: 16_000, channels: 1 };
        for duration in [9u64, 18] {
            let root = tempfile::tempdir().unwrap();
            let store = Store::open(root.path()).unwrap();
            let mut recorder = store.start("meeting", PcmFormat { sample_rate: 16_000, channels: 1 }).unwrap();
            let pcm: Vec<_> = (0..duration * 16_000).map(|frame| (1000 + frame / 32) as i16).collect();
            let (factory, observed) = TimedVoiceFixture::new();
            let (capture, speakers) = CaptureSpeakers::start_with(
                "meeting", Default::default(), factory, Duration::from_secs(2),
            ).unwrap();
            let words = capture.word_output();
            let ack = words.clone();
            let input = recorder.follow_pcm();
            capture.follow(recorder.follow_pcm(), format);
            let (send, commits) = mpsc::channel();
            let (entered, decoding) = mpsc::sync_channel(1);
            let (resume, permit) = mpsc::sync_channel(1);
            let worker = thread::spawn(move || {
                let mut requests = Vec::new();
                let complete = recognize_windows(
                    input, format, OwnedWindows::new(format).unwrap(), &LiveMonitor::new(None),
                    &Cancellation::default(), Some(words).into(), false,
                    |samples, _| {
                        let start = (samples[0] as u64 - 1000) * 32;
                        let end = start + samples.len() as u64;
                        if requests.is_empty() {
                            entered.send(()).unwrap();
                            permit.recv_timeout(Duration::from_secs(2)).unwrap();
                        }
                        requests.push((start, end));
                        Ok(Some((0..duration).filter_map(|word| {
                            let at = word * 16_000 + 4000;
                            (start <= at && at + 2400 <= end).then(|| TimedWord {
                                start_frame: (at - start) as u32,
                                end_frame: (at + 2400 - start).try_into().ok(),
                                text: format!(" word{word}"),
                            })
                        }).collect()))
                    },
                    |segment| send.send(segment).map_err(io::Error::other),
                ).unwrap();
                assert!(complete);
                requests
            });
            let frames = |recorder: &mut capture_store::Recorder, from: usize, to: usize| {
                assert_eq!(recorder.append_pcm(&pcm[from..to]).unwrap(), to as u64);
            };
            frames(&mut recorder, 0, 16_000);
            await_live(duration, "first speaker activity", &speakers, &observed, || {
                (speakers.activity() == SpeakerActivity::Speaking(1)).then_some(())
            });
            assert!(speakers.caption().is_none(), "activity must not wait for the word clock");
            frames(&mut recorder, 16_000, 96_000);
            decoding.recv_timeout(Duration::from_secs(2)).unwrap();
            let before_decode = observed.load(Ordering::Acquire);
            thread::sleep(Duration::from_millis(70));
            // A push admitted immediately before the decode may complete; subsequent blocks must wait.
            assert!(observed.load(Ordering::Acquire) <= before_decode + 320);
            resume.send(()).unwrap();
            let first = await_live(duration, "first provisional excerpt", &speakers, &observed, || {
                speakers.caption().filter(|caption| caption.provisional)
            });
            assert_eq!(first.speaker, Some(1));
            assert_eq!(first.text, "word4");
            assert!(commits.try_recv().is_err(), "the first provisional excerpt precedes ownership");

            let mut published = Vec::new();
            if duration == 18 {
                frames(&mut recorder, 96_000, 176_000);
                await_live(duration, "second speaker activity", &speakers, &observed, || {
                    (speakers.activity() == SpeakerActivity::Speaking(2)).then_some(())
                });
                assert_eq!(speakers.caption().unwrap().text, first.text);
                frames(&mut recorder, 176_000, 256_000);
                let segment = commits.recv_timeout(Duration::from_secs(2)).unwrap();
                recorder.commit_segment(segment.start_frame, segment.end_frame, &segment.text).unwrap();
                ack.committed(segment.end_frame);
                published.push(segment.text);
                let updated = await_live(duration, "second provisional excerpt", &speakers, &observed, || {
                    speakers.caption().filter(|caption| caption.provisional && caption.speaker == Some(2))
                });
                assert_ne!(updated.text, first.text);
                assert_eq!(speakers.activity(), SpeakerActivity::Speaking(2));
            }

            let stop = duration as usize * 16_000 - 8000;
            frames(&mut recorder, if duration == 9 { 96_000 } else { 256_000 }, stop);
            assert!(speakers.caption().is_some(), "a label must be visible before Stop");
            frames(&mut recorder, stop, pcm.len());
            recorder.end_pcm_followers();
            let requests = worker.join().unwrap();
            for segment in commits {
                recorder.commit_segment(segment.start_frame, segment.end_frame, &segment.text).unwrap();
                ack.committed(segment.end_frame);
                published.push(segment.text);
            }
            recorder.finish().unwrap();
            capture.finish();
            let labels = speakers.wait(&Cancellation::default()).unwrap();
            assert!(labels.iter().any(|label| label.speaker == Some(1)));
            let expected: Vec<_> = (0..duration).map(|word| format!("word{word}")).collect();
            assert_eq!(published.join(" "), expected.join(" "));
            assert_eq!(requests.len(), if duration == 9 { 2 } else { 3 });
            eprintln!("{duration} s Meeting: speaker activity before first draft, provisional '{}' before Stop, {} ASR requests; exact fixture text", first.text, requests.len());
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
        let live = OwnedLive::new(selection, SpeakerFeed::default());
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
            SpeakerFeed::default(),
            false,
            |_, _| Ok(None),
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
            SpeakerFeed::default(),
            false,
            |_, _| {
                calls += 1;
                Ok((calls < 3).then(|| vec![TimedWord { start_frame: 0, end_frame: None, text: "spoken".into() }]))
            },
            |segment| { committed.push(segment); Ok(()) },
        );
        assert_eq!(committed.len(), 1);
        assert!(result.is_err(), "do not combine existing timed checkpoints with an untimed suffix");
    }

    #[test]
    fn cohere_complete_word_frames_reuse_each_owned_span_once_and_missing_timing_fails_closed() {
        const RATE: usize = 100;
        let format = InputFormat {
            sample_rate: RATE as u32,
            channels: 1,
        };
        let source: Vec<i16> = (0..1_200).map(|frame| (1000 + frame) as i16).collect();
        let bytes: Vec<u8> = source
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let words = [
            (100_u64, 140_u64, " cohere"),
            (420, 450, " overlap"),
            (600, 650, " once"),
            (900, 950, " final"),
        ];
        let mut committed = Vec::new();
        let monitor = LiveMonitor::new(None);
        let result = recognize_windows(
            bytes.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &monitor,
            &Cancellation::default(),
            SpeakerFeed::default(),
            false,
            |pcm, _| {
                let first = u64::from((pcm[0] - 1000) as u16);
                let end = first + pcm.len() as u64;
                Ok(Some(
                    words
                        .iter()
                        .filter(|&&(start, until, _)| start >= first && until <= end)
                        .map(|&(start, until, text)| TimedWord {
                            start_frame: (start - first) as u32,
                            end_frame: Some((until - first) as u32),
                            text: text.into(),
                        })
                        .collect(),
                ))
            },
            |segment| {
                committed.push(segment);
                Ok(())
            },
        );
        assert!(result.unwrap());
        assert_eq!(
            committed
                .iter()
                .map(|segment| (segment.start_frame, segment.end_frame))
                .collect::<Vec<_>>(),
            vec![(0, 500), (500, 1_200)]
        );
        assert_eq!(
            committed
                .iter()
                .map(|segment| segment.text.trim())
                .collect::<Vec<_>>()
                .join(" "),
            "cohere overlap once final"
        );
        assert_eq!(
            committed
                .iter()
                .map(|segment| segment.text.matches("overlap").count())
                .sum::<usize>(),
            1
        );

        let source: Vec<i16> = (0..3_100).map(|frame| (1000 + frame) as i16).collect();
        let bytes: Vec<u8> = source
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let all = [
            (100_u64, 140_u64, " cohere"),
            (420, 450, " overlap"),
            (700, 740, " next"),
            (1100, 1140, " again"),
        ];
        let mut calls = 0;
        let mut committed = Vec::new();
        let result = recognize_windows(
            bytes.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &LiveMonitor::new(None),
            &Cancellation::default(),
            SpeakerFeed::default(),
            false,
            |pcm, _| {
                calls += 1;
                if calls == 3 {
                    return Ok(None);
                }
                let first = u64::from((pcm[0] - 1000) as u16);
                let end = first + pcm.len() as u64;
                Ok(Some(
                    all.iter()
                        .filter(|&&(start, until, _)| start >= first && until <= end)
                        .map(|&(start, until, text)| TimedWord {
                            start_frame: (start - first) as u32,
                            end_frame: Some((until - first) as u32),
                            text: text.into(),
                        })
                        .collect(),
                ))
            },
            |segment| {
                committed.push(segment);
                Ok(())
            },
        );
        assert_eq!(calls, 3);
        assert!(
            result.is_err(),
            "missing timing after a checkpoint must fail closed instead of using raw overlapping text"
        );
        assert_eq!(committed.len(), 1);
        assert_eq!((committed[0].start_frame, committed[0].end_frame), (0, 500));
        assert_eq!(committed[0].text.trim(), "cohere overlap");
        assert_eq!(committed[0].text.matches("overlap").count(), 1);
        assert!(
            committed
                .iter()
                .all(|segment| !segment.text.contains("next") && !segment.text.contains("again")),
            "missing timing must not emit raw text for the unresolved window"
        );
    }

    fn run_seam_witness(
        format: InputFormat,
        source: Vec<i16>,
        marker_div: usize,
        words: Vec<(u64, u64, &'static str)>,
        pre_normalize_audio: bool,
    ) -> (Vec<u64>, Vec<LiveSegment>, Vec<usize>, crate::finalization::LiveJoinDiagnostics) {
        let bytes: Vec<u8> = source
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let monitor = LiveMonitor::new(None);
        let mut segments = Vec::new();
        let mut requests = Vec::new();
        let result = recognize_windows(
            bytes.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &monitor,
            &Cancellation::default(),
            SpeakerFeed::default(),
            pre_normalize_audio,
            |pcm, observed_format| {
                let observed_channels = usize::from(observed_format.channels);
                requests.push(pcm.len() / observed_channels);
                let first = ((i64::from(pcm[0]) - 1000) * marker_div as i64) as u64;
                let end = first + (pcm.len() / observed_channels) as u64;
                let timed = words
                    .iter()
                    .filter(|&&(start, until, _)| start >= first && until <= end)
                    .map(|&(start, until, text)| TimedWord {
                        start_frame: (start - first) as u32,
                        end_frame: Some((until - first) as u32),
                        text: text.into(),
                    })
                    .collect();
                Ok(Some(timed))
            },
            |segment| {
                segments.push(segment);
                Ok(())
            },
        );
        result.unwrap();
        (
            monitor.safe_seams().unwrap_or_default(),
            segments,
            requests,
            monitor.diagnostics(),
        )
    }

    #[test]
    fn a_realistic_quiet_pause_records_a_safe_seam_centered_in_the_pause() {
        const RATE: usize = 100;
        let format = InputFormat { sample_rate: RATE as u32, channels: 1 };
        // A normal 0.8 s pause after 3 s of speech. The quiet cut must sit inside
        // the pause so the ±250 ms PCM quiet guard succeeds on both sides.
        let mut source: Vec<i16> = (0..800).map(|frame| (1000 + frame) as i16).collect();
        for sample in &mut source[300..380] {
            *sample = 0;
        }
        let words = vec![
            (100, 130, " alpha"),
            (240, 260, " before"),
            (420, 450, " after"),
            (600, 630, " last"),
        ];
        let (seams, segments, _, diagnostics) = run_seam_witness(format, source, 1, words, false);
        assert_eq!(seams, vec![325], "seam should be 250 ms into the observed quiet run");
        assert_eq!(diagnostics.join_attempts, 1);
        assert_eq!(diagnostics.join_conflicts, 0);
        assert_eq!(diagnostics.safe_seam_candidates, 1);
        assert_eq!(diagnostics.safe_seams_recorded, 1);
        assert_eq!(diagnostics.safe_seam_rejected_pcm, 0);
        assert_eq!(diagnostics.safe_seam_rejected_words, 0);
        assert_eq!(diagnostics.safe_seam_rejected_timing, 0);
        let text = segments
            .iter()
            .map(|segment| segment.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(text, "alpha before after last");
        for pair in segments.windows(2) {
            assert_eq!(pair[0].end_frame, pair[1].start_frame);
        }
    }

    #[test]
    fn a_word_inside_the_safe_seam_word_guard_is_not_recorded() {
        const RATE: usize = 100;
        let format = InputFormat { sample_rate: RATE as u32, channels: 1 };
        let mut source: Vec<i16> = (0..800).map(|frame| (1000 + frame) as i16).collect();
        for sample in &mut source[300..360] {
            *sample = 0;
        }
        for sample in &mut source[380..500] {
            *sample = 0;
        }
        // A word onset 35 frames after the seam center is inside the ±50-frame
        // word-free guard even though the PCM quiet window itself is clean.
        let words = vec![
            (100, 130, " alpha"),
            (240, 260, " before"),
            (360, 380, " inside"),
            (510, 540, " after"),
            (700, 730, " last"),
        ];
        let (seams, segments, _, diagnostics) = run_seam_witness(format, source, 1, words, false);
        assert!(seams.is_empty(), "a word inside the guard must reject the safe seam");
        assert_eq!(diagnostics.safe_seam_candidates, 1);
        assert_eq!(diagnostics.safe_seams_recorded, 0);
        assert_eq!(diagnostics.safe_seam_rejected_words, 1);
        let text = segments
            .iter()
            .map(|segment| segment.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(text, "alpha before inside after last");
    }

    #[test]
    fn pre_normalized_stereo_records_safe_seams_on_the_restored_source_clock() {
        const RATE: usize = 16_000;
        const TOTAL: usize = 10 * RATE;
        let format = InputFormat { sample_rate: RATE as u32, channels: 2 };
        // 32-frame marker buckets survive the 16 kHz mono downmix exactly.
        let mut source = vec![0i16; TOTAL * 2];
        for frame in 0..TOTAL {
            let marker = (1000 + frame / 32) as i16;
            source[frame * 2] = marker;
            source[frame * 2 + 1] = marker;
        }
        for frame in 3 * RATE..(9 * RATE) / 2 {
            source[frame * 2] = 0;
            source[frame * 2 + 1] = 0;
        }
        let words: Vec<(u64, u64, &'static str)> = vec![
            ((RATE / 2) as u64, (RATE / 2 + 400) as u64, " alpha"),
            ((2 * RATE) as u64, (2 * RATE + 400) as u64, " before"),
            ((5 * RATE) as u64, (5 * RATE + 400) as u64, " after"),
            (((15 * RATE) / 2) as u64, ((15 * RATE) / 2 + 400) as u64, " last"),
        ];
        let (seams, segments, _, diagnostics) = run_seam_witness(format, source, 32, words, true);
        assert_eq!(
            seams,
            vec![52_000],
            "pre-normalized live windows must still record a source-clock safe seam"
        );
        assert_eq!(diagnostics.safe_seams_recorded, 1);
        assert_eq!(diagnostics.safe_seam_rejected_words, 0);
        let text = segments
            .iter()
            .map(|segment| segment.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(text, "alpha before after last");
    }

    #[test]
    fn join_conflicts_record_bounded_local_diagnostics_without_content() {
        const RATE: usize = 100;
        let format = InputFormat { sample_rate: RATE as u32, channels: 1 };
        let source: Vec<i16> = (0..1_200).map(|frame| (1000 + frame) as i16).collect();
        let bytes: Vec<u8> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let monitor = LiveMonitor::new(None);
        let mut committed = Vec::new();
        recognize_windows(
            bytes.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &monitor,
            &Cancellation::default(),
            SpeakerFeed::default(),
            false,
            |pcm, _| {
                let first = u64::from((pcm[0] - 1000) as u16);
                let words = if first == 0 {
                    vec![
                        TimedWord { start_frame: 300, end_frame: Some(320), text: " early".into() },
                        TimedWord { start_frame: 480, end_frame: Some(495), text: " left".into() },
                    ]
                } else {
                    vec![
                        TimedWord { start_frame: 60, end_frame: Some(75), text: " right".into() },
                        TimedWord { start_frame: 300, end_frame: Some(320), text: " later".into() },
                    ]
                };
                Ok(Some(words))
            },
            |segment| {
                committed.push(segment);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            committed.len(),
            1,
            "the already left-validated prior window commits instead of a take-wide veto"
        );
        assert_eq!(
            (committed[0].start_frame, committed[0].end_frame, committed[0].text.as_str()),
            (0, 500, "early left")
        );
        let diagnostic = monitor.diagnostics();
        assert_eq!(diagnostic.join_attempts, 1);
        assert_eq!(diagnostic.join_conflicts, 1);
        assert_eq!(diagnostic.join_conflict_no_shared, 1);
        assert_eq!(diagnostic.join_conflict_ambiguous_repeat, 0);
        assert_eq!(monitor.speech_context(true).join_diagnostics, diagnostic);
        assert!(!format!("{diagnostic:?}").contains("early"));
    }

    fn run_quiet_boundary_fixture(
        source: Vec<i16>,
        words: &[(u64, u64, &'static str)],
    ) -> (bool, Vec<LiveSegment>, LiveMonitor) {
        const RATE: usize = 1_000;
        let format = InputFormat { sample_rate: RATE as u32, channels: 1 };
        let bytes: Vec<u8> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let monitor = LiveMonitor::new(None);
        // `recognize_windows` normally runs beneath `OwnedLive`, whose capture and
        // commit paths update the monitor's frame accounting. This direct fixture
        // must mirror that accounting so skipped conflict frames never leave
        // `snapshot` subtracting committed and skipped frames from zero.
        monitor.state().captured_frames = source.len() as u64;
        let mut committed = Vec::new();
        let complete = recognize_windows(
            bytes.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &monitor,
            &Cancellation::default(),
            SpeakerFeed::default(),
            false,
            |pcm, _| {
                let first = u64::from((pcm[0] - 1_000) as u16);
                let end = first + pcm.len() as u64;
                Ok(Some(
                    words
                        .iter()
                        .filter_map(|&(start, until, text)| {
                            // The right hypothesis misses the left-context word at its edge;
                            // the left window ends before the right phrase begins.
                            let visible = start >= first
                                && until <= end
                                && !(first > 0 && text == " left");
                            visible.then(|| TimedWord {
                                start_frame: (start - first) as u32,
                                end_frame: Some((until - first) as u32),
                                text: text.into(),
                            })
                        })
                        .collect(),
                ))
            },
            |segment| {
                {
                    let mut state = monitor.state();
                    state.committed_frames += segment.end_frame - segment.start_frame;
                    state.committed_segments += 1;
                }
                committed.push(segment);
                Ok(())
            },
        )
        .unwrap();
        let state = monitor.snapshot();
        assert_eq!(
            state.pending_frames, 0,
            "the direct fixture must account for every captured frame: {state:?}"
        );
        (complete, committed, monitor)
    }

    #[test]
    fn quiet_boundary_without_a_shared_word_commits_both_sides_instead_of_conflicting() {
        const TOTAL: usize = 6_000;
        // Speech [0..3.0 s), a 1.3 s pause covering the centred cut at 3.25 s, then speech.
        let source: Vec<i16> = (0..TOTAL)
            .map(|frame| {
                if (3_000..4_300).contains(&frame) {
                    0
                } else {
                    (1_000 + frame) as i16
                }
            })
            .collect();
        // The `left` word's native end bleeds 50 ms into the pause; ownership is by
        // start, and the ±250 ms PCM proof still makes the boundary safe.
        let words = [
            (500_u64, 800_u64, " alpha"),
            (2_850, 3_050, " left"),
            (4_300, 4_600, " next"),
            (5_000, 5_400, " omega"),
        ];
        let (complete, committed, monitor) = run_quiet_boundary_fixture(source, &words);
        assert!(complete);
        let state = monitor.snapshot();
        assert_eq!(state.skipped_frames, 0, "a verified quiet pause must not skip audio: {state:?}");
        assert_eq!(
            committed
                .iter()
                .map(|segment| (segment.start_frame, segment.end_frame, segment.text.trim()))
                .collect::<Vec<_>>(),
            vec![
                (0, 3_250, "alpha left"),
                (3_250, 6_000, "next omega"),
            ]
        );
        let diagnostics = monitor.diagnostics();
        assert_eq!(diagnostics.join_conflicts, 0);
        assert_eq!(diagnostics.safe_seams_recorded, 0);
        assert_eq!(diagnostics.safe_seam_rejected_words, 1);
    }

    #[test]
    fn quiet_boundary_with_a_word_start_inside_the_guard_still_conflicts() {
        const TOTAL: usize = 6_000;
        let source: Vec<i16> = (0..TOTAL)
            .map(|frame| {
                if (3_000..4_300).contains(&frame) {
                    0
                } else {
                    (1_000 + frame) as i16
                }
            })
            .collect();
        // `left` starts 150 ms before the 3.25 s seam, inside its ±250 ms guard.
        let words = [
            (500_u64, 800_u64, " alpha"),
            (3_100, 3_300, " left"),
            (4_300, 4_600, " next"),
            (5_000, 5_400, " omega"),
        ];
        let (complete, committed, monitor) = run_quiet_boundary_fixture(source, &words);
        assert!(complete);
        let state = monitor.snapshot();
        assert_eq!(state.skipped_frames, 2_750);
        assert_eq!(
            committed
                .iter()
                .map(|segment| (segment.start_frame, segment.end_frame, segment.text.trim()))
                .collect::<Vec<_>>(),
            vec![(0, 3_250, "alpha left")]
        );
        let diagnostics = monitor.diagnostics();
        assert_eq!(diagnostics.join_conflicts, 1);
        assert_eq!(diagnostics.join_conflict_no_shared, 1);
    }

    #[test]
    fn non_quiet_boundary_with_clear_word_starts_still_conflicts() {
        const TOTAL: usize = 7_000;
        let source: Vec<i16> = (0..TOTAL).map(|frame| (1_000 + frame) as i16).collect();
        // The first 5 s early cut emits at 6 s. `left` starts at 4.65 s and the
        // right-only `next` word ends after the 6 s lookahead, clear of both sides
        // of the ±250 ms guard around the 5 s seam.
        let words = [
            (100_u64, 300_u64, " alpha"),
            (4_650, 4_800, " left"),
            (5_350, 6_100, " next"),
        ];
        let (complete, committed, monitor) = run_quiet_boundary_fixture(source, &words);
        assert!(complete);
        let state = monitor.snapshot();
        assert_eq!(state.skipped_frames, 2_000);
        assert_eq!(
            committed
                .iter()
                .map(|segment| (segment.start_frame, segment.end_frame, segment.text.trim()))
                .collect::<Vec<_>>(),
            vec![(0, 5_000, "alpha left")]
        );
        let diagnostics = monitor.diagnostics();
        assert_eq!(diagnostics.join_conflicts, 1);
        assert_eq!(diagnostics.safe_seam_rejected_pcm, 1);
    }

    #[test]
    fn hard_cut_inside_a_short_quiet_run_uses_the_verified_quiet_boundary() {
        const TOTAL: usize = 6_500;
        // A 500 ms pause around the 5 s early cut: too short to schedule a quiet
        // cut (which needs 600 ms), but still quiet in the full ±250 ms seam guard.
        let source: Vec<i16> = (0..TOTAL)
            .map(|frame| {
                if (4_750..5_250).contains(&frame) {
                    0
                } else {
                    (1_000 + frame) as i16
                }
            })
            .collect();
        let words = [
            (100_u64, 300_u64, " alpha"),
            (4_650, 4_800, " left"),
            (5_350, 6_100, " next"),
        ];
        let (complete, committed, monitor) = run_quiet_boundary_fixture(source, &words);
        assert!(complete);
        let state = monitor.snapshot();
        assert_eq!(state.skipped_frames, 0);
        assert_eq!(
            committed
                .iter()
                .map(|segment| (segment.start_frame, segment.end_frame, segment.text.trim()))
                .collect::<Vec<_>>(),
            vec![(0, 5_000, "alpha left"), (5_000, 6_500, "next")]
        );
        let diagnostics = monitor.diagnostics();
        assert_eq!(diagnostics.join_conflicts, 0);
        assert_eq!(diagnostics.safe_seams_recorded, 0);
        assert_eq!(diagnostics.safe_seam_rejected_words, 1);
    }

    #[test]
    fn mobile_timestamp_join_owns_words_by_start_without_seam_veto() {
        const RATE: usize = 100;
        let format = InputFormat { sample_rate: RATE as u32, channels: 1 };
        let source: Vec<i16> = (0..1_200).map(|frame| (1000 + frame) as i16).collect();
        let bytes: Vec<u8> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let monitor = LiveMonitor::new(None);
        monitor.set_join_mode(crate::settings::LiveJoinMode::MobileTimestamp);
        let mut committed = Vec::new();
        let mut requests = Vec::new();
        recognize_windows(
            bytes.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &monitor,
            &Cancellation::default(),
            SpeakerFeed::default(),
            false,
            |pcm, _| {
                let first = u64::from((pcm[0] - 1000) as u16);
                requests.push(first);
                let words = if first == 0 {
                    vec![
                        TimedWord { start_frame: 300, end_frame: Some(320), text: " alpha".into() },
                        TimedWord { start_frame: 480, end_frame: Some(520), text: " boundary".into() },
                    ]
                } else {
                    vec![
                        TimedWord { start_frame: 80, end_frame: Some(95), text: " other".into() },
                        TimedWord { start_frame: 90, end_frame: Some(110), text: " leaked".into() },
                        TimedWord { start_frame: 300, end_frame: Some(320), text: " later".into() },
                        TimedWord { start_frame: 600, end_frame: Some(620), text: " final".into() },
                    ]
                };
                Ok(Some(words))
            },
            |segment| {
                committed.push(segment);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(requests, vec![0, 400]);
        assert_eq!(committed.len(), 2);
        assert_eq!(
            (committed[0].start_frame, committed[0].end_frame, committed[0].text.trim()),
            (0, 500, "alpha boundary")
        );
        assert_eq!(
            (committed[1].start_frame, committed[1].end_frame, committed[1].text.trim()),
            (500, 1_200, "later final"),
            "Mobile-style ownership keeps only words whose start lies in the window's owned range"
        );
        let receipts = monitor.window_receipts().unwrap();
        assert_eq!(receipts.len(), 2);
        assert!(receipts.iter().all(|receipt| receipt.validation == WindowCommitValidation::TimestampOwned));
        let diagnostic = monitor.diagnostics();
        assert_eq!((diagnostic.join_attempts, diagnostic.join_conflicts), (0, 0));
        assert_eq!(diagnostic.safe_seam_candidates, 0);
    }

    #[test]
    fn mobile_timestamp_join_sends_a_provisional_speaker_draft_before_committed_words() {
        use crate::live_speakers::{TestSpeakerEvent, TestSpeakerObserver};
        const RATE: usize = 100;
        let format = InputFormat { sample_rate: RATE as u32, channels: 1 };
        let source: Vec<i16> = (0..1_200).map(|frame| (1000 + frame) as i16).collect();
        let bytes: Vec<u8> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let monitor = LiveMonitor::new(None);
        monitor.set_join_mode(crate::settings::LiveJoinMode::MobileTimestamp);
        let observer = TestSpeakerObserver::new(64);
        let mut committed = Vec::new();
        recognize_windows(
            bytes.as_slice(),
            format,
            OwnedWindows::new(format).unwrap(),
            &monitor,
            &Cancellation::default(),
            observer.feed(),
            false,
            |pcm, _| {
                let first = u64::from((pcm[0] - 1000) as u16);
                let words = if first == 0 {
                    vec![
                        TimedWord { start_frame: 300, end_frame: Some(320), text: " alpha".into() },
                        TimedWord { start_frame: 480, end_frame: Some(520), text: " boundary".into() },
                    ]
                } else {
                    vec![
                        TimedWord { start_frame: 80, end_frame: Some(95), text: " other".into() },
                        TimedWord { start_frame: 90, end_frame: Some(110), text: " leaked".into() },
                        TimedWord { start_frame: 300, end_frame: Some(320), text: " later".into() },
                        TimedWord { start_frame: 600, end_frame: Some(620), text: " final".into() },
                    ]
                };
                Ok(Some(words))
            },
            |segment| {
                committed.push(segment);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(committed.len(), 2);
        let events = observer.events();
        assert_eq!(
            events,
            vec![
                TestSpeakerEvent::Draft {
                    texts: vec!["alpha".into(), "boundary".into()],
                },
                TestSpeakerEvent::Words {
                    boundary: 500,
                    texts: vec!["alpha".into(), "boundary".into()],
                },
                TestSpeakerEvent::Words {
                    boundary: 1_200,
                    texts: vec!["later".into(), "final".into()],
                },
            ],
            "Mobile-style ownership must show a provisional speaker draft before its committed words"
        );
    }

    #[test]
    fn a_late_disagreement_keeps_an_independently_safe_timed_prefix() {
        use capture_store::{PcmFormat, Record, Store};

        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let format = InputFormat { sample_rate: 100, channels: 1 };
        let mut recorder = store.start("safe-prefix", PcmFormat { sample_rate: 100, channels: 1 }).unwrap();
        let source: Vec<i16> = (0..1500).map(|frame| {
            if (300..400).contains(&frame) { 0 } else { 1000 + frame }
        }).collect();
        for block in source.chunks(37) {
            recorder.append_pcm(block).unwrap();
        }
        let bytes: Vec<_> = source.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let selection = EngineSelection {
            executable: root.path().join("unused-engine"),
            model: root.path().join("synthetic-model"),
            language: None,
            resources: Default::default(),
        };
        std::fs::write(&selection.model, b"synthetic model identity").unwrap();
        let mut live = OwnedLive::new(selection.clone(), SpeakerFeed::default());
        *live.monitor.0.timed_inputs.lock().unwrap() =
            Some(SpeechInputs::read(vec![selection.model.clone()]).unwrap());
        live.captured(source.len() as u64);

        let words = [
            (60, 80, "alpha"),
            (250, 280, " before"),
            (440, 460, " after"),
            (1345, 1365, " bridge"),
            (1480, 1495, " last"),
        ];
        let decode = |pcm: &[i16], disagree: bool| -> Vec<TimedWord> {
            let first = u32::try_from(pcm[0] - 1000).unwrap();
            let end = first + pcm.len() as u32;
            assert_eq!(pcm, &source[first as usize..end as usize]);
            words.iter().filter(|(at, until, _)| first <= *at && *until <= end).map(|&(at, until, word)| {
                TimedWord {
                    start_frame: at - first,
                    end_frame: Some(until - first),
                    text: if disagree && at == 1345 { " different".into() } else { word.into() },
                }
            }).collect()
        };
        let mut calls = Vec::new();
        let monitor = live.monitor.clone();
        let result = recognize_windows(
            bytes.as_slice(), format, OwnedWindows::new(format).unwrap(), &monitor,
            &Cancellation::default(), SpeakerFeed::default(), false,
            |pcm, _| {
                calls.push(pcm.len());
                Ok(Some(decode(pcm, calls.len() == 3)))
            },
            |segment| {
                assert!(live.commit(segment, &mut |segment| {
                    recorder.commit_segment(segment.start_frame, segment.end_frame, &segment.text)?;
                    Ok(())
                }));
                Ok(())
            },
        );
        assert!(result.unwrap(), "a disputed live join recovers instead of failing the take");
        assert_eq!(calls, [425, 1200, 275]);
        let context = monitor.speech_context(true);
        assert!(context.had_live_result);
        assert!(
            !context.unsafe_join,
            "a local join conflict must not become a sticky take-wide veto"
        );
        assert_eq!(context.join_diagnostics.join_conflicts, 1);
        assert_eq!(monitor.state().committed_frames, 1325);
        assert_eq!(monitor.state().skipped_frames, 175);
        drop(live);
        recorder.finish().unwrap();
        let mut recovered = store.recover("safe-prefix").unwrap();
        let mut saved = Vec::new();
        recovered.visit(|record| {
            if let Record::Pcm(pcm) = record { saved.extend_from_slice(pcm); }
            Ok(())
        }).unwrap();
        assert_eq!(saved, bytes, "the original PCM includes the final word and capture tail");

        let reference = decode(&source, false);
        let coverage = super::super::StoppedLiveCoverage::from_stop(
            root.path(), "safe-prefix", &selection, &monitor, recovered.summary(),
        ).expect("the later disputed join must not invalidate an independently verified earlier boundary");
        assert!(coverage.is_timed_prefix());
        let retained = coverage.verified_live(&mut recovered).unwrap().unwrap();
        assert_eq!(retained.text, "alpha before after");
        assert!(retained.tail.is_empty());
        let mut submitted = 0;
        let tail = retained
            .decode_repair_streaming(
                &mut recovered,
                format.sample_rate,
                &Cancellation::default(),
                |pcm, window| {
                    assert_eq!(pcm, &source[1125..]);
                    assert_eq!((window.first_frame, window.owned_start, window.owned_end, window.input_frames), (0, 0, 175, 375));
                    submitted = pcm.len();
                    let suffix = words.iter().filter(|(at, _, _)| *at >= 1325).map(|&(at, until, word)| TimedWord {
                        start_frame: at - 1125,
                        end_frame: Some(until - 1125),
                        text: word.into(),
                    }).collect::<Vec<_>>();
                    let with_source_clock = super::super::final_stream::offset_words(
                        suffix.iter().map(|word| TimedWord {
                            start_frame: word.start_frame, end_frame: word.end_frame, text: word.text.clone(),
                        }).collect(), "bridge last", 1125..1500, 100, true,
                    ).unwrap();
                    assert_eq!(with_source_clock, reference[3..]);
                    Ok(Some(suffix))
                },
                |_| {},
            )
            .unwrap();
        assert!(
            retained
                .decode_repair_streaming(
                    &mut recovered,
                    format.sample_rate,
                    &Cancellation::default(),
                    |_, _| Ok(None),
                    |_| {},
                )
                .is_err()
        );
        let result = format!("{} {}", retained.text, tail.trim());
        assert_eq!(result, "alpha before after bridge last");
        assert_eq!(submitted, 375);
        eprintln!("synthetic final decoder input: {} frames before, {submitted} after; result: {result}", source.len());
    }
}

// The deterministic single-decode witness lives under tests/ so it reads as a product test, but
// it drives the private owned-window scheduler. Cargo.toml declares that file with `test = false`
// and this module includes it as a unit test instead of building a second integration-test crate.
#[cfg(test)]
#[path = "../../tests/live_label_single_pass.rs"]
mod live_label_single_pass;

#[cfg(test)]
#[path = "../../tests/fixtures/disputed_live_join.rs"]
mod disputed_live_join;
