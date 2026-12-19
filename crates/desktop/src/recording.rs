//! Desktop capture and recovery. `root` is the existing private directory for the capture store. Run device setup, Stop, journal discovery, transcript replay and export off the GUI thread.

#[path = "capture_consent.rs"]
pub mod capture_consent;
#[path = "tracks.rs"]
pub mod tracks;
#[path = "transient.rs"]
pub mod transient;

use crate::{
    live::{Live, LiveMonitor, OwnedLive},
    transcription::EngineSelection,
};
use capture_store::{PcmFormat, Record, Recorder, State, Store, Summary, Tail};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant, SystemTime},
};
pub use utterlane_audio_input::{CaptureSource, InputFormat, InputStatus};
use utterlane_audio_input::{InputError, InputSession, start_source_timed};

/// Keep live inputs open briefly after an ordinary Stop so the last word can finish.
pub const STOP_TAIL: Duration = Duration::from_millis(500);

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
            && !text.trim().is_empty()
        {
            visitor(start_frame, end_frame, text)?;
        }
        Ok(())
    })
}

#[cfg(feature = "workspace-ui")]
pub fn visit_recovery_segments(
    root: &Path,
    id: &str,
    visitor: impl FnMut(u64, u64, &str) -> io::Result<()>,
) -> io::Result<()> {
    Store::open(root)?.visit_committed_text(id, visitor)
}

/// Destination type for audio exports. A missing suffix preserves the original WAV-only CLI behavior.
pub fn wav_destination(destination: &Path) -> bool {
    destination.extension().is_none_or(|ext| ext.eq_ignore_ascii_case("wav"))
}

pub fn export_audio(root: &Path, id: &str, destination: &Path) -> io::Result<()> {
    export_audio_checked(root, id, destination, |_| Ok(()))
}

/// Confirm the source described to the caller against the same recovery reader used to write the export. On a changed verified prefix, return that snapshot for review without publishing a destination.
pub fn export_recovery_audio(root: &Path, take: &mut Take, destination: &Path) -> io::Result<()> {
    let id = take.id.clone();
    export_audio_checked(root, &id, destination, |summary| {
        if take.summary != Some(summary) {
            *take = Take::from_summary(id.clone(), summary);
            return Err(io::Error::new(io::ErrorKind::InvalidData, "The confirmed audio changed. Review the current take before saving again."));
        }
        Ok(())
    })
}

fn export_audio_checked(
    root: &Path,
    id: &str,
    destination: &Path,
    verify: impl FnOnce(Summary) -> io::Result<()>,
) -> io::Result<()> {
    if wav_destination(destination) {
        return export_wav_checked(root, id, destination, verify);
    }
    if !destination.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("m4a")) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Save as WAV or M4A/AAC. 3GP is import-only."));
    }
    let mut capture = Store::open(root)?.recover(id)?;
    let summary = capture.summary();
    verify(summary)?;
    if summary.frames == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "No recoverable audio frames to export."));
    }
    publish_new(destination, |out| {
        local_asr::media::encode_m4a(out, summary.format.sample_rate, summary.format.channels, |sink| {
            use std::io::Write;
            capture.visit(|record| match record {
                Record::Pcm(bytes) => sink.write_all(bytes),
                Record::Segment { .. } => Ok(()),
            })
        })
    })
}

/// Export only verified frames. Publish once in the destination directory after a successful write and file sync; never overwrite another file, including one created by a racing export.
pub fn export_wav(root: &Path, id: &str, destination: &Path) -> io::Result<()> {
    export_wav_checked(root, id, destination, |_| Ok(()))
}

fn export_wav_checked(
    root: &Path,
    id: &str,
    destination: &Path,
    verify: impl FnOnce(Summary) -> io::Result<()>,
) -> io::Result<()> {
    if !wav_destination(destination) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Use a .wav destination for WAV audio."));
    }
    match fs::symlink_metadata(destination) {
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    publish_new(destination, |out| write_wav_checked(root, id, out, verify))
}

/// Stream the verified nonempty journal prefix to a caller-owned output at its current position, using the same eligibility checks as export.
pub fn write_wav(root: &Path, id: &str, out: &mut fs::File) -> io::Result<()> {
    write_wav_checked(root, id, out, |_| Ok(()))
}

fn write_wav_checked(
    root: &Path,
    id: &str,
    out: &mut fs::File,
    verify: impl FnOnce(Summary) -> io::Result<()>,
) -> io::Result<()> {
    let mut capture = Store::open(root)?.recover(id)?;
    let summary = capture.summary();
    verify(summary)?;
    if summary.frames == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no recoverable audio frames to export",
        ));
    }
    capture.write_wav(out)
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
    tracks::release::discard_member(root, id)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordingWarning {
    NoWords,
    LowVolume,
}

impl RecordingWarning {
    pub fn message(self) -> &'static str {
        match self {
            Self::NoWords => {
                "Audio is coming in, but no new words have been recognized yet."
            }
            Self::LowVolume => {
                "Microphone or captured audio volume is low or silent, please increase volume or get closer to improve transcription quality."
            }
        }
    }
}

/// Both durations use the same take-relative clock. Input levels are the chronological 25 ms RMS observations from `InputSession::levels`.
pub fn recording_warning(
    elapsed: Duration,
    last_word: Option<Duration>,
    levels: &[u8],
    wordless_decode: bool,
) -> Option<RecordingWarning> {
    if elapsed.saturating_sub(last_word.unwrap_or_default()) < Duration::from_secs(30) {
        return None;
    }
    // Require a full second of measured quiet. Missing samples and short pauses within speech are not evidence of silence.
    let recent = &levels[levels.len().saturating_sub(40)..];
    if recent.iter().all(|&level| level <= 33) {
        return (recent.len() == 40).then_some(RecordingWarning::LowVolume);
    }
    // Audio may still be accumulating before the first inference. Report missing words only after the engine has actually returned an empty result.
    wordless_decode.then_some(RecordingWarning::NoWords)
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordingAwareness {
    /// Up to 64 actual RMS levels, oldest first, in 0..=100 (-60..0 dBFS). Empty means no fresh observation.
    pub levels: Vec<u8>,
    pub sequence: u64,
    pub warning: Option<RecordingWarning>,
}

#[derive(Default)]
struct WordClock {
    started: OnceLock<Instant>,
    // Zero means no words yet. Keep time only; no transcript, audio or device identity is shared with the HUD through this channel.
    last_nanos_plus_one: AtomicU64,
}

impl WordClock {
    fn start(&self) -> Instant {
        *self.started.get_or_init(Instant::now)
    }

    fn received(&self) {
        let nanos = u64::try_from(self.start().elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.last_nanos_plus_one
            .store(nanos.saturating_add(1), Ordering::Relaxed);
    }

    fn last_word(&self) -> Option<Duration> {
        self.last_nanos_plus_one
            .load(Ordering::Relaxed)
            .checked_sub(1)
            .map(Duration::from_nanos)
    }
}

#[derive(Default)]
struct HourlyReminder {
    last_hour: u64,
}

impl HourlyReminder {
    fn poll(&mut self, elapsed: Duration, enabled: bool) -> Option<u64> {
        let completed = elapsed.as_secs() / 3600;
        if completed <= self.last_hour {
            return None;
        }
        self.last_hour = completed;
        enabled.then_some(completed)
    }
}

struct CaptureArchive {
    root: PathBuf,
    job: String,
    ordinal: u16,
    result: std::sync::mpsc::Sender<io::Result<crate::retention::compressed::EncodedTrack>>,
    cancel: local_asr::Cancellation,
}

/// Writable end of one take. The first real PCM block supplies its format. There is no synthetic rate, silence, extra queue, or finish-on-drop.
pub struct PcmSink {
    archive: Option<CaptureArchive>,
    store: Store,
    // Standalone writers check group reservations under the namespace lock when creating their first journal. An owning track group has already reserved its exact IDs.
    standalone_root: Option<PathBuf>,
    id: String,
    active: Option<(PcmFormat, Recorder)>,
    frames: u64,
    segments: u64,
    failed: bool,
    live: Option<Live>,
    owned_live: Option<OwnedLive>,
    speakers: Option<crate::live_speakers::CaptureSpeakers>,
    /// Switched-away sessions whose audio is bounded at their cutoff but whose
    /// workers stay alive for late ASR words until this take finishes.
    draining_speakers: Vec<crate::live_speakers::CaptureSpeakers>,
    speaker_feed: crate::live_speakers::SpeakerFeed,
    live_text: Option<Sender<String>>,
    words: Arc<WordClock>,
}

impl PcmSink {
    pub fn new(root: &Path, id: &str) -> io::Result<Self> {
        Ok(Self {
            archive: None,
            store: Store::open(root)?,
            standalone_root: Some(root.canonicalize()?),
            id: id.to_owned(),
            active: None,
            frames: 0,
            segments: 0,
            failed: false,
            live: None,
            owned_live: None,
            speakers: None,
            draining_speakers: Vec::new(),
            speaker_feed: crate::live_speakers::SpeakerFeed::default(),
            live_text: None,
            words: Arc::new(WordClock::default()),
        })
    }

    pub fn new_with_live(root: &Path, id: &str, selection: EngineSelection) -> io::Result<Self> {
        let mut sink = Self::new(root, id)?;
        if OwnedLive::can_try(&selection) {
            let feed = sink.speaker_feed.clone();
            sink.owned_live = Some(OwnedLive::new(selection, feed));
        } else {
            sink.live = Some(Live::start_recording(selection));
        }
        Ok(sink)
    }

    /// Set the preference before the capture starts. Only a compatible timed reader uses it.
    pub fn with_pre_normalized_live_audio(mut self, enabled: bool) -> Self {
        if let Some(live) = &mut self.owned_live {
            live.pre_normalize_audio = enabled;
        }
        self
    }

    /// Snapshot the timed window ownership choice before capture starts. Active takes keep it.
    pub fn with_live_join_mode(mut self, mode: crate::settings::LiveJoinMode) -> Self {
        if let Some(live) = &mut self.owned_live {
            live.join_mode = mode;
            live.monitor.set_join_mode(mode);
        }
        self
    }

    fn with_selection(
        root: &Path,
        id: &str,
        selection: Option<EngineSelection>,
    ) -> io::Result<Self> {
        match selection {
            Some(selection) => Self::new_with_live(root, id, selection),
            None => Self::new(root, id),
        }
    }

    pub fn live_monitor(&self) -> Option<LiveMonitor> {
        self.live.as_ref().map(|live| live.monitor.clone())
            .or_else(|| self.owned_live.as_ref().map(|live| live.monitor.clone()))
    }

    /// Follow the primary input independently of recognition; timed words are optional display evidence.
    /// Calling this while capture is already active starts a new bounded session at the current audio clock.
    pub fn attach_live_speakers(&mut self, speakers: crate::live_speakers::CaptureSpeakers) {
        if self.speakers.is_some() {
            let _ = self.end_live_speakers_at_current();
        }
        self.speaker_feed.add(speakers.word_output());
        if let Some((format, recorder)) = &mut self.active {
            let input = InputFormat {
                sample_rate: format.sample_rate,
                channels: format.channels,
            };
            speakers.follow(recorder.follow_pcm_from_current(), input);
        }
        self.speakers = Some(speakers);
    }

    /// Attach a live speaker session at the exact current committed boundary.
    /// Origin, word clock and follower start are sampled under one sink lock so
    /// audio cannot advance between them. Returns the take-clock origin in ms.
    pub(crate) fn attach_live_speakers_at_current(
        &mut self,
        mut speakers: crate::live_speakers::CaptureSpeakers,
        result: &mut crate::live_speakers::LiveSpeakerResult,
    ) -> u64 {
        if self.speakers.is_some() {
            let _ = self.end_live_speakers_at_current();
        }
        let origin_ms = self.live_position_ms();
        speakers.set_origin(origin_ms);
        result.set_origin(origin_ms);
        result.bind_transcript(self.speaker_feed.transcript_clock());
        self.speaker_feed.add(speakers.word_output());
        if let Some((format, recorder)) = &mut self.active {
            let input = InputFormat {
                sample_rate: format.sample_rate,
                channels: format.channels,
            };
            speakers.follow(recorder.follow_pcm_from_current(), input);
        }
        self.speakers = Some(speakers);
        origin_ms
    }

    /// Current committed audio-clock position in milliseconds for the primary take.
    pub fn live_position_ms(&self) -> u64 {
        let Some((format, _)) = &self.active else {
            return 0;
        };
        let rate = u64::from(format.sample_rate);
        if rate == 0 {
            0
        } else {
            self.frames.saturating_mul(1000) / rate
        }
    }

    /// Stop the active speaker session at the current switch boundary and return
    /// that exact take-clock cutoff. Audio and word clocks use the same locked frame count.
    pub(crate) fn end_live_speakers_at_current(&mut self) -> u64 {
        let cutoff_ms = self.live_position_ms();
        let Some(speakers) = self.speakers.take() else {
            return cutoff_ms;
        };
        let end_byte = self.active.as_ref().map_or(0, |(format, _)| {
            self.frames * u64::from(format.channels) * 2
        });
        speakers.stop_at(end_byte, cutoff_ms);
        self.draining_speakers.push(speakers);
        cutoff_ms
    }

    /// Apply already-computed live results on the sole journal writer. This may synchronize a segment to disk; it never waits for inference. Normal audio callbacks drive this automatically via the storage consumer.
    pub fn poll_live(&mut self) {
        if let Some(mut live) = self.live.take() {
            live.drain(|s| self.commit_segment(s.start_frame, s.end_frame, &s.text));
            self.live = Some(live);
        }
        if let Some(mut live) = self.owned_live.take() {
            if let Some(fallback) = live.drain(|s| self.commit_segment(s.start_frame, s.end_frame, &s.text)) {
                self.live = Some(live.into_untimed(fallback));
            } else {
                self.owned_live = Some(live);
            }
        }
    }

    /// Used directly by the bounded audio-input consumer worker. `Ok` means every sample in this block has been committed. An error terminates this sink; a later block cannot bridge missing audio.
    pub fn accept(&mut self, format: InputFormat, samples: &[i16]) -> io::Result<()> {
        self.ensure_healthy()?;
        let result = self.write_pcm(format, samples);
        if result.is_err() {
            self.failed = true;
        } else if self.live.is_some() || self.owned_live.is_some() {
            // After a downgrade, the next callback feeds the untimed scheduler. Earlier audio stays in the journal.
            let was_untimed = self.live.is_some();
            self.poll_live();
            if was_untimed && let Some(live) = &mut self.live {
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
        let first = self.active.is_none();
        let (original, recorder) = match &mut self.active {
            Some(active) => active,
            None => {
                let _reservation = self
                    .standalone_root
                    .as_deref()
                    .map(|root| tracks::guard_standalone(root, &self.id))
                    .transpose()?;
                self.active
                    .insert((format, self.store.start(&self.id, format)?))
            }
        };
        if *original != format {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "microphone format changed during this take",
            ));
        }
        self.frames = recorder.append_pcm(samples)?;
        if first && let Some(speakers) = &self.speakers {
            speakers.follow(recorder.follow_pcm(), InputFormat { sample_rate: format.sample_rate, channels: format.channels });
        }
        if let Some(live) = &mut self.owned_live {
            live.captured(self.frames);
            if live.needs_reader() {
                live.attach(InputFormat { sample_rate: format.sample_rate, channels: format.channels }, recorder.follow_pcm());
            }
        }
        if let Some(archive) = self.archive.take() {
            let reader = recorder.follow_pcm();
            // After this first acknowledged block the storage worker only advances a watermark. Encoder startup, pipe writes and final validation belong to the archive worker.
            let _ = std::thread::Builder::new().name("history-aac".into()).spawn(move || {
                let result = crate::retention::compressed::encode(
                    &archive.root, archive.job, archive.ordinal, format, reader, &archive.cancel,
                );
                let _ = archive.result.send(result);
            });
        }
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
        if text.chars().any(char::is_alphanumeric) {
            self.words.received();
        }
        // Only publish durable commits. A closed preview must never make capture or recovery fail.
        if let Some(preview) = &self.live_text && !text.trim().is_empty() {
            let _ = preview.send(text.to_owned());
        }
        Ok(())
    }

    /// Called only after native input successfully stopped and drained. Does not rescan a long recording merely to report this writer's known committed counts.
    #[cfg(feature = "controller-test-fixtures")]
    pub fn fixture_attach_live_speakers_at_current(
        &mut self,
        speakers: crate::live_speakers::CaptureSpeakers,
        result: &mut crate::live_speakers::LiveSpeakerResult,
    ) -> u64 {
        self.attach_live_speakers_at_current(speakers, result)
    }

    #[cfg(feature = "controller-test-fixtures")]
    pub fn fixture_end_live_speakers_at_current(&mut self) -> u64 {
        self.end_live_speakers_at_current()
    }

    #[cfg(feature = "controller-test-fixtures")]
    pub fn fixture_with_owned_live(mut self, selection: EngineSelection) -> Self {
        let feed = self.speaker_feed.clone();
        self.owned_live = Some(OwnedLive::new(selection, feed));
        self
    }

    #[cfg(feature = "controller-test-fixtures")]
    pub fn fixture_live_join_modes(
        &self,
    ) -> Option<(crate::settings::LiveJoinMode, crate::settings::LiveJoinMode)> {
        self.owned_live
            .as_ref()
            .map(|live| (live.join_mode, live.monitor.join_mode()))
    }

    #[cfg(feature = "controller-test-fixtures")]
    pub fn fixture_words(&self, boundary: u64, words: Vec<(u64, u64, String)>) {
        self.speaker_feed.words(
            words
                .into_iter()
                .map(|(start_ms, end_ms, text)| crate::live_speakers::SpeakerWord {
                    start_ms,
                    end_ms,
                    text,
                    journal_boundary: boundary,
                })
                .collect(),
            boundary,
        );
    }

    pub fn finish(mut self) -> io::Result<Take> {
        self.end_pcm_followers();
        if let Some(live) = self.owned_live.take() {
            live.finish(|s| self.commit_segment(s.start_frame, s.end_frame, &s.text));
        }
        self.poll_live();
        // Keep useful in-flight resident work when it can extend the prefix, even if an audible tail still needs decoding. Native input was already released.
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.live.as_ref().is_some_and(Live::can_drain_live_prefix) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            self.poll_live();
        }
        drop(self.live.take());
        self.ensure_healthy()?;
        let (format, recorder) = self
            .active
            .ok_or_else(|| io::Error::other("capture stopped before the first block"))?;
        recorder.finish()?;
        if let Some(speakers) = self.speakers.take() {
            speakers.finish();
        }
        for speakers in self.draining_speakers.drain(..) {
            speakers.finish();
        }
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

    fn end_pcm_followers(&mut self) {
        if let Some(live) = &self.owned_live {
            live.input_closed();
        } else if let Some(live) = &self.live {
            live.monitor.input_closed();
        }
        if let Some((_, recorder)) = &mut self.active {
            recorder.end_pcm_followers();
        }
    }
}

/// Native controller. `start` can return before the first sample; report recording only when `status()` is `Ready`. Dropping the controller drains native input without writing an explicit Stop marker.
#[must_use = "dropping the handle ends microphone capture"]
pub struct RunningTake {
    input: InputSession,
    sink: Arc<Mutex<PcmSink>>,
    live: Option<LiveMonitor>,
    words: Arc<WordClock>,
    wall_start: SystemTime,
    reminder: HourlyReminder,
}

fn worker_failed() -> io::Error {
    io::Error::other("capture storage worker panicked; inspect retained audio")
}

impl RunningTake {
    pub fn start(root: &Path, id: &str, mic: Option<&str>) -> io::Result<Self> {
        Self::start_source(root, id, CaptureSource::Input(mic.map(str::to_owned)), None)
    }

    /// Explicit opt-in for dictation or a meeting. Missing/incompatible models disable captions only, and do not gate microphone startup.
    pub fn start_with_live(
        root: &Path,
        id: &str,
        mic: Option<&str>,
        selection: EngineSelection,
    ) -> io::Result<Self> {
        Self::start_source(
            root,
            id,
            CaptureSource::Input(mic.map(str::to_owned)),
            Some(selection),
        )
    }

    pub fn live_monitor(&self) -> Option<LiveMonitor> {
        self.live.clone()
    }

    /// Capture one explicit input or playback endpoint, with optional independent live recognition.
    pub fn start_source(
        root: &Path,
        id: &str,
        source: CaptureSource,
        selection: Option<EngineSelection>,
    ) -> io::Result<Self> {
        Self::start_observed(
            PcmSink::with_selection(root, id, selection)?,
            source,
            |_, _, _, _| {},
            |_, _| {},
        )
    }

    fn start_observed(
        sink: PcmSink,
        source: CaptureSource,
        mut block: impl FnMut(InputFormat, u64, Instant, Option<&str>) + Send + 'static,
        ended: impl FnOnce(u64, Option<&InputError>) + Send + 'static,
    ) -> io::Result<Self> {
        let live = sink.live_monitor();
        let closing_live = live.clone();
        let words = sink.words.clone();
        let sink = Arc::new(Mutex::new(sink));
        let writer = Arc::clone(&sink);
        let input = start_source_timed(
            source,
            move |format, samples, captured, endpoint| {
                writer
                    .lock()
                    .map_err(|_| worker_failed().to_string())?
                    .accept(format, samples)
                    .map_err(|e| e.to_string())?;
                block(
                    format,
                    (samples.len() / usize::from(format.channels)) as u64,
                    captured,
                    endpoint,
                );
                Ok(())
            },
            move |frames, error| {
                // Native delivery and queued PCM writes have ended, including the requested Stop tail.
                if let Some(monitor) = &closing_live {
                    monitor.input_closed();
                }
                ended(frames, error);
            },
        )
        .map_err(io::Error::other)?;
        // A slow device open or permission prompt is not part of a live take.
        words.start();
        Ok(Self {
            input,
            sink,
            live,
            words,
            wall_start: SystemTime::now(),
            reminder: HourlyReminder::default(),
        })
    }

    /// Nonblocking; `Ready` is reported by audio-input after the consumer has returned success.
    pub fn status(&self) -> InputStatus {
        self.input.status()
    }

    pub(super) fn status_and_failure_time(&self) -> (InputStatus, Option<Instant>) {
        self.input.status_and_failure_time()
    }
    pub fn accepted_frames(&self) -> u64 {
        self.input.accepted_frames()
    }

    /// Current live-take evidence; reading this never locks the journal writer or copies a transcript.
    pub fn awareness(&self) -> RecordingAwareness {
        if matches!(self.status(), InputStatus::Failed(_)) {
            return RecordingAwareness::default();
        }
        let (sequence, levels) = self.input.meter_snapshot();
        let warning = recording_warning(
            self.words.start().elapsed(),
            self.words.last_word(),
            &levels,
            self.live.as_ref().is_some_and(LiveMonitor::has_wordless_decode),
        );
        RecordingAwareness { levels, sequence, warning }
    }

    /// Poll even while hidden or disabled. Stop consumes the take and its timer. Missed hours yield a single current hour, without transcript content.
    pub fn take_hourly_reminder(&mut self, enabled: bool) -> Option<u64> {
        if self.status() != InputStatus::Ready {
            return None;
        }
        // Instant may exclude system suspend on some hosts. Wall elapsed includes it; a backward clock correction cannot repeat a notification.
        let elapsed = self
            .wall_start
            .elapsed()
            .unwrap_or_default()
            .max(self.words.start().elapsed());
        self.reminder.poll(elapsed, enabled)
    }

    /// May wait for the current storage write; call on a recognition/storage worker, not a device or GUI callback.
    pub fn commit_segment(&self, start_frame: u64, end_frame: u64, text: &str) -> io::Result<()> {
        self.sink
            .lock()
            .map_err(|_| worker_failed())?
            .commit_segment(start_frame, end_frame, text)
    }

    pub(crate) fn attach_live_speakers_at_current(
        &self,
        speakers: crate::live_speakers::CaptureSpeakers,
        result: &mut crate::live_speakers::LiveSpeakerResult,
    ) -> io::Result<u64> {
        Ok(self
            .sink
            .lock()
            .map_err(|_| worker_failed())?
            .attach_live_speakers_at_current(speakers, result))
    }

    pub(crate) fn end_live_speakers_at_current(&self) -> io::Result<u64> {
        Ok(self
            .sink
            .lock()
            .map_err(|_| worker_failed())?
            .end_live_speakers_at_current())
    }

    pub(crate) fn live_position_ms(&self) -> io::Result<u64> {
        Ok(self
            .sink
            .lock()
            .map_err(|_| worker_failed())?
            .live_position_ms())
    }

    pub(crate) fn bind_live_speaker_transcript(
        &self,
        result: &mut crate::live_speakers::LiveSpeakerResult,
    ) {
        if let Ok(sink) = self.sink.lock() {
            result.bind_transcript(sink.speaker_feed.transcript_clock());
        }
    }

    pub fn stop(self) -> io::Result<Take> {
        self.stop_sink()?.finish()
    }

    pub(super) fn stop_sink(self) -> io::Result<PcmSink> {
        // On source loss/overrun/storage failure, leave the valid prefix interrupted. Never mask a device error by sealing a partially drained session as complete.
        self.input.stop().map_err(io::Error::other)?;
        let sink = Arc::try_unwrap(self.sink)
            .map_err(|_| io::Error::other("capture worker is still attached"))?;
        let mut sink = sink.into_inner().map_err(|_| worker_failed())?;
        sink.end_pcm_followers();
        Ok(sink)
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

#[cfg(test)]
mod awareness_tests {
    use super::*;

    #[test]
    fn audible_input_without_words_is_not_reported_as_microphone_silence() {
        let warning = recording_warning(Duration::from_secs(30), None, &[80; 40], true).unwrap();
        assert!(!warning.message().contains("No sound detected"));
    }

    #[test]
    fn a_long_first_audio_window_should_not_be_mistaken_for_a_wordless_decode() {
        assert_eq!(
            recording_warning(Duration::from_secs(30), None, &[80; 40], false),
            None,
        );
    }

    #[test]
    fn only_new_words_reset_the_deadline_and_only_measured_quiet_triggers_low_volume() {
        let secs = Duration::from_secs;
        let warning = |time, last, levels: &[u8]| recording_warning(time, last, levels, true);
        for levels in [[0; 40], [80; 40]] {
            assert_eq!(warning(secs(29), None, &levels), None);
            assert_eq!(warning(secs(59), Some(secs(30)), &levels), None);
        }
        assert_eq!(warning(secs(30), None, &[15; 40]), Some(RecordingWarning::LowVolume));
        assert_eq!(warning(secs(30), None, &[15; 39]), None);
        assert_eq!(warning(secs(30), None, &[80; 4]), Some(RecordingWarning::NoWords));
        assert_eq!(warning(secs(60), Some(secs(30)), &[]), None);
        assert_eq!(warning(secs(60), Some(secs(30)), &[80; 40]), Some(RecordingWarning::NoWords));
        let mut short_pause = [0; 40];
        short_pause[10] = 80;
        assert_eq!(recording_warning(secs(60), None, &short_pause, false), None);
    }

    #[test]
    fn take_updates_word_time_only_for_a_successful_segment_with_words() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = PcmSink::new(dir.path(), "awareness").unwrap();
        sink.accept(
            InputFormat {
                sample_rate: 16_000,
                channels: 1,
            },
            &[10; 32],
        )
        .unwrap();
        sink.commit_segment(0, 8, "…").unwrap();
        assert_eq!(sink.words.last_word(), None);
        assert!(sink.commit_segment(8, 50, "invalid").is_err());
        assert_eq!(sink.words.last_word(), None);
        sink.commit_segment(8, 16, "発話").unwrap();
        assert!(sink.words.last_word().is_some());
    }

    #[test]
    fn preview_observes_only_successfully_committed_segments_and_cannot_break_capture() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = PcmSink::new(dir.path(), "home-preview").unwrap();
        let (sender, segments) = std::sync::mpsc::channel();
        sink.live_text = Some(sender);
        sink.accept(InputFormat { sample_rate: 16_000, channels: 1 }, &[10; 32]).unwrap();
        sink.commit_segment(0, 8, "First").unwrap();
        assert!(sink.commit_segment(8, 40, "Outside the audio").is_err());
        sink.commit_segment(8, 16, "Second").unwrap();
        assert_eq!(segments.try_iter().collect::<Vec<_>>(), ["First", "Second"]);
        drop(segments);
        sink.commit_segment(16, 24, "Still saving").unwrap();
        assert_eq!(sink.finish().unwrap().summary.unwrap().segments, 3);
    }

    #[test]
    fn hourly_reminders_coalesce_across_suspension_and_reset_for_the_next_take() {
        let mut reminder = HourlyReminder::default();
        let secs = Duration::from_secs;
        assert_eq!(reminder.poll(secs(3599), true), None);
        assert_eq!(reminder.poll(secs(3600), true), Some(1));
        assert_eq!(reminder.poll(secs(3601), true), None);
        assert_eq!(reminder.poll(secs(4 * 3600 + 42), true), Some(4));
        assert_eq!(reminder.poll(secs(4 * 3600 + 43), true), None);
        assert_eq!(reminder.poll(secs(5 * 3600), false), None);
        assert_eq!(reminder.poll(secs(5 * 3600 + 1), true), None);
        assert_eq!(HourlyReminder::default().poll(secs(2), true), None);
    }
}

#[cfg(test)]
mod speaker_lifecycle_tests {
    use super::*;
    use crate::live_speakers::{
        CaptureSpeakers, LiveSpeakerResult, SpeakerWord,
        backend::{Backend, Capabilities, Delivery, Factory},
    };
    use std::sync::Arc;

    struct VoiceBackend {
        frames: usize,
        flushed: usize,
    }

    struct VoiceFactory;

    impl Factory for VoiceFactory {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                delivery: Delivery::Streaming,
                live_lag_frames: 159,
                final_lag_frames: 159,
            }
        }

        fn start(
            &self,
            _: &Path,
            _: local_asr::Cancellation,
        ) -> io::Result<Box<dyn Backend + Send>> {
            Ok(Box::new(VoiceBackend { frames: 0, flushed: 0 }))
        }
    }

    impl Backend for VoiceBackend {
        fn push(&mut self, pcm: &[i16]) -> io::Result<()> {
            self.frames += pcm.len();
            Ok(())
        }

        fn poll(&mut self) -> Vec<crate::live_speakers::backend::Observation> {
            let end = self.frames / 160;
            (std::mem::replace(&mut self.flushed, end)..end)
                .map(|_| {
                    let mut row = [0.0; local_asr::speaker_stream::SPEAKER_CHANNELS];
                    row[0] = 0.95;
                    row
                })
                .collect()
        }

        fn finish(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn cancel(&mut self) {}
    }

    fn await_caption(result: &LiveSpeakerResult, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if result
                .caption()
                .is_some_and(|caption| caption.text.contains(needle))
            {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {needle:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn word(start_ms: u64, end_ms: u64, text: &str) -> SpeakerWord {
        SpeakerWord {
            start_ms,
            end_ms,
            text: text.into(),
            journal_boundary: 0,
        }
    }

    struct DeferredVoiceBackend {
        frames: usize,
        released: bool,
    }

    struct DeferredVoiceFactory;

    impl Factory for DeferredVoiceFactory {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                delivery: Delivery::Streaming,
                live_lag_frames: u64::MAX,
                final_lag_frames: 0,
            }
        }

        fn start(
            &self,
            _: &Path,
            _: local_asr::Cancellation,
        ) -> io::Result<Box<dyn Backend + Send>> {
            Ok(Box::new(DeferredVoiceBackend {
                frames: 0,
                released: false,
            }))
        }
    }

    impl Backend for DeferredVoiceBackend {
        fn push(&mut self, pcm: &[i16]) -> io::Result<()> {
            self.frames += pcm.len();
            Ok(())
        }

        fn poll(&mut self) -> Vec<crate::live_speakers::backend::Observation> {
            if !self.released {
                return Vec::new();
            }
            let rows = std::mem::take(&mut self.frames) / 160;
            (0..rows)
                .map(|_| {
                    let mut row = [0.0; local_asr::speaker_stream::SPEAKER_CHANNELS];
                    row[0] = 0.95;
                    row
                })
                .collect()
        }

        fn finish(&mut self) -> io::Result<()> {
            self.released = true;
            Ok(())
        }

        fn cancel(&mut self) {}
    }

    #[test]
    fn switched_away_session_finishes_with_final_rows_and_completed_progress_on_stop() {
        use crate::finalization::{ESTIMATE_STALE_AFTER, FinishingPlan, FinishingProgress, StagePlan};

        let _serial = crate::live_speakers::backend_tests::SERIAL.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut sink = PcmSink::new(dir.path(), "switch-finish").unwrap();
        let format = InputFormat {
            sample_rate: 16_000,
            channels: 1,
        };
        let (speakers, mut old_result) = CaptureSpeakers::start_segment_with_factory(
            "switch-finish",
            PathBuf::new(),
            0,
            Arc::new(DeferredVoiceFactory),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(
            sink.attach_live_speakers_at_current(speakers, &mut old_result),
            0
        );
        sink.accept(format, &vec![1; 16_000]).unwrap();
        assert_eq!(sink.end_live_speakers_at_current(), 1_000);

        // The worker flushes its deferred backend rows at cutoff and remains
        // draining words until Stop sends End.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let progress = old_result.progress();
            assert!(
                !progress.finishing,
                "only Stop closes a switched-away session: {progress:?}"
            );
            if progress.processed_frames == 16_000 {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "old session did not observe its final rows at cutoff: {progress:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        sink.speaker_feed.words(vec![word(800, 950, " late")], 0);
        await_caption(&old_result, "late");
        let draining = old_result.progress();
        assert_eq!(draining.consumed_frames, 16_000);
        assert_eq!(draining.processed_frames, 16_000);
        assert!(!draining.finishing);

        sink.finish().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if old_result.progress().finishing {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "old session never entered the finishing phase on Stop: {:?}",
                old_result.progress()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let snapshot = old_result.progress();
        assert!(snapshot.finishing);
        assert_eq!(snapshot.consumed_frames, 16_000);
        assert_eq!(snapshot.processed_frames, 16_000);

        // The service plan freezes the bounded session span; the finishing
        // observation must complete it without leaving a sub-100% stale stage.
        let start = Instant::now();
        let mut finishing = FinishingProgress::new_at(
            FinishingPlan::new(16_000, StagePlan::from_seconds(1.0, 1.0, 4.0)).with_live_speakers(
                Some(StagePlan::from_seconds(1.0, 0.0, snapshot.audio_per_wall)),
            ),
            start,
        );
        finishing.observe_live_speaker_snapshot(
            snapshot.processed_frames,
            snapshot.audio_per_wall,
            start,
        );
        let observed = finishing.live_speaker_projection().unwrap();
        assert_eq!(observed.fraction, 1.0);
        assert_eq!(observed.remaining, Duration::ZERO);
        finishing.finish_live_speakers(start);
        let projection = finishing.projection();
        assert_eq!(projection.fraction, 1.0);
        assert_eq!(projection.remaining, Duration::ZERO);
        assert_eq!(finishing.stale_at(), None);
        assert!(!finishing.estimate_unavailable_at(start + ESTIMATE_STALE_AFTER * 2));
        let live = finishing.live_speaker_projection().unwrap();
        assert_eq!(live.fraction, 1.0);
        assert_eq!(live.remaining, Duration::ZERO);

        let segments = old_result.wait(&local_asr::Cancellation::default()).unwrap();
        let text: String = segments.iter().map(|segment| segment.text.as_str()).collect();
        assert!(text.contains("late"), "{text}");
    }

    #[test]
    fn switching_sessions_keeps_old_audio_cutoff_but_waits_for_late_words_before_finishing() {
        let _serial = crate::live_speakers::backend_tests::SERIAL.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut sink = PcmSink::new(dir.path(), "switch").unwrap();
        let format = InputFormat {
            sample_rate: 16_000,
            channels: 1,
        };
        let start = |origin: u64| {
            CaptureSpeakers::start_segment_with_factory(
                "switch",
                PathBuf::new(),
                origin,
                Arc::new(VoiceFactory),
                Duration::from_secs(2),
            )
            .unwrap()
        };
        let (first, mut old_result) = start(0);
        sink.speaker_feed.add(first.word_output());
        assert_eq!(sink.attach_live_speakers_at_current(first, &mut old_result), 0);
        sink.accept(format, &vec![1; 16_000]).unwrap();
        sink.speaker_feed.words(vec![word(200, 400, " early")], 0);
        await_caption(&old_result, "early");

        assert_eq!(sink.end_live_speakers_at_current(), 1_000);
        // Let an implementation that ends the speaker worker at the audio cutoff
        // finish it before the delayed ASR batch arrives.
        std::thread::sleep(Duration::from_millis(700));
        // This late word was committed after the switch but starts inside the old
        // session's audio cutoff; it must still reach that session.
        sink.speaker_feed.words(vec![word(800, 950, " late")], 0);
        await_caption(&old_result, "late");

        let (mut second, mut new_result) = start(0);
        second.set_origin(1_000);
        sink.speaker_feed.add(second.word_output());
        assert_eq!(sink.attach_live_speakers_at_current(second, &mut new_result), 1_000);
        sink.accept(format, &vec![2; 16_000]).unwrap();
        sink.speaker_feed.words(
            vec![
                word(1_100, 1_180, " dropped"),
                word(1_200, 1_400, " new"),
            ],
            0,
        );
        await_caption(&new_result, "new");
        assert!(
            !old_result
                .caption()
                .is_some_and(|caption| caption.text.contains("new")),
            "the old session must not receive words at or after its cutoff"
        );
        assert!(!old_result.progress().finishing);
        assert!(!new_result.progress().finishing);

        sink.finish().unwrap();
        for (label, result) in [("old", &old_result), ("new", &new_result)] {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !result.progress().finishing {
                assert!(
                    Instant::now() < deadline,
                    "{label} session never entered finishing: {:?}",
                    result.progress()
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let old = old_result.wait(&local_asr::Cancellation::default()).unwrap();
        let new = new_result.wait(&local_asr::Cancellation::default()).unwrap();
        let text = |segments: &[local_asr::SpeakerSegment]| {
            segments.iter().map(|segment| segment.text.as_str()).collect::<String>()
        };
        let old_text = text(&old);
        let new_text = text(&new);
        assert!(old_text.contains("early"), "{old_text}");
        assert!(old_text.contains("late"), "{old_text}");
        assert!(!old_text.contains("dropped"), "{old_text}");
        assert!(!old_text.contains("new"), "{old_text}");
        assert!(new_text.contains("new"), "{new_text}");
        assert!(!new_text.contains("late"), "{new_text}");
    }
}
