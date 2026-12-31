pub use crate::history::{HistoryFilter, TranscriptVersion, WritingStatistics};
pub mod capture_preferences;
mod capture_alert;
pub use capture_alert::{CaptureFailure, CaptureInterruption, CapturePreservation};
mod delivery;
#[cfg(any(test, feature = "workspace-ui"))]
mod stream_text;
mod overlap;
mod queue;
#[cfg(any(test, feature = "workspace-ui"))]
pub use queue::{ActiveImport, ImportQueue, ImportStage};
#[cfg(test)]
pub(crate) mod shutdown_tests;
#[cfg(test)]
mod update_tests;
use crate::{
    history::{self, Entry, ReadRequest},
    recovery::RecoveryList,
};
use delivery::{StartedDelivery, TakeDelivery};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use utterlane_desktop::{
    app_data::AppData,
    live::{LivePhase, LiveStatus},
    live_speakers::{CaptureSpeakers, LiveSpeakerProof, LiveSpeakerResult},
    notes::{self, Destination, NotesPreferences},
    recording::{
        self, Evidence, InputStatus, RecordingAwareness, Take,
        tracks::{
            self, MultiTrackTake,
            release::{self, Confirmation, Progress, ReleaseKey},
        },
        transient::TransientLecture,
    },
    retention::{self, RetentionPolicy},
    settings::Settings,
    transcription::{self, EngineSelection, Job, JobSource, JobStatus, JobStore, SessionAudio, SpeakerIntent},
    vocabulary::Vocabulary,
};
use utterlane_desktop::rate::SPEAKER_AUDIO_PER_WALL_SEED;

#[cfg(any(test, feature = "workspace-ui"))]
use retention::RecoveryStatus as ManagedStatus;
#[cfg(not(any(test, feature = "workspace-ui")))]
use retention::RetainedStatus as ManagedStatus;

pub type Row = (String, String, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryPinTarget {
    Audio,
    Transcript,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryDeleteScope {
    Audio,
    Transcript,
    AllTranscripts,
    AudioAndTranscript,
    AudioAndAllTranscripts,
}

#[cfg(any(test, feature = "workspace-ui"))]
#[derive(Clone, Debug)]
pub struct OriginalFile {
    pub reference: transcription::ImportReference,
    pub display_path: String,
    /// A display hint only. The native Open action checks the reference again at use.
    pub available: bool,
}

#[cfg(any(test, feature = "workspace-ui"))]
pub struct PlaybackFile {
    pub track: Option<u16>,
    pub format: retention::AudioFormat,
    pub file: fs::File,
    pub duration: Option<Duration>,
}

#[cfg(any(test, feature = "workspace-ui"))]
#[derive(Debug)]
pub enum PlaybackLoadError {
    OriginalUnavailable(String),
    Other(String),
}

#[cfg(any(test, feature = "workspace-ui"))]
impl From<io::Error> for PlaybackLoadError {
    fn from(error: io::Error) -> Self {
        Self::Other(error.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOrigin {
    Home,
    Hud,
    Shortcut,
}

pub enum Request {
    #[cfg(any(test, feature = "workspace-ui"))]
    DiscardActive { generation: u32, key: utterlane_desktop::settings::DiscardKey, at: Instant },
    /// The HUD's explicit two-click Cancel recording confirmation. It is
    /// independent of the configurable double-press discard key.
    #[cfg(any(test, feature = "workspace-ui"))]
    CancelTake { generation: u32 },
    #[cfg(test)]
    FixtureRoute(Sender<()>, Receiver<()>, Option<Receiver<()>>),
    #[cfg(test)]
    FixtureSinkRoute(Sender<()>, Receiver<()>, String),
    #[cfg(test)]
    FixtureLiveSinkRoute(Sender<()>, Receiver<()>, String),
    #[cfg(test)]
    FixtureSinkAudio(usize, i16),
    #[cfg(test)]
    FixtureSinkWords(u64, Vec<(u64, u64, String)>),
    #[cfg(test)]
    FixturePendingRoute(Sender<()>, Receiver<()>, Arc<AtomicBool>, Option<Sender<()>>),
    #[cfg(test)]
    FixtureFaultRoute(Sender<()>, Receiver<()>, Arc<std::sync::Mutex<Vec<InputStatus>>>),
    #[cfg(test)]
    FixtureLabelGate(Sender<()>, Receiver<()>),
    #[cfg(test)]
    FixtureLabelTask(LabelFixture),
    #[cfg(test)]
    FixtureSpeakerFactory(Arc<dyn utterlane_desktop::live_speakers::backend::Factory>),
    #[cfg(test)]
    FixtureSpeakerUnavailable,
    #[cfg(test)]
    FixtureTimedLabel(String, transcription::JobResult),
    #[cfg(test)]
    FixtureArchiveGate(Sender<()>, Receiver<()>),
    #[cfg(test)]
    FixtureCompleted(String, transcription::JobResult),
    #[cfg(test)]
    FixtureFailedStream,
    #[cfg(test)]
    FixtureQueueDestination(String),
    #[cfg(test)]
    FixtureStoppedArchives(String, Vec<retention::compressed::PendingTrack>),
    #[cfg(test)]
    FixtureFailNextStart(String),
    #[cfg(test)]
    FixtureStartGate(Sender<()>, Receiver<()>),
    #[cfg(test)]
    FixtureReadyPromotionGate(Sender<()>, Receiver<()>),
    #[cfg(test)]
    FixtureFailurePublicationGate(Sender<()>, Receiver<()>),
    #[cfg(test)]
    FixtureFailNextRelease(String),
    ChooseOverlap {
        earlier: String,
        later: String,
        append: bool,
    },
    Start,
    StartFrom(CaptureOrigin),
    #[doc(hidden)]
    StartAfterRelease { generation: u32, origin: CaptureOrigin },
    #[doc(hidden)]
    InputReleased,
    HourlyReminders(bool),
    RecheckJob(String),
    CapturePreference(capture_preferences::CapturePreference),
    RetentionPolicy { policy: RetentionPolicy, revision: u64 },
    SpeakerModel(Option<PathBuf>),
    #[cfg(any(test, feature = "workspace-ui"))]
    LabelSpeakers(String),
    Stop,
    #[cfg(all(target_os = "linux", feature = "workspace-ui"))]
    StopHudTake(u32),
    Toggle,
    Notes,
    NoteDestination(Destination),
    NoteFormat(String, String),
    DeliverNote(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    OpenNote { id: String, request_id: u64 },
    #[cfg(any(test, feature = "workspace-ui"))]
    CopyNote(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    ExportNote(String, PathBuf),
    #[cfg(any(test, feature = "workspace-ui"))]
    DiscardNoteRetry(String),
    Mode(String),
    RefreshInputs,
    Microphone(String),
    Onboard,
    Configure(PathBuf, PathBuf),
    Configured(io::Result<EngineSelection>),
    SelectEngine(Option<PathBuf>),
    SelectSpeechModel(PathBuf),
    SelectCopiedSpeechModel(tempfile::TempPath, PathBuf),
    SpeechConfigured {
        result: io::Result<SpeechPaths>,
        model_selection: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        pair_checked: bool,
    },
    Vocabulary(String, String),
    #[cfg(any(test, feature = "workspace-ui"))]
    SaveCorrection {
        submission: u64,
        original: Option<(String, String)>,
        heard: String,
        written: String,
    },
    RemoveWord(String),
    Import(Vec<PathBuf>),
    /// An import selection confirmed through the import options window. A `None` speaker model means plain ASR.
    ImportWithOptions {
        paths: Vec<PathBuf>,
        speaker_model: Option<PathBuf>,
    },
    Imported(io::Result<(Vec<Job>, Vec<String>)>),
    CancelImport(String),
    SetImportMeeting {
        id: String,
        enabled: bool,
    },
    Open(String),
    OpenQueued(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    OpenWorkspaceResult { id: String, queued: bool, request_id: u64 },
    CopyQueued(String),
    ExportQueued(String, PathBuf),
    /// Read the transcript from an explicit picker selection. The picker pastes only after it has closed.
    PickTranscript {
        request_id: u64,
        id: String,
    },
    CancelSearch(u64),
    SearchHistory {
        request_id: u64,
        query: String,
        offset: usize,
        limit: usize,
        imports_only: bool,
    },
    SearchLibrary {
        request_id: u64,
        query: String,
        offset: usize,
        limit: usize,
        filter: HistoryFilter,
    },
    ExportTrack {
        id: String,
        track: u16,
        destination: PathBuf,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    PreparePlayback { id: String, request: u64, track: Option<u16>, cancel: local_asr::Cancellation },
    #[cfg(any(test, feature = "workspace-ui"))]
    DeleteTranscript(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    OpenVersion {
        id: String,
        transcript_id: String,
        request_id: u64,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    SetPinned {
        id: String,
        transcript_id: String,
        target: HistoryPinTarget,
        pinned: bool,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    Retranscribe {
        id: String,
        transcript_id: String,
        use_current_model: bool,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    DeleteHistory {
        id: String,
        transcript_id: String,
        scope: HistoryDeleteScope,
    },
    Statistics,
    RetryJob(String),
    Export(String, PathBuf),
    Copy(String),
    Transcribe(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    RecoverSession(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    RecoverArchived(String),
    Defer(String),
    Review,
    ReviewInterrupted(String),
    Discard(String),
    ExportAudio(String, PathBuf),
    InstallEngine {
        request_id: u64,
        staged_root: PathBuf,
        identity: local_asr::engine::EngineIdentity,
        migrations: Vec<utterlane_desktop::migration::MigrationNotice>,
    },
    UseBundledEngine {
        request_id: u64,
    },
    Quit,
}

pub struct SpeechPaths {
    engine: Option<PathBuf>,
    model: Option<PathBuf>,
    staged_model: Option<tempfile::TempPath>,
}

enum SpeechChange {
    Pair,
    Engine,
    Model,
}

#[cfg(any(test, feature = "workspace-ui"))]
#[derive(Clone, Debug)]
pub struct NoteResult {
    pub id: String,
    pub title: String,
    pub destination: Option<PathBuf>,
    pub state: notes::DeliveryState,
    pub can_retry: bool,
    pub has_staged_entry: bool,
    pub busy: bool,
    pub issue: Option<String>,
}

pub enum Update {
    #[cfg(any(test, feature = "workspace-ui"))]
    CorrectionSaved { submission: u64, applied: bool },
    #[cfg(any(test, feature = "workspace-ui"))]
    SettingsSyncWarning(bool),
    #[cfg(test)]
    FixtureCaptureOpened(String),
    #[cfg(test)]
    FixtureCue(utterlane_audio_input::cue::Kind),
    #[cfg(any(test, feature = "workspace-ui"))]
    SpeechModelSelectionFinished { applied: bool },
    #[cfg(any(test, feature = "workspace-ui"))]
    SpeechEngineSelectionFinished { applied: bool },
    #[cfg(any(test, feature = "workspace-ui"))]
    SpeechPairChecked(bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    DiagnosticTake(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    CaptureGeneration(Option<u32>),
    CaptureInterrupted(CaptureInterruption),
    CapturePreservationChecked(u32, CapturePreservation),
    CaptureRecoveryUnavailable(String),
    CaptureRouteLost,
    #[cfg(all(target_os = "linux", feature = "workspace-ui"))]
    GnomeHudCapture { generation: u32, active: bool, has_take: bool, can_start: bool, stop_tail: bool },
    /// Explicit, current-process access only. Contains take identifiers/titles, never transcript previews.
    #[cfg(any(test, feature = "workspace-ui"))]
    SessionResults(Vec<(String, String)>),
    #[cfg(any(test, feature = "workspace-ui"))]
    NotesResults(Vec<NoteResult>),
    #[cfg(any(test, feature = "workspace-ui"))]
    NoteDetail { id: String, request_id: u64, entry: Result<String, String> },
    OverlapChoices(Vec<(String, String)>),
    Ready,
    Guide,
    Live(String, String),
    #[cfg(any(test, feature = "workspace-ui"))]
    HomeStarted(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    HomeLive {
        append: String,
        status: Option<String>,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    HomeDiscarded(String),
    HudLive(String, String),
    #[cfg(any(test, feature = "workspace-ui"))]
    HudSpeakerCaption(Option<String>),
    #[cfg(any(test, feature = "workspace-ui"))]
    HudProgress { id: String, progress: local_asr::DecodeProgress, at: std::time::Instant },
    #[cfg(any(test, feature = "workspace-ui"))]
    HudSpeakerStarted(String, std::time::Instant),
    #[cfg(any(test, feature = "workspace-ui"))]
    HudSpeakerProgress { id: String, completed: u64, total: u64, at: std::time::Instant },
    #[cfg(any(test, feature = "workspace-ui"))]
    HudLiveSpeaker { id: String, completed: u64, total: u64, audio_per_wall: f64, finishing: bool, at: std::time::Instant },
    #[cfg(any(test, feature = "workspace-ui"))]
    HudCaption { id: String, caption: String },
    #[cfg(any(test, feature = "workspace-ui"))]
    HudFinished(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    ImportQueue(ImportQueue),
    Meter {
        levels: Vec<u8>,
        #[cfg(any(test, feature = "workspace-ui"))]
        sequence: u64,
        warning: Option<String>,
    },
    HourlyReminder(u64),
    CapturePreferences(capture_preferences::CapturePreferences),
    RetentionPolicy(RetentionPolicy),
    RetentionPolicySaved { revision: u64, result: Result<RetentionPolicy, String> },
    HomeFinal {
        id: String,
        text: String,
        copied: bool,
    },
    HistoryPage {
        request_id: u64,
        rows: Vec<Row>,
        has_more: bool,
        unavailable: usize,
    },
    Statistics(WritingStatistics),
    HistoryAudio {
        id: String,
        #[cfg(any(test, feature = "workspace-ui"))]
        transcript_id: String,
        #[cfg(any(test, feature = "workspace-ui"))]
        versions: Vec<TranscriptVersion>,
        #[cfg(any(test, feature = "workspace-ui"))]
        text_pinned: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        audio_pinned: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        audio_cleanup_pending: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        can_pin_transcript: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        can_retranscribe: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        original_model: String,
        #[cfg(any(test, feature = "workspace-ui"))]
        current_model: Option<String>,
        tracks: Vec<u16>,
        #[cfg(any(test, feature = "workspace-ui"))]
        compressed_tracks: Vec<u16>,
        #[cfg(any(test, feature = "workspace-ui"))]
        session_retry: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        playback_tracks: Vec<transcription::PlaybackTrack>,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    PlaybackReady { id: String, request: u64, result: Result<Vec<PlaybackFile>, PlaybackLoadError> },
    #[cfg(any(test, feature = "workspace-ui"))]
    TranscriptDeleted { id: String, result: Result<(), String> },
    #[cfg(any(test, feature = "workspace-ui"))]
    Pinned {
        id: String,
        transcript_id: String,
        versions: Vec<TranscriptVersion>,
        text_pinned: bool,
        audio_pinned: bool,
        result: Result<String, String>,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    HistoryDeleted {
        id: String,
        scope: HistoryDeleteScope,
        versions: Vec<TranscriptVersion>,
        has_audio: bool,
        result: Result<String, String>,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    RetranscriptionStarted {
        id: String,
        version_id: String,
        result: Result<(), String>,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    RetranscriptionFinished {
        id: String,
        version_id: String,
        result: Result<(), String>,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    ArchiveCapability(bool),
    QueuedDetail {
        #[cfg(any(test, feature = "workspace-ui"))]
        request_id: Option<u64>,
        #[cfg(any(test, feature = "workspace-ui"))]
        original: Option<OriginalFile>,
        #[cfg(any(test, feature = "workspace-ui"))]
        session_only: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        labels: Vec<(u64, u64, Option<u8>, String)>,
        id: String,
        title: String,
        info: String,
        text: String,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    ImportTranscript {
        id: String,
        text: String,
    },
    SpeakerLabels {
        id: String,
        segments: Vec<(u64, u64, Option<u8>, String)>,
    },
    #[cfg(any(test, feature = "workspace-ui"))]
    SpeakerLabelingFinished { id: String, error: Option<String> },
    HistoryChanged {
        id: String,
    },
    PickedTranscript {
        request_id: u64,
        id: String,
        result: Result<String, String>,
    },
    NotesSettings(Option<NotesPreferences>),
    Notice(String),
    #[cfg(any(test, feature = "workspace-ui"))]
    RecordingSetupRequired { setup: RecordingSetup, origin: CaptureOrigin },
    /// The current import selection only. Keep local filenames on the Imports page rather than in diagnostics or persistent History.
    #[cfg(any(test, feature = "workspace-ui"))]
    SkippedImports(Vec<String>),
    #[cfg(any(test, feature = "workspace-ui"))]
    TrackExportError(String),
    Options {
        writable: bool,
        engine: Option<PathBuf>,
        model: Option<PathBuf>,
        mic: Option<String>,
        history: bool,
        job_store: bool,
        vocabulary: Vec<(String, String)>,
    },
    Inputs(Vec<String>),
    Capture {
        mode: String,
        can_edit_notes: bool,
        active: bool,
        /// True from input ownership until Stop, including the wait for the first audio block.
        #[cfg(any(test, feature = "workspace-ui"))]
        can_stop: bool,
        can_start: bool,
        /// Start may be actionable for setup even when capture prerequisites are not ready.
        #[cfg(any(test, feature = "workspace-ui"))]
        ready_to_capture: bool,
        status: String,
    },
    ShowHud,
    ClearDraft(String, String),
    Catalog {
        completed: Vec<Row>,
        queue: Vec<Row>,
    },
    Detail {
        #[cfg(any(test, feature = "workspace-ui"))]
        request_id: Option<u64>,
        #[cfg(any(test, feature = "workspace-ui"))]
        original: Option<OriginalFile>,
        id: String,
        #[cfg(any(test, feature = "workspace-ui"))]
        transcript_id: String,
        title: String,
        info: String,
        text: String,
    },
    Recovery {
        id: String,
        title: String,
        info: String,
        text: String,
        loss: String,
        can_transcribe: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        can_export: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        export_outcome: Option<Result<String, String>>,
        #[cfg(any(test, feature = "workspace-ui"))]
        session_retry: bool,
        #[cfg(any(test, feature = "workspace-ui"))]
        speech_setup: Option<RecordingSetup>,
        busy: bool,
        deferred: usize,
    },
    UpdateReadiness(UpdateReadiness),
    EngineSummary(EngineSummary),
    EngineInstallFinished {
        request_id: u64,
        result: Result<EngineSummary, EngineOperationError>,
    },
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateBusyReason {
    Recording,
    Finalization,
    Speaker,
    Import,
}

impl UpdateBusyReason {
    pub fn message(self) -> &'static str {
        match self {
            Self::Recording => "Stop the active recording before updating.",
            Self::Finalization => "Wait for active finalization to finish before updating.",
            Self::Speaker => "Wait for speaker labeling to finish before updating.",
            Self::Import => "Wait for background imports to finish before updating.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateReadiness {
    pub busy: bool,
    pub reason: Option<UpdateBusyReason>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineSummary {
    pub status: local_asr::engine::ActiveEngineStatus,
}

impl EngineSummary {
    pub fn active(explicit_engine: Option<&Path>) -> Self {
        Self {
            status: local_asr::engine::active_engine_status(explicit_engine),
        }
    }

    pub fn source(&self) -> &local_asr::engine::EngineSource {
        &self.status.source
    }

    pub fn version(&self) -> Option<&str> {
        self.status.identity.as_ref().map(|identity| identity.version.as_str())
    }

    pub fn engine_id(&self) -> Option<&str> {
        self.status.identity.as_ref().map(|identity| identity.engine_id.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineOperationError {
    Busy(UpdateBusyReason),
    Failed(String),
}

impl std::fmt::Display for EngineOperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy(reason) => f.write_str(reason.message()),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordingSetup {
    ChooseModel,
    ModelUnavailable,
    EngineUnavailable,
    AudioRoutes,
    StorageUnavailable,
}

impl RecordingSetup {
    pub fn message(self) -> &'static str {
        match self {
            Self::ChooseModel => "Download or select a local speech model in Models.",
            Self::ModelUnavailable => "The selected speech model is no longer available. Select its current location or another model in Models.",
            Self::EngineUnavailable => "The selected CrispASR executable is unavailable. Choose a working engine in Engine.",
            Self::AudioRoutes => "No valid recording source is selected. Choose an available input in Audio routes.",
            Self::StorageUnavailable => "Recording needs an authorized, writable local destination. Check Storage & privacy before starting.",
        }
    }
}

impl Update {
    pub(crate) fn track_export_error(message: String) -> Self {
        #[cfg(any(test, feature = "workspace-ui"))]
        { Self::TrackExportError(message) }
        #[cfg(not(any(test, feature = "workspace-ui")))]
        { Self::Notice(message) }
    }
}

fn problem(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// What to tell the user after a transcription failure.
///
/// An instruction-set mismatch is a property of the machine and its engine
/// build, so "choose a model or retry" would send the person in circles. That
/// advice is kept only for failures a different model can actually fix; a CPU
/// that cannot run the engine gets the accurate cause and the only real remedy.
/// The recovery promise stays in both cases because the source audio is retained
/// either way.
fn transcription_failure_notice(id: &str, error: &str) -> String {
    // The engine diagnostic usually ends with a period; one sentence break is enough.
    let error = error.trim_end().trim_end_matches('.');
    match local_asr::cpu_isa_refusal(error) {
        Some(refusal) => {
            let mismatch = match (refusal.required.as_deref(), refusal.missing.as_deref()) {
                (Some(required), Some(missing)) => {
                    format!("its engine was built for {required}, and this CPU lacks {missing}")
                }
                _ => "its engine needs instructions this CPU does not provide".to_owned(),
            };
            format!(
                "{id}: {error}. Source retained. This machine cannot run the selected speech engine: {mismatch}. Changing the model or retrying cannot fix an instruction-set mismatch; use a Utterlane package whose engine is built for this CPU."
            )
        }
        None => format!("{id}: {error}. Source retained; choose a model or retry."),
    }
}

/// Save an explicit export without replacing an existing file.
pub fn save_text_file(destination: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let parent = destination.parent().ok_or_else(|| problem("Select a local destination."))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(text.as_bytes())?;
    staged.as_file().sync_all()?;
    staged.persist_noclobber(destination)?;
    Ok(())
}

fn duration(frames: u64, hz: u32) -> String {
    let millis = u128::from(frames) * 1000 / u128::from(hz.max(1));
    format!(
        "{}:{:02}.{:03}",
        millis / 60_000,
        millis / 1000 % 60,
        millis % 1000
    )
}

#[cfg(not(any(test, feature = "workspace-ui")))]
fn describe(take: &Take) -> String {
    let mut info = if let Some(s) = take.summary {
        format!(
            "{} recoverable · {} frames at {} Hz · {} committed text segments",
            duration(s.frames, s.format.sample_rate),
            s.frames,
            s.format.sample_rate,
            s.segments
        )
    } else {
        "Audio duration and text could not be verified.".into()
    };
    if let Some(detail) = &take.detail {
        info.push_str(&format!(" · {detail}"));
    }
    info
}

#[cfg(any(test, feature = "workspace-ui"))]
fn describe_recovery(root: &Path, take: &Take) -> String {
    let metadata = tracks::recovery_description(root, possible_group(&take.id), take)
        .unwrap_or_else(|| "Source unknown · Start time unknown · Gaps unknown".into());
    let audio = match take.summary {
        Some(summary) if summary.frames == 0 && take.evidence == Evidence::Empty =>
            "No audio was committed".to_owned(),
        Some(summary) if summary.frames == 0 =>
            "No audio could be verified · duration unknown".to_owned(),
        Some(summary) => {
            let frames = summary.frames;
            let rate = summary.format.sample_rate;
            let length = if u128::from(frames) * 1000 < u128::from(rate) {
                "<1 ms".to_owned()
            } else {
                duration(frames, rate)
            };
            format!("Confirmed audio: {length} · {frames} frame{} at {rate} Hz", if frames == 1 { "" } else { "s" })
        }
        None => "Audio duration and journal text could not be verified.".to_owned(),
    };
    if let Some(detail) = &take.detail {
        format!("{metadata}\n{audio} · {detail}")
    } else {
        format!("{metadata}\n{audio}")
    }
}

fn committed_text(root: &Path, take: &Take) -> io::Result<String> {
    let mut text = String::new();
    let mut append = |_, _, line: &str| {
        if !line.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
        Ok(())
    };
    #[cfg(any(test, feature = "workspace-ui"))]
    if take.summary.is_some_and(|summary| summary.segments > 0 || take.evidence == Evidence::Damaged) {
        recording::visit_recovery_segments(root, &take.id, &mut append)?;
        return Ok(text);
    }
    #[cfg(not(any(test, feature = "workspace-ui")))]
    if take.summary.is_some_and(|s| s.segments > 0) {
        recording::visit_segments(root, &take.id, &mut append)?;
    }
    Ok(text)
}

fn source_title(job: &Job) -> String {
    match &job.source {
        JobSource::File(p) => p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        JobSource::Take(id) | JobSource::RecoveredTake(id) => id.to_owned(),
    }
}

fn model_label(selection: &EngineSelection) -> String {
    selection
        .model
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("speech model")
        .to_owned()
}

pub(crate) fn live_view(status: &LiveStatus) -> (String, String) {
    let text = status
        .tentative
        .as_ref()
        .or(status.latest.as_ref())
        .map(|s| s.text.clone())
        .unwrap_or_default();
    let mut info = match status.phase {
        LivePhase::Preparing => "Preparing live recognition".into(),
        LivePhase::Ready => "Listening for a caption".into(),
        LivePhase::Recognizing => "Recognizing a local segment".into(),
        LivePhase::Failed => format!(
            "Live recognition failed: {}",
            status.error.as_deref().unwrap_or("recognizer unavailable")
        ),
        LivePhase::Stopped => status
            .error
            .as_ref()
            .map(|e| format!("Live recognition failed: {e}"))
            .unwrap_or_else(|| "Live recognition stopped".into()),
    };
    if status.tentative.is_some() {
        info.insert_str(0, "Draft caption · ");
    }
    if status.skipped_frames > 0 {
        info.push_str(&format!(
            " · {} audio frames skipped by live recognition",
            status.skipped_frames
        ));
    }
    (text, info)
}

pub fn run(workspace: AppData, inbox: Receiver<Request>, tx: Sender<Request>, ui: Sender<Update>) {
    run_with_platform(
        workspace,
        inbox,
        tx,
        ui,
        || utterlane_audio_input::list_input_devices().map_err(io::Error::other),
        capture_preferences::list_playback,
        platform_actions::copy_text,
    );
}

pub(crate) fn run_with_platform(
    workspace: AppData,
    inbox: Receiver<Request>,
    tx: Sender<Request>,
    ui: Sender<Update>,
    list_inputs: fn() -> io::Result<Vec<String>>,
    list_playback: fn() -> io::Result<Vec<String>>,
    copy: fn(&str) -> io::Result<()>,
) {
    local_asr::engine::configure_managed_root(Some(&workspace.root.join("engines")));
    let (read_tx, read_rx) = mpsc::channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let reader = {
        let root = workspace.root.clone();
        let ui = ui.clone();
        let tx = tx.clone();
        let stopped = stopped.clone();
        thread::spawn(move || history::run_reader(&root, read_rx, ui, tx, &stopped, copy))
    };
    let (archive_tx, archive_rx) = mpsc::channel::<ArchiveWork>();
    let (completed_tx, completed_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel::<StopWork>();
    let finalizer = {
        let root = workspace.root.clone();
        let tx = completed_tx.clone();
        thread::spawn(move || {
            for work in stop_rx {
                work.complete(&root, &tx);
            }
        })
    };
    let archiver = {
        let tx = completed_tx.clone();
        let root = workspace.root.clone();
        thread::spawn(move || {
            for work in archive_rx {
                let event = match work {
                    ArchiveWork::ExportRecovery { take, destination } => {
                        let mut observed = take.clone();
                        let result = recording::export_recovery_audio(&root, &mut observed, &destination);
                        WorkerCompletion::RecoveryExport { take, observed, destination, result }
                    }
                    ArchiveWork::Publish { job, take } => {
                        let report = history::archive_audio(&root, &job, &take);
                        WorkerCompletion::Archive(job, report)
                    }
                    ArchiveWork::Seal(key, outcomes) => {
                        let result = release::seal(&root, &key, &outcomes);
                        WorkerCompletion::Sealed(key, result)
                    }
                    ArchiveWork::Release(store, key, confirmations, intent) => {
                        let mut confirmed = false;
                        let result = (|| {
                            // Release evidence cannot turn a damaged or missing result into a completed transcription. Expired managed jobs still have their content-free completion receipt.
                            let id = format!("take-{}", key.take_id());
                            match store.get(&id) {
                                Ok(job)
                                    if job.status == JobStatus::Completed
                                        && retention::status(&root, &id, history::now())?
                                            .is_some_and(|s| s.completed) =>
                                {
                                    ()
                                }
                                Ok(_) => return Ok(Progress::Waiting),
                                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                    return Ok(Progress::Waiting);
                                }
                                Err(e) => return Err(e),
                            }
                            for confirmation in confirmations {
                                release::confirm(&root, &key, confirmation)?;
                            }
                            confirmed = true;
                            release::resume(&root, &key)
                        })();
                        WorkerCompletion::Release(key, result, intent, confirmed)
                    }
                    ArchiveWork::Flush(done) => {
                        let _ = done.send(());
                        continue;
                    }
                    #[cfg(test)]
                    ArchiveWork::FixtureGate(entered, release) => {
                        let _ = entered.send(());
                        let _ = release.recv();
                        continue;
                    }
                };
                let _ = tx.send(event);
            }
        })
    };
    let mut service = Service {
        workspace,
        ui,
        tx,
        inbox: Some(inbox),
        deferred_requests: VecDeque::new(),
        settings: Settings::default(),
        writable: false,
        jobs: None,
        recognition: local_asr::Cancellation::default(),
        mode: "Dictation".into(),
        inputs: vec![],
        list_inputs,
        list_playback,
        playback: vec![],
        active_preferences: None,
        speaker_model: None,
        job_speakers: BTreeMap::new(),
        active_speaker_notice: None,
        #[cfg(test)]
        speaker_factory: None,
        #[cfg(test)]
        speaker_unavailable: false,
        #[cfg(any(test, feature = "workspace-ui"))]
        live_speaker_reports: BTreeMap::new(),
        #[cfg(any(test, feature = "workspace-ui"))]
        finishing_hud: BTreeSet::new(),
        label_queue: VecDeque::new(),
        label_worker: None,
        label_cancel: None,
        #[cfg(test)]
        label_fixture: None,
        copy,
        delivery: TakeDelivery::default(),
        meter: RecordingAwareness::default(),
        hourly_reminders: true,
        capture: None,
        capture_opening: None,
        capture_opening_started_at: None,
        interrupted_captures: BTreeMap::new(),
        interruption_recovery_ids: BTreeSet::new(),
        #[cfg(any(test, feature = "workspace-ui"))]
        capture_error_cues: VecDeque::new(),
        stop_tail: None,
        capture_generation: 0,
        releasing_input: false,
        cue_playback_block: None,
        #[cfg(all(feature = "workspace-ui", not(test)))]
        start_cue_requested: None,
        #[cfg(all(feature = "workspace-ui", not(test)))]
        start_cue_cancel: None,
        #[cfg(all(feature = "workspace-ui", not(test)))]
        completion_cues: VecDeque::new(),
        #[cfg(all(feature = "workspace-ui", not(test)))]
        completion_cue_cancel: Default::default(),
        capture_ready: false,
        capture_route_lost: false,
        #[cfg(test)]
        fixture_routes: VecDeque::new(),
        finalizer: Some(stop_tx),
        finalizing: 0,
        device_release_failed: false,
        takes: BTreeMap::new(),
        recovery: RecoveryList::default(),
        text_cache: None,
        recovery_reading: None,
        startup_complete: false,
        catalog: BTreeMap::new(),
        submission_order: BTreeSet::new(),
        history_entries: None,
        session_statistics: Arc::default(),
        managed: BTreeMap::new(),
        expiries: BTreeSet::new(),
        import_expiries: BTreeSet::new(),
        immediate: BTreeMap::new(),
        #[cfg(any(test, feature = "workspace-ui"))]
        note_results: BTreeMap::new(),
        session_retries: BTreeMap::new(),
        retry_policies: BTreeMap::new(),
        reader: read_tx,
        archiver: Some(archive_tx),
        archive_shutdown: Default::default(),
        compressing: Default::default(),
        archiving: BTreeSet::new(),
        recovery_exports: BTreeSet::new(),
        release_keys: BTreeMap::new(),
        discarded_tracks: BTreeSet::new(),
        live_destinations: BTreeMap::new(),
        verified_plain: BTreeSet::new(),
        releasing: BTreeMap::new(),
        speakers_running: BTreeSet::new(),
        completed_tx,
        completed_rx,
        searches: BTreeMap::new(),
        waiting: VecDeque::new(),
        pending_imports: queue::PendingImports::default(),
        running: BTreeMap::new(),
        import_runs: BTreeMap::new(),
        session_speaker_labels: BTreeMap::new(),
        live_jobs: BTreeSet::new(),
        background_paused: Arc::new(AtomicBool::new(false)),
        failures: BTreeMap::new(),
        helpers: vec![],
        configuring: false,
        importing: None,
        reported_readiness: None,
        #[cfg(test)]
        engine_migrations: utterlane_desktop::migration::ENGINE_MIGRATIONS,
        #[cfg(test)]
        bundled_package_executable: None,
        #[cfg(test)]
        fixture_fail_next_start: None,
        #[cfg(test)]
        fixture_start_gate: None,
        #[cfg(test)]
        fixture_ready_promotion_gate: None,
        #[cfg(test)]
        fixture_failure_publication_gate: None,
        #[cfg(test)]
        fixture_fail_next_release: None,
    };
    service.startup();
    service.startup_complete = true;
    loop {
        let request = if let Some(request) = service.deferred_requests.pop_front() {
            Ok(request)
        } else {
            let inbox = service.inbox.as_ref().expect("service loop inbox");
            match service.next_tick() {
                Some(delay) => inbox.recv_timeout(delay),
                None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
            }
        };
        match request {
            Ok(Request::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(request) => {
                if let Err(e) = service.handle(request) {
                    service.notice(e);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        service.sync_update_readiness();
        // Before tick can promote an opened capture whose first block is Ready,
        // drain requests queued during the blocking open. A queued Stop, Toggle,
        // Cancel or Discard must close the opening take instead of activating it
        // and entering the active stop tail.
        if service.capture.is_some() && !service.capture_ready
            && service.drain_opening_inbox()
        {
            break;
        }
        if !service.tick() {
            break;
        }
        service.sync_update_readiness();
    }
    stopped.store(true, Ordering::Relaxed);
    let _ = service.archive_shutdown.set(Instant::now() + Duration::from_secs(3));
    // No more ticks may dispatch queued ASR. Cancel probes, final recognition and speaker inference before joining; pending manifests and capture journals remain recoverable.
    service.recognition.cancel();
    if let Some(cancel) = &service.label_cancel {
        cancel.request();
    }
    for run in service.import_runs.values() {
        run.shutdown();
    }
    let mut stopping_speakers = Vec::new();
    for request in std::mem::take(&mut service.job_speakers).into_values()
        .chain(service.label_queue.drain(..).filter_map(|work| match work {
            LabelWork::Take { request, .. } => Some(request),
            LabelWork::Import(_) => None,
        }))
    {
        for live in request.into_live_results() {
            live.request_cancel();
            stopping_speakers.push(live);
        }
    }
    service.notice("Closing: releasing microphone and waiting for active local work.");
    service.delivery = TakeDelivery::default();
    if let Err(e) = service.stop(false) {
        service.notice(e);
    }
    let speaker_deadline = Instant::now() + Duration::from_secs(1);
    for live in stopping_speakers {
        if !live.wait_for_shutdown(speaker_deadline) {
            service.notice("A speaker worker did not confirm shutdown before the deadline.");
        }
    }
    local_asr::resident::shutdown();
    drop(service.finalizer.take());
    let _ = finalizer.join();
    service.worker_completions();
    for (id, worker) in std::mem::take(&mut service.running) {
        let cancelled = service.import_runs.remove(&id).is_some_and(|run| run.cancelled());
        match worker.join() {
            Ok(Ok(result)) if !service.session_retries.contains_key(&id) => {
                service.finish_transcription(id, result, false);
            }
            _ if cancelled => service.finish_import_cancellation(&id),
            _ => {}
        }
    }
    for worker in service.helpers.drain(..) {
        let _ = worker.join();
    }
    if let Some(worker) = service.label_worker.take()
        && !join_label_worker(worker, speaker_deadline)
    {
        service.notice("A final speaker worker did not confirm shutdown before the deadline. Its attempt was cancelled.");
    }
    // Consume the last completed publications while the worker can still persist their release acknowledgements. A failed join/send never manufactures an acknowledgement.
    let (done, drained) = mpsc::channel();
    if service
        .archiver
        .as_ref()
        .is_some_and(|w| w.send(ArchiveWork::Flush(done)).is_ok())
    {
        let _ = drained.recv();
    }
    service.worker_completions();
    drop(service.archiver.take());
    let _ = archiver.join();
    service.worker_completions();
    if !service.recovery_exports.is_empty() {
        service.send(Update::track_export_error(
            "Recovery export stopped before reporting completion. Check the requested destination before trying again.".into(),
        ));
    }
    drop(service.reader);
    if reader.join().is_err() {
        let _ = service.ui.send(Update::track_export_error(
            "History reader stopped unexpectedly. Check the destination of any requested audio export before trying again.".into(),
        ));
    }
    let _ = service.ui.send(Update::Quit);
}

#[derive(Clone)]
struct ImportLabelWork {
    id: String,
    model: PathBuf,
    plain: transcription::JobResult,
    attempt: transcription::ImportAttempt,
    generation: u64,
}

enum LabelWork {
    Take { id: String, request: SpeakerRequest },
    Import(ImportLabelWork),
}

enum SpeakerRequest {
    Automatic { model: PathBuf, live: Option<LiveSpeakerResult> },
    /// A take whose Meeting labels were toggled live. Each session has its own
    /// origin and cutoff; unlabelled intervals stay unlabelled at finalization.
    Segmented { track: LiveSpeakerTrack },
    Manual { model: PathBuf, selection: Option<EngineSelection>, policy: RetentionPolicy },
    One,
}

struct LiveSpeakerSession {
    #[cfg_attr(not(any(test, feature = "workspace-ui")), allow(dead_code))]
    origin_ms: u64,
    end_ms: Option<u64>,
    result: LiveSpeakerResult,
}

struct LiveSpeakerTrack {
    sessions: Vec<LiveSpeakerSession>,
    active: Option<usize>,
    notice: Option<String>,
}

impl LiveSpeakerTrack {
    fn new(origin_ms: u64, result: LiveSpeakerResult, notice: String) -> Self {
        Self {
            sessions: vec![LiveSpeakerSession { origin_ms, end_ms: None, result }],
            active: Some(0),
            notice: Some(notice),
        }
    }

    fn from_single(result: LiveSpeakerResult, end_ms: Option<u64>, notice: String) -> Self {
        let origin_ms = result.origin_ms();
        Self {
            sessions: vec![LiveSpeakerSession { origin_ms, end_ms, result }],
            active: None,
            notice: Some(notice),
        }
    }

    /// A switched-away request that never had a live session contributes no
    /// labels and no notice; it must not schedule a full-take relabel later.
    fn stopped_without_live() -> Self {
        Self {
            sessions: Vec::new(),
            active: None,
            notice: None,
        }
    }

    fn push(&mut self, origin_ms: u64, result: LiveSpeakerResult, notice: String) {
        self.sessions.push(LiveSpeakerSession {
            origin_ms,
            end_ms: None,
            result,
        });
        self.active = Some(self.sessions.len() - 1);
        self.notice = Some(notice);
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn live_progress(&self) -> Option<(u64, u64, f64, bool)> {
        let mut any = false;
        let mut consumed = 0u64;
        let mut processed = 0u64;
        let mut rate = SPEAKER_AUDIO_PER_WALL_SEED;
        let mut finishing = true;
        for session in &self.sessions {
            if session.result.unavailable() || session.result.word_labels_unavailable() {
                continue;
            }
            let progress = session.result.progress();
            any = true;
            consumed = consumed.saturating_add(progress.consumed_frames);
            processed = processed.saturating_add(progress.processed_frames);
            if progress.audio_per_wall.is_finite() && progress.audio_per_wall > 0.0 {
                rate = progress.audio_per_wall;
            }
            finishing &= progress.finishing;
        }
        any.then_some((consumed, processed, rate, finishing))
    }

    fn end_active(&mut self, cutoff_ms: Option<u64>, notice: String) {
        if let Some(index) = self.active.take()
            && let Some(session) = self.sessions.get_mut(index)
        {
            session.end_ms = cutoff_ms;
        }
        if !self.sessions.is_empty() {
            self.notice = Some(notice);
        }
    }

    fn live(&self) -> Option<&LiveSpeakerResult> {
        self.active
            .and_then(|index| self.sessions.get(index))
            .map(|session| &session.result)
    }

    fn caption(&self) -> Option<String> {
        let notice = self.notice.as_deref();
        match self.live() {
            Some(live) => {
                let current = live_speaker_caption(live);
                Some(match notice {
                    Some(notice) => format!("{notice} · {current}"),
                    None => current,
                })
            }
            None => notice.map(str::to_owned),
        }
    }

    fn proof(&self) -> Option<LiveSpeakerProof> {
        self.sessions.last().map(|session| session.result.proof())
    }

    fn into_results(self) -> Vec<LiveSpeakerResult> {
        self.sessions.into_iter().map(|session| session.result).collect()
    }
}

fn speaker_offset(ms: u64) -> String {
    let seconds = ms / 1000;
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(any(test, feature = "workspace-ui"))]
fn segmented_speaker_caption(
    notice: &Option<(String, String)>,
    job: &str,
    track: &LiveSpeakerTrack,
) -> Option<String> {
    notice
        .as_ref()
        .filter(|(key, _)| key == job)
        .map(|(_, text)| text.clone())
        .or_else(|| track.caption())
}

fn live_speaker_caption(live: &LiveSpeakerResult) -> String {
    use utterlane_desktop::live_speakers::SpeakerActivity;
    let indicator = match live.activity() {
        SpeakerActivity::Speaking(speaker) => format!("Speaking: Speaker {speaker}"),
        SpeakerActivity::Unknown => "Speaker unknown".into(),
        SpeakerActivity::Unavailable => "Speaker labels unavailable".into(),
    };
    match live.caption() {
        None if live.word_labels_unavailable() && !live.unavailable() => {
            format!("{indicator} · Word labels unavailable")
        }
        None => indicator,
        Some(caption) => {
            let status = if caption.provisional { "Provisional " } else { "" };
            let speaker = caption
                .speaker
                .map_or_else(|| "Speaker unclear".into(), |speaker| format!("Speaker {speaker}"));
            format!("{indicator} · {status}{speaker}: {}", caption.text)
        }
    }
}

#[cfg(test)]
type LabelFixture = Box<dyn FnOnce(&local_asr::Cancellation) -> io::Result<()> + Send>;

impl SpeakerRequest {
    fn intent(&self) -> SpeakerIntent {
        match self {
            Self::Automatic { live: Some(_), .. } => SpeakerIntent::LiveAttempt,
            Self::Automatic { model, .. } => SpeakerIntent::Automatic(model.clone()),
            Self::Segmented { .. } => SpeakerIntent::LiveAttempt,
            Self::Manual { model, selection, policy } => SpeakerIntent::Manual {
                model: model.clone(), selection: selection.clone(), policy: *policy,
            },
            Self::One => SpeakerIntent::One,
        }
    }
    fn from_intent(intent: SpeakerIntent) -> Option<Self> {
        match intent {
            SpeakerIntent::Automatic(model) => Some(Self::Automatic { model, live: None }),
            SpeakerIntent::Manual { model, selection, policy } => Some(Self::Manual { model, selection, policy }),
            SpeakerIntent::One => Some(Self::One),
            SpeakerIntent::LiveAttempt | SpeakerIntent::Release => None,
        }
    }
    fn current_live(&self) -> Option<&LiveSpeakerResult> {
        match self {
            Self::Automatic { live: Some(live), .. } => Some(live),
            Self::Segmented { track } => track.live(),
            _ => None,
        }
    }
    fn into_live_results(self) -> Vec<LiveSpeakerResult> {
        match self {
            Self::Automatic { live: Some(live), .. } => vec![live],
            Self::Segmented { track } => track.into_results(),
            _ => Vec::new(),
        }
    }
    /// Switching away from Meeting ends only the active live session. A request
    /// with no live evidence must never become a fresh full-take relabel later.
    fn leave_meeting(self, cutoff_ms: u64) -> Self {
        match self {
            Self::Automatic { live: Some(live), .. } => Self::Segmented {
                track: LiveSpeakerTrack::from_single(
                    live,
                    Some(cutoff_ms),
                    "Speaker labels stopped - earlier labels kept".into(),
                ),
            },
            Self::Automatic { live: None, .. } => Self::Segmented {
                track: LiveSpeakerTrack::stopped_without_live(),
            },
            Self::Segmented { mut track } => {
                track.end_active(
                    Some(cutoff_ms),
                    "Speaker labels stopped - earlier labels kept".into(),
                );
                Self::Segmented { track }
            }
            other => other,
        }
    }
}

fn join_label_worker(worker: JoinHandle<()>, deadline: Instant) -> bool {
    while !worker.is_finished() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // The token still belongs to the attempt. A stalled Rust thread
            // can only unwind itself; native inference owns a cancellable child.
            return false;
        }
        thread::sleep(left.min(Duration::from_millis(10)));
    }
    let _ = worker.join();
    true
}

struct Service {
    capture_generation: u32,
    capture_route_lost: bool,
    interrupted_captures: BTreeMap<String, u32>,
    interruption_recovery_ids: BTreeSet<String>,
    #[cfg(any(test, feature = "workspace-ui"))]
    capture_error_cues: VecDeque<Instant>,
    releasing_input: bool,
    cue_playback_block: Option<utterlane_audio_input::cue::PlaybackBlock>,
    #[cfg(all(feature = "workspace-ui", not(test)))]
    start_cue_requested: Option<Instant>,
    #[cfg(all(feature = "workspace-ui", not(test)))]
    start_cue_cancel: Option<utterlane_audio_input::cue::CueCancellation>,
    #[cfg(all(feature = "workspace-ui", not(test)))]
    completion_cues: VecDeque<Instant>,
    #[cfg(all(feature = "workspace-ui", not(test)))]
    completion_cue_cancel: utterlane_audio_input::cue::CueCancellation,
    workspace: AppData,
    ui: Sender<Update>,
    tx: Sender<Request>,
    /// Request channel owned by the service loop so the blocking open path can
    /// inspect commands queued while it ran before publishing a failure state.
    inbox: Option<Receiver<Request>>,
    /// Commands received during an opening that must run after that opening's
    /// state has been finalized, preserving their original order.
    deferred_requests: VecDeque<Request>,
    settings: Settings,
    writable: bool,
    jobs: Option<JobStore>,
    recognition: local_asr::Cancellation,
    mode: String,
    inputs: Vec<String>,
    list_inputs: fn() -> io::Result<Vec<String>>,
    list_playback: fn() -> io::Result<Vec<String>>,
    playback: Vec<String>,
    active_preferences: Option<capture_preferences::TakeSnapshot>,
    speaker_model: Option<PathBuf>,
    job_speakers: BTreeMap<String, SpeakerRequest>,
    /// Temporary UI line for optional speaker-label switches that have no live
    /// track (missing model or One speaker). It is tied to the active job.
    active_speaker_notice: Option<(String, String)>,
    #[cfg(test)]
    speaker_factory: Option<Arc<dyn utterlane_desktop::live_speakers::backend::Factory>>,
    #[cfg(test)]
    speaker_unavailable: bool,
    /// Last live speaker counters reported to the UI, to avoid resending unchanged ticks.
    #[cfg(any(test, feature = "workspace-ui"))]
    live_speaker_reports: BTreeMap<String, (u64, u64, u64, bool)>,
    /// Takes whose finalization display is currently owned by the HUD/workspace.
    #[cfg(any(test, feature = "workspace-ui"))]
    finishing_hud: BTreeSet<String>,
    label_queue: VecDeque<LabelWork>,
    label_worker: Option<JoinHandle<()>>,
    label_cancel: Option<local_asr::Cancellation>,
    #[cfg(test)]
    label_fixture: Option<LabelFixture>,
    copy: fn(&str) -> io::Result<()>,
    delivery: TakeDelivery,
    meter: RecordingAwareness,
    hourly_reminders: bool,
    capture: Option<(String, Capture)>,
    /// Set only while the blocking preparation, device open and release registration run.
    /// Opening is visible with Stop reachable before any capture handle exists, then either
    /// installs the handle or clears back to the previous state on failure.
    capture_opening: Option<OpeningCapture>,
    /// When the displayed opening began; kept through install until first PCM,
    /// release, or failure so delayed discard presses can be validated.
    capture_opening_started_at: Option<Instant>,
    stop_tail: Option<StopTail>,
    capture_ready: bool,
    #[cfg(test)]
    fixture_routes: VecDeque<Capture>,
    finalizer: Option<Sender<StopWork>>,
    finalizing: usize,
    device_release_failed: bool,
    takes: BTreeMap<String, Take>,
    recovery: RecoveryList,
    text_cache: Option<(Take, Result<String, String>)>,
    recovery_reading: Option<String>,
    startup_complete: bool,
    catalog: BTreeMap<String, Job>,
    submission_order: BTreeSet<(Option<u128>, String)>,
    history_entries: Option<Arc<[Entry]>>,
    session_statistics: Arc<utterlane_desktop::statistics::Activity>,
    managed: BTreeMap<String, ManagedStatus>,
    expiries: BTreeSet<(u64, String)>,
    import_expiries: BTreeSet<(u64, String)>,
    // Only immediate jobs for which text was explicitly not retained. Never load an expired transcript into this map.
    immediate: BTreeMap<String, String>,
    #[cfg(any(test, feature = "workspace-ui"))]
    note_results: BTreeMap<String, NoteResult>,
    session_retries: BTreeMap<String, (EngineSelection, SessionAudio)>,
    retry_policies: BTreeMap<String, RetentionPolicy>,
    reader: Sender<(JobStore, ReadRequest)>,
    archiver: Option<Sender<ArchiveWork>>,
    archive_shutdown: Arc<std::sync::OnceLock<Instant>>,
    compressing: BTreeSet<String>,
    archiving: BTreeSet<String>,
    recovery_exports: BTreeSet<String>,
    // Keys only come from an owned live handle or verified enrollment. A recovered pathname is never sufficient authority.
    release_keys: BTreeMap<String, ReleaseKey>,
    discarded_tracks: BTreeSet<String>,
    live_destinations: BTreeMap<String, TextDestination>,
    verified_plain: BTreeSet<String>,
    releasing: BTreeMap<String, usize>,
    speakers_running: BTreeSet<String>,
    completed_tx: Sender<WorkerCompletion>,
    completed_rx: Receiver<WorkerCompletion>,
    searches: BTreeMap<u64, Weak<AtomicBool>>,
    waiting: VecDeque<String>,
    pending_imports: queue::PendingImports,
    running: BTreeMap<String, JoinHandle<io::Result<transcription::JobResult>>>,
    import_runs: BTreeMap<String, transcription::ImportAttempt>,
    /// Session-only import labels live only in controller memory; retention off never writes labels to disk.
    session_speaker_labels: BTreeMap<String, Vec<local_asr::SpeakerSegment>>,
    live_jobs: BTreeSet<String>,
    background_paused: Arc<AtomicBool>,
    failures: BTreeMap<String, String>,
    helpers: Vec<JoinHandle<()>>,
    configuring: bool,
    importing: Option<ImportSelection>,
    reported_readiness: Option<UpdateReadiness>,
    #[cfg(test)]
    engine_migrations: &'static [utterlane_desktop::migration::Migration],
    #[cfg(test)]
    bundled_package_executable: Option<PathBuf>,
    #[cfg(test)]
    fixture_fail_next_start: Option<String>,
    #[cfg(test)]
    fixture_start_gate: Option<(Sender<()>, Receiver<()>)>,
    #[cfg(test)]
    fixture_ready_promotion_gate: Option<(Sender<()>, Receiver<()>)>,
    #[cfg(test)]
    fixture_failure_publication_gate: Option<(Sender<()>, Receiver<()>)>,
    #[cfg(test)]
    fixture_fail_next_release: Option<String>,
}

struct ImportSelection {
    policy: RetentionPolicy,
    engine: EngineSelection,
    retried_after_start: BTreeSet<String>,
    speaker_model: Option<PathBuf>,
}

enum Capture {
    Durable(MultiTrackTake),
    Lecture(TransientLecture),
    #[cfg(test)]
    Fixture(FixtureCapture),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpeningCapture {
    Durable,
    CaptionsOnly,
}

#[cfg(test)]
struct FixtureCapture {
    released: Sender<()>,
    drain: Receiver<()>,
    release_gate: Option<Receiver<()>>,
    ready: Option<Arc<AtomicBool>>,
    entered_finalization: Option<Sender<()>>,
    route_statuses: Option<Arc<std::sync::Mutex<Vec<InputStatus>>>>,
    sink_capture_id: Option<String>,
    live_sink: bool,
    sink: Option<utterlane_desktop::recording::PcmSink>,
}

struct StopTail {
    deadline: Instant,
    next: Option<CaptureOrigin>,
}

struct StopWork {
    capture: Capture,
    key: Option<ReleaseKey>,
    id: String,
    preferences: Option<capture_preferences::TakeSnapshot>,
    stopped_at: u64,
    discard: bool,
}

struct Stopped {
    archives: Vec<retention::compressed::PendingTrack>,
    archive_ready: bool,
    id: String,
    seal: Option<(ReleaseKey, Vec<recording::tracks::TrackOutcome>)>,
    finishing_caption: Option<String>,
    preferences: Option<capture_preferences::TakeSnapshot>,
    primary_ready: bool,
    takes: Vec<Take>,
    notices: Vec<String>,
    live_warning: Option<String>,
    discarded: bool,
}

impl StopWork {
    fn complete(self, root: &Path, tx: &Sender<WorkerCompletion>) {
        let id = self.id.clone();
        let discarded = self.discard;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.finish(root)));
        let done = result.unwrap_or_else(|_| Stopped {
            id, discarded,
            seal: None, finishing_caption: None, preferences: None,
            archives: Vec::new(), archive_ready: false, primary_ready: false, takes: vec![],
            notices: vec!["Capture finalization failed. Review the private journals on relaunch.".into()],
            live_warning: None,
        });
        let _ = tx.send(WorkerCompletion::Stopped(done));
    }

    fn finish(self, root: &Path) -> Stopped {
        let mut done = Stopped {
            archives: Vec::new(),
            archive_ready: false,
            id: self.id,
            seal: None,
            finishing_caption: None,
            preferences: self.preferences,
            primary_ready: false,
            takes: vec![],
            notices: vec![],
            live_warning: None,
            discarded: self.discard,
        };
        let outcomes = match self.capture {
            Capture::Durable(mut handle) => {
                let archives = handle.take_archives();
                if !self.discard {
                    done.archives = archives;
                } else {
                    drop(archives);
                }
                let monitor = handle.primary().and_then(|take| take.live_monitor());
                let outcomes = handle.stop();
                let take_id = done.id.clone();
                done.live_warning = match recording::read_live_warning(&root, &take_id) {
                    Ok(Some(warning)) => Some(warning),
                    Ok(None) => monitor.as_ref().and_then(|monitor| monitor.warning()),
                    Err(error) => {
                        done.notices.push(format!(
                            "Could not read the persisted live recognition warning for {take_id}: {error}"
                        ));
                        monitor.as_ref().and_then(|monitor| monitor.warning())
                    }
                };
                if let Some(snapshot) = monitor.as_ref().map(|monitor| monitor.snapshot())
                    && let Some(segment) = snapshot.latest
                    && snapshot.tentative.as_ref().is_none_or(|draft| draft.end_frame <= segment.end_frame)
                {
                    done.finishing_caption = Some(segment.text);
                }
                outcomes
            }
            Capture::Lecture(handle) => {
                if handle.stop().into_iter().any(|route| route.result.is_err()) {
                    done.notices.push("Lecture ended with a source unavailable. No audio or captions were retained.".into());
                }
                if self.discard {
                    done.notices.push("Recording discarded.".into());
                }
                return done;
            }
            #[cfg(test)]
            Capture::Fixture(mut fixture) => {
                if let Some(entered) = fixture.entered_finalization {
                    let _ = entered.send(());
                }
                let _ = fixture.drain.recv();
                if let Some(sink) = fixture.sink.take() {
                    match sink.finish() {
                        Ok(take) => {
                            done.primary_ready = take.can_export();
                            done.takes.push(take);
                        }
                        Err(error) => done.notices.push(format!(
                            "Track {} stopped: {error}. Any committed prefix remains available.",
                            done.id
                        )),
                    }
                } else if fixture.route_statuses.is_some() && let Ok(take) = recording::inspect(root, &done.id) {
                    done.takes.push(take);
                }
                let take_id = done.id.clone();
                done.live_warning = match recording::read_live_warning(&root, &take_id) {
                    Ok(warning) => warning,
                    Err(error) => {
                        done.notices.push(format!(
                            "Could not read the persisted live recognition warning for {take_id}: {error}"
                        ));
                        None
                    }
                };
                return done;
            }
        };
        if self.discard {
            for track in outcomes {
                let journal = track.journal_id;
                if let Err(error) = recording::discard(root, &journal)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    done.notices.push(format!("Could not discard route {journal}: {error}. Check Recovery for any remaining audio."));
                    if let Ok(take) = recording::inspect(root, &journal) {
                        done.takes.push(take);
                    }
                }
            }
            if done.notices.is_empty() {
                if let Some(key) = self.key && let Err(error) = release::retire_discarded(root, &key) {
                    done.notices.push(format!("Recording audio discarded; could not clear route metadata: {error}"));
                } else {
                    done.notices.push("Recording discarded.".into());
                }
            }
            return done;
        }
        if let Some(key) = self.key
            && outcomes.iter().all(|track| {
                track.metadata_error.is_none()
                    && track.result.as_ref().is_ok_and(|take| {
                        take.evidence == Evidence::Completed
                            && take.can_export()
                            && take.detail.is_none()
                    })
            })
        {
            // The archive queue must seal before it can consume release confirmations; inference can read the original journals independently.
            done.seal = Some((key, outcomes.iter().map(|track| recording::tracks::TrackOutcome {
                journal_id: track.journal_id.clone(),
                result: Ok(track.result.as_ref().unwrap().clone()),
                metadata_error: None,
            }).collect()));
        }
        for track in outcomes {
            let journal = track.journal_id;
            if let Some(error) = track.metadata_error {
                done.notices.push(format!(
                    "Track timing metadata unavailable for {journal}: {error}"
                ));
            }
            match track.result {
                Ok(take) => {
                    if journal == done.id {
                        done.primary_ready = take.can_export();
                    }
                    done.takes.push(take);
                }
                Err(error) => {
                    done.notices.push(format!(
                        "Track {journal} stopped: {error}. Any committed prefix remains available."
                    ));
                    if let Ok(take) = recording::inspect(root, &journal)
                        && take.summary.is_some()
                    {
                        done.takes.push(take);
                    }
                }
            }
        }
        if !done.takes.is_empty() && done.preferences.as_ref().is_some_and(|snapshot| {
            snapshot.retention.audio.is_some()
                && snapshot.retention.audio_format == retention::AudioFormat::M4aAacLc
        }) {
            match retention::begin_compressed_audio(root, &done.id, self.stopped_at) {
                Ok(()) => done.archive_ready = true,
                Err(error) => done.notices.push(format!(
                    "Could not initialize live History audio: {error}. Recoverable WAV parts kept."
                )),
            }
        }
        done
    }
}

// Only an actual publisher has a sender. UI actions must never count as proof that archive bytes or speaker annotations were committed.
enum WorkerCompletion {
    Stopped(Stopped),
    RecoveryRead {
        take: Take,
        text: Option<Result<String, String>>,
        #[cfg(any(test, feature = "workspace-ui"))]
        description: Option<String>,
    },
    RecoveryExport { take: Take, observed: Take, destination: PathBuf, result: io::Result<()> },
    Archive(String, history::ArchiveReport),
    Compressed(String, history::ArchiveReport),
    Speakers(String, io::Result<Vec<(u64, u64, Option<u8>, String)>>),
    RetrySpeakers(String, SpeakerRequest),
    ImportMeeting {
        id: String,
        result: io::Result<transcription::ImportSpeakerLabels>,
        retry: Option<ImportLabelWork>,
        still_enabled: bool,
    },
    ImportRelabel { previous: String, fresh: Job },
    Release(ReleaseKey, io::Result<Progress>, Option<String>, bool),
    Sealed(ReleaseKey, io::Result<()>),
    Expired(String, io::Result<()>),
    #[cfg(any(test, feature = "workspace-ui"))]
    TranscriptDeleted(String, io::Result<()>),
    #[cfg(any(test, feature = "workspace-ui"))]
    HistoryDeleted {
        id: String,
        scope: HistoryDeleteScope,
        result: io::Result<()>,
    },
}

enum ArchiveWork {
    #[cfg(test)]
    FixtureGate(Sender<()>, Receiver<()>),
    ExportRecovery { take: Take, destination: PathBuf },
    Publish { job: String, take: String },
    Seal(ReleaseKey, Vec<recording::tracks::TrackOutcome>),
    Release(JobStore, ReleaseKey, Vec<Confirmation>, Option<String>),
    Flush(Sender<()>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextDestination {
    Queue,
    Notebook,
    Directed,
}

// A possible parent is used only to *restrict* access while work is running. Authority to remove a journal comes exclusively from the storage layer's validated receipt.
fn possible_group(journal: &str) -> &str {
    journal
        .strip_prefix("aux-")
        .and_then(|rest| rest.split_once('-'))
        .filter(|(ordinal, _)| ordinal.parse::<u16>().is_ok())
        .map_or(journal, |(_, group)| group)
}

impl Capture {
    fn release_devices(&self) -> io::Result<()> {
        match self {
            Self::Durable(t) => t.release_devices(),
            Self::Lecture(t) => t.release_devices(),
            #[cfg(test)]
            Self::Fixture(fixture) => {
                let _ = fixture.released.send(());
                if let Some(gate) = &fixture.release_gate {
                    let _ = gate.recv();
                }
                Ok(())
            }
        }
    }
    fn status(&self) -> InputStatus {
        match self {
            Self::Durable(t) => t.status(),
            Self::Lecture(t) => t.status(),
            #[cfg(test)]
            Self::Fixture(fixture) => {
                if let Some(routes) = &fixture.route_statuses {
                    utterlane_audio_input::group_status(routes.lock().unwrap().iter().cloned().map(|status| (status, None)))
                } else if fixture.ready.as_ref().is_none_or(|ready| ready.load(Ordering::Acquire)) {
                    InputStatus::Ready
                } else {
                    InputStatus::Starting
                }
            }
        }
    }

    fn has_failed_route(&self) -> bool {
        match self {
            Self::Durable(take) => take.has_failed_route(),
            Self::Lecture(take) => take.has_failed_route(),
            #[cfg(test)]
            Self::Fixture(fixture) => fixture.route_statuses.as_ref().is_some_and(|routes| {
                routes.lock().unwrap().iter().any(|status| matches!(status, InputStatus::Failed(_)))
            }),
        }
    }

    fn has_accepted_audio(&self) -> bool {
        match self {
            Self::Durable(take) => take.has_accepted_audio(),
            Self::Lecture(take) => take.has_accepted_audio(),
            #[cfg(test)]
            Self::Fixture(..) => false,
        }
    }
    fn live_monitor(&self) -> Option<utterlane_desktop::live::LiveMonitor> {
        match self {
            Self::Durable(take) => take.primary()?.live_monitor(),
            _ => None,
        }
    }

    fn caption(&self) -> Option<(String, String)> {
        match self {
            #[cfg(test)]
            Self::Fixture(..) => None,
            Self::Durable(_) => Some(live_view(&self.live_monitor()?.snapshot())),
            Self::Lecture(t) => {
                let view = t.caption();
                let status = match view.phase {
                    None => "Captions unavailable · no speech model selected",
                    Some(LivePhase::Failed) => "Live captions unavailable",
                    Some(LivePhase::Preparing) => "Preparing live captions",
                    Some(LivePhase::Stopped) => "Live captions stopped",
                    _ => "Live captions · not retained",
                };
                Some((view.text, status.into()))
            }
        }
    }
    fn awareness(&self) -> RecordingAwareness {
        match self {
            Self::Durable(t) => t.awareness(),
            Self::Lecture(t) => t.awareness(),
            #[cfg(test)]
            Self::Fixture(..) => Default::default(),
        }
    }
    fn take_hourly_reminder(&mut self, enabled: bool) -> Option<u64> {
        match self {
            Self::Durable(t) => t.take_hourly_reminder(enabled),
            Self::Lecture(t) => t.take_hourly_reminder(enabled),
            #[cfg(test)]
            Self::Fixture(..) => None,
        }
    }
}

fn publish_meter(last: &mut RecordingAwareness, next: RecordingAwareness, ui: &Sender<Update>) {
    let changed = last.levels != next.levels || last.warning != next.warning
        || (cfg!(any(test, feature = "workspace-ui")) && last.sequence != next.sequence);
    if changed {
        let _ = ui.send(Update::Meter {
            levels: next.levels.clone(),
            #[cfg(any(test, feature = "workspace-ui"))]
            sequence: next.sequence,
            warning: next.warning.map(|w| w.message().into()),
        });
        *last = next;
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    #[test]
    fn private_take_does_not_send_home_caption_or_copy_and_earlier_home_ticket_remains_bound() {
        let (ui, events) = mpsc::channel();
        let mut delivery = TakeDelivery::default();
        delivery.started("a", "Agentic", CaptureOrigin::Home, true, true, &ui);
        delivery.caption(("at home".into(), "".into()), &ui);
        assert!(
            events
                .try_iter()
                .any(|u| matches!(u, Update::Live(text, _) if text == "at home"))
        );
        for (origin, mode) in [
            (CaptureOrigin::Hud, "Dictation"),
            (CaptureOrigin::Shortcut, "Agentic"),
            (CaptureOrigin::Home, "Meeting"),
            (CaptureOrigin::Home, "Notes"),
        ] {
            delivery.started("b", mode, origin, false, origin != CaptureOrigin::Shortcut, &ui);
            delivery.caption(("local caption".into(), "".into()), &ui);
            delivery.finished("take-b", "private final".into(), &ui, |_| {
                panic!("private clipboard write")
            });
            let mut saw_caption = false;
            for update in events.try_iter() {
                match update {
                    Update::HudLive(text, _) if text == "local caption" => saw_caption = true,
                    Update::Live(..) | Update::HomeFinal { .. } => {
                        panic!("private take reached Home")
                    }
                    _ => (),
                }
            }
            assert!(saw_caption);
        }
        delivery.finished("take-a", "home\r\nfinal\n".into(), &ui, |value| {
            assert_eq!(value, "home\r\nfinal\n");
            Err(io::Error::other("clipboard busy"))
        });
        delivery.finished("take-a", "home\r\nfinal\n".into(), &ui, |_| {
            panic!("duplicate write")
        });
        let events: Vec<_> = events.try_iter().collect();
        assert!(
            matches!(&events[..], [Update::HomeFinal { id, text, copied:false }] if id == "take-a" && text == "home\r\nfinal\n")
        );
    }

    #[test]
    fn unchanged_meter_is_silent_and_stop_clears_warning_and_levels() {
        let (ui, events) = mpsc::channel();
        let mut last = RecordingAwareness::default();
        let measured = RecordingAwareness {
            levels: vec![9, 50],
            sequence: 2,
            warning: Some(recording::RecordingWarning::NoWords),
        };
        publish_meter(&mut last, measured.clone(), &ui);
        publish_meter(&mut last, measured, &ui);
        publish_meter(&mut last, RecordingAwareness::default(), &ui);
        let events: Vec<_> = events.try_iter().collect();
        assert!(
            matches!(&events[..], [Update::Meter{levels,sequence:2,warning:Some(_) },Update::Meter { levels:cleared, sequence:0, warning:None }] if levels == &[9,50] && cleared.is_empty())
        );
    }
}

impl Service {
    fn root(&self) -> &Path {
        &self.workspace.root
    }
    fn send(&self, update: Update) {
        let _ = self.ui.send(update);
    }
    fn notice(&self, text: impl ToString) {
        self.send(Update::Notice(text.to_string()));
    }
    fn startup(&mut self) {
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            let root = self.root().to_owned();
            let ui = self.ui.clone();
            self.helpers.push(thread::spawn(move || {
                let _ = ui.send(Update::ArchiveCapability(retention::compressed::qualify(&root)));
            }));
        }
        let root = self.root().to_owned();
        let ui = self.ui.clone();
        self.helpers.push(thread::spawn(move || {
            if let Err(error) = notes::resume_retry_cleanup(&root) {
                let _ = ui.send(Update::Notice(format!("Could not finish cleanup of confirmed Notes retry files: {error}")));
            }
        }));
        // Neither a broken settings file nor failure to open the optional job store may hide an interrupted journal.
        match recording::discover(self.root()) {
            Ok(takes) => self.takes = takes.into_iter().map(|t| (t.id.clone(), t)).collect(),
            Err(e) => self.notice(format!("Could not inspect recovery journals: {e}")),
        }
        match fs::File::open(self.root().join("deferred-takes.json")) {
            Ok(file) => match serde_json::from_reader(file) {
                Ok(ids) => self.recovery.deferred = ids,
                Err(e) => self.notice(format!(
                    "Could not read deferred choices: {e}. Journals are retained."
                )),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => self.notice(e),
        }
        match JobStore::open(self.root()) {
            Ok(store) => {
                self.jobs = Some(store.clone().with_cancellation(self.recognition.clone()));
                match store.scan() {
                    Ok(listing) => {
                        for job in listing.jobs {
                            self.remember_job(job);
                        }
                        self.import_expiries.extend(listing.import_expiries.into_iter()
                            .filter(|(_, id)| !self.catalog.contains_key(id)));
                        if let Some((id, reason)) = listing.unavailable.first() {
                            self.notice(format!("{} job receipts unavailable, including {id}: {reason}. Other results remain accessible.",listing.unavailable.len()));
                        }
                    }
                    Err(e) => self.notice(format!("Could not read all jobs: {e}")),
                }
                match retention::independent_audio_jobs(self.root()) {
                    Ok(ids) => for id in ids { self.refresh_assets(&id,history::now()); },
                    Err(e) => self.notice(format!("Could not inspect independent audio archives: {e}")),
                }
            }
            Err(e) => self.notice(format!("Transcription queue unavailable: {e}")),
        }
        match release::scan_pending(self.root()) {
            Ok(pending) => {
                if pending.unavailable != 0 {
                    self.notice(format!(
                        "Could not verify pending journal releases: {} unavailable. Their recovery data was retained.",
                        pending.unavailable
                    ));
                }
                for key in pending.keys {
                    let job = format!("take-{}", key.take_id());
                    self.release_keys.insert(job.clone(), key);
                }
            }
            Err(e) => self.notice(format!(
                "Could not verify pending journal releases: {e}. Recovery remains available."
            )),
        }
        if let Some(store) = self.jobs.clone() {
            for id in self.catalog.keys().cloned().collect::<Vec<_>>() {
                if let Err(error) = self.resume_speaker_intent(&store, &id) {
                    self.notice(format!("Could not restore a speaker label request for {id}: {error}"));
                }
            }
        }
        // Schedule terminal speaker receipts first: a generic resume could otherwise purge the plan that acknowledges a pending marker.
        for id in self.release_keys.keys().cloned().collect::<Vec<_>>() {
            self.advance_release(&id, vec![]);
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            let prepared: Vec<_> = self.catalog.values()
                .filter_map(|job| self.note_source(&job.id).map(|take| (job.id.clone(), take)))
                .collect();
            for (id, take) in prepared {
                self.refresh_note_result(&id, &take);
            }
        }
        self.publish_catalog();
        self.expire_payloads(self.managed.keys().cloned().collect(), history::now());
        self.publish_recovery();
        match Settings::load(self.root()) {
            Ok(settings) => {
                self.settings = settings;
                local_asr::resident::select(self.settings.engine.is_none().then(|| self.settings.model.clone()).flatten());
                local_asr::resident::set_idle_minutes(self.settings.speech_model_idle());
                self.writable = true;
            }
            Err(e) => self.notice(format!(
                "Preferences unreadable; leaving them untouched. Recovery remains available. {e}"
            )),
        }
        if self.jobs.is_some() {
            let pending_versions: Vec<Job> = self
                .catalog
                .values()
                .filter(|job| {
                    job.audio_parent.is_some()
                        && job.status == JobStatus::Pending
                        && !job.import_cancelled
                })
                .cloned()
                .collect();
            for job in pending_versions {
                if let Err(error) =
                    self.queue_job_with_meeting(job.clone(), &job.selection, true, None)
                {
                    let root_id = job.audio_parent.clone().unwrap_or_else(|| job.id.clone());
                    self.fail_retranscription(&job.id, &root_id, error.to_string());
                }
            }
        }
        if !self.settings.onboarding_complete {
            self.send(Update::Guide);
        }
        self.publish_options();
        self.send(Update::NotesSettings(self.settings.notes.clone()));
        self.publish_recovery();
        if let Err(e) = self.refresh_inputs() {
            self.notice(e);
        }
        self.publish_capture();
        self.sync_update_readiness();
        self.send(Update::Ready);
    }
    fn update_readiness(&self) -> UpdateReadiness {
        use UpdateBusyReason::*;
        let reason = if self.capture.is_some() || self.releasing_input || self.stop_tail.is_some() {
            Some(Recording)
        } else if self.finalizing != 0
            || !self.live_jobs.is_empty()
            || !self.archiving.is_empty()
            || !self.releasing.is_empty()
            || !self.release_keys.is_empty()
        {
            Some(Finalization)
        } else if self.label_worker.is_some()
            || !self.label_queue.is_empty()
            || !self.job_speakers.is_empty()
            || !self.speakers_running.is_empty()
        {
            Some(Speaker)
        } else if self.importing.is_some()
            || !self.running.is_empty()
            || !self.waiting.is_empty()
            || !self.import_runs.is_empty()
            || !self.pending_imports.is_empty()
        {
            Some(Import)
        } else {
            None
        };
        UpdateReadiness {
            busy: reason.is_some(),
            reason,
        }
    }
    fn sync_update_readiness(&mut self) {
        let readiness = self.update_readiness();
        if self.reported_readiness.as_ref() != Some(&readiness) {
            self.reported_readiness = Some(readiness);
            self.send(Update::UpdateReadiness(readiness));
        }
    }
    fn selection(&self) -> Option<EngineSelection> {
        if !self.writable || self.jobs.is_none() {
            return None;
        }
        Some(EngineSelection {
            executable: self.settings.speech_engine()?,
            model: self.settings.model.clone()?,
            language: self.settings.recognition_language.clone(),
            resources: self.settings.decode_resources(),
        })
    }
    fn configure_speech(&mut self, paths: SpeechPaths, change: SpeechChange) -> io::Result<()> {
        let model_selection = matches!(change, SpeechChange::Model);
        if self.configuring || !self.writable {
            #[cfg(any(test, feature = "workspace-ui"))]
            self.speech_selection_finished(model_selection, false);
            return Err(problem("Speech selection unavailable or already in progress."));
        }
        self.notice("Checking the local CrispASR selection…");
        self.configuring = true;
        let tx = self.tx.clone();
        let cancellation = self.recognition.clone();
        self.helpers.push(thread::spawn(move || {
            // Validate the requested file even if missing. A missing unchanged counterpart must not make setup impossible to repair one choice at a time.
            let engine = paths.engine.clone().or_else(local_asr::active_executable)
                .filter(|path| !matches!(change, SpeechChange::Model) || path.is_file());
            let model = paths.staged_model.as_deref().or(paths.model.as_deref())
                .filter(|path| !matches!(change, SpeechChange::Engine) || path.is_file());
            #[cfg(any(test, feature = "workspace-ui"))]
            let pair_checked = engine.is_some() && model.is_some();
            let result = if engine.is_none() && matches!(change, SpeechChange::Engine) {
                Err(problem("Bundled CrispASR is unavailable. The current engine selection was kept."))
            } else {
                match (engine, model) {
                    (Some(executable), Some(model)) => {
                        local_asr::CrispAsr::new_with_cancellation(executable, model, cancellation).map(drop)
                    }
                    (Some(executable), None) => local_asr::validate_executable(&executable).map(drop),
                    (None, Some(model)) => local_asr::validate_model_file(model),
                    (None, None) => Ok(()),
                }.map_err(io::Error::other)
            };
            let _ = tx.send(Request::SpeechConfigured {
                result: result.map(|_| paths),
                model_selection,
                #[cfg(any(test, feature = "workspace-ui"))]
                pair_checked,
            });
        }));
        Ok(())
    }

    fn save_speech(&mut self, paths: SpeechPaths) -> io::Result<()> {
        let installed = if let Some(staged) = paths.staged_model {
            let destination = paths.model.as_ref().ok_or_else(|| problem("Missing copied model destination."))?;
            staged.persist_noclobber(destination).map_err(|error| error.error)?;
            Some(destination.clone())
        } else {
            None
        };
        let mut next = self.settings.clone();
        next.engine = paths.engine;
        next.model = paths.model;
        if let Err(error) = self.save(next) {
            // Reclaim the staged copy only when the on-disk settings do not refer to it.
            if let Some(path) = installed
                && Settings::load(self.root()).is_ok_and(|saved| saved.model.as_ref() != Some(&path))
            {
                let _ = std::fs::remove_file(path);
            }
            return Err(error);
        }
        self.notice(match self.recording_setup(self.settings.speech_engine().as_deref()) {
            None => "Speech engine and model selected for future recognition.",
            Some(RecordingSetup::ChooseModel) => "Speech engine selected. Choose a speech model in Models.",
            Some(problem) => problem.message(),
        });
        Ok(())
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn speech_selection_finished(&self, model_selection: bool, applied: bool) {
        self.send(if model_selection {
            Update::SpeechModelSelectionFinished { applied }
        } else {
            Update::SpeechEngineSelectionFinished { applied }
        });
    }

    fn store(&self) -> io::Result<&JobStore> {
        self.jobs
            .as_ref()
            .ok_or_else(|| problem("Local job store unavailable."))
    }
    fn publish_options(&self) {
        self.send(Update::Options {
            writable: self.writable,
            engine: self.settings.engine.clone(),
            model: self.settings.model.clone(),
            mic: self.settings.microphone.clone(),
            history: self.settings.keep_history,
            job_store: self.jobs.is_some(),
            vocabulary: self.settings.vocabulary.clone(),
        });
        self.send(Update::RetentionPolicy(
            self.settings.retention_policy(),
        ));
        self.send(Update::EngineSummary(EngineSummary::active(
            self.settings.engine.as_deref(),
        )));
        self.publish_capture_preferences();
    }
    fn save(&mut self, next: Settings) -> io::Result<()> {
        if !self.writable {
            return Err(problem(
                "Preferences cannot be changed until the existing settings file is readable.",
            ));
        }
        let sync_warning = next.save_with_sync_warning(self.root())?;
        if next.discard_key != self.settings.discard_key && self.capture.is_some() {
            // Retire all presses and confirmations made under the previous binding.
            self.capture_generation = self.capture_generation.wrapping_add(1);
        }
        if self.settings.engine != next.engine || self.settings.model != next.model {
            local_asr::resident::select(next.engine.is_none().then(|| next.model.clone()).flatten());
        }
        self.settings = next;
        local_asr::resident::set_idle_minutes(self.settings.speech_model_idle());
        self.publish_options();
        self.publish_capture();
        self.publish_recovery();
        #[cfg(any(test, feature = "workspace-ui"))]
        self.send(Update::SettingsSyncWarning(sync_warning.is_some()));
        #[cfg(not(any(test, feature = "workspace-ui")))]
        if sync_warning.is_some() {
            self.notice("Preferences are published. Their survival after a power failure could not be confirmed.");
        }
        Ok(())
    }

    fn save_correction(
        &mut self,
        original: Option<&(String, String)>,
        heard: &str,
        written: &str,
    ) -> io::Result<()> {
        let (heard, written) = (heard.trim(), written.trim());
        if heard.is_empty() || written.is_empty() {
            return Err(problem("Enter both the heard phrase and its replacement."));
        }
        let mut next = self.settings.clone();
        // The saved pair identifies the original rule independent of row position, and prevents replacing a rule whose value changed since editing began.
        let position = original.map(|rule| {
            next.vocabulary.iter().position(|saved| saved == rule)
                .ok_or_else(|| problem("The original correction has changed."))
        }).transpose()?;
        let normalized = heard.to_lowercase();
        if next.vocabulary.iter().enumerate().any(|(index, (old, _))| {
            Some(index) != position && old.to_lowercase() == normalized
        }) {
            return Err(problem("This phrase already has a correction."));
        }
        let replacement = (heard.into(), written.into());
        if let Some(position) = position {
            next.vocabulary[position] = replacement;
        } else {
            next.vocabulary.push(replacement);
        }
        Vocabulary::new(&next.vocabulary).map_err(io::Error::other)?;
        self.save(next)
    }

    fn refresh_inputs(&mut self) -> io::Result<()> {
        let enabled = self.writable
            && (self.settings.keep_history || self.settings.keep_audio || self.mode == "Lecture");
        let found = if enabled {
            (self.list_inputs)()
        } else {
            Ok(vec![])
        };
        let outputs = if enabled {
            (self.list_playback)()
        } else {
            Ok(vec![])
        };
        self.inputs = found.as_ref().cloned().unwrap_or_default();
        self.playback = outputs.as_ref().cloned().unwrap_or_default();
        self.send(Update::Inputs(self.inputs.clone()));
        self.publish_capture_preferences();
        self.publish_capture();
        if let Err(e) = outputs {
            self.notice(format!("Playback device discovery unavailable: {e}"));
        }
        found.map(|_| ())
    }
    fn can_start(&self) -> bool {
        // Start can open setup when capture prerequisites are missing. It cannot interrupt another input epoch.
        self.finalizing < 4
            && !self.device_release_failed
            && self.capture.is_none()
            && self.capture_opening.is_none()
            && !self.releasing_input
    }
    fn capture_storage_authorized(&self) -> bool {
        self.writable && (self.settings.keep_history || self.settings.keep_audio || self.mode == "Lecture")
    }
    fn require_recording_setup(&self, setup: RecordingSetup, origin: CaptureOrigin) {
        #[cfg(any(test, feature = "workspace-ui"))]
        self.send(Update::RecordingSetupRequired { setup, origin });
        #[cfg(not(any(test, feature = "workspace-ui")))]
        {
            let _ = origin;
            self.notice(setup.message());
        }
    }
    fn recording_setup(&self, engine: Option<&Path>) -> Option<RecordingSetup> {
        match self.settings.model.as_deref() {
            None => Some(RecordingSetup::ChooseModel),
            Some(path) if !path.is_file() => Some(RecordingSetup::ModelUnavailable),
            Some(_) if !engine.is_some_and(Path::is_file) => Some(RecordingSetup::EngineUnavailable),
            Some(_) => None,
        }
    }
    fn begin_capture_opening(&mut self, kind: OpeningCapture) {
        debug_assert!(self.capture.is_none());
        debug_assert!(self.capture_opening.is_none());
        // Publish the generation before blocking preparation so Stop and Cancel
        // target the same take once it exists and stale confirmations cannot leak.
        self.capture_generation = self.capture_generation.wrapping_add(1);
        self.capture_opening = Some(kind);
        self.capture_opening_started_at = Some(Instant::now());
        self.publish_capture();
    }

    fn install_capture(&mut self, id: String, capture: Capture) {
        debug_assert!(self.capture_opening.is_some());
        // The opening publication already carries the same inactive opening
        // status, Stop availability and generation; only the first accepted
        // block changes the published state to active.
        self.capture_opening = None;
        self.capture = Some((id, capture));
    }

    fn discard_capture_opening(&mut self) {
        if self.capture_opening.take().is_some() {
            self.capture_opening_started_at = None;
            #[cfg(test)]
            if let Some((entered, release)) = self.fixture_failure_publication_gate.take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
            // Settle stop intents after all cleanup and immediately before publishing
            // the failed idle state, so a command queued during cleanup cannot restart.
            self.settle_queued_opening_failure_requests();
            self.publish_capture();
        }
    }

    fn take_queued_requests(&self) -> Vec<Request> {
        let Some(inbox) = &self.inbox else {
            return Vec::new();
        };
        let mut requests = Vec::new();
        loop {
            match inbox.try_recv() {
                Ok(request) => requests.push(request),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        requests
    }

    /// Consume the stop-expressing global commands queued while the opening UI
    /// was visible, then defer every other queued command until after the
    /// failure state is published. Draining immediately before publication
    /// ensures a fresh Toggle sent after failure is observed retains its normal
    /// Start meaning.
    fn settle_queued_opening_failure_requests(&mut self) {
        for request in self.take_queued_requests() {
            match request {
                Request::Toggle | Request::Notes => {}
                request => self.deferred_requests.push_back(request),
            }
        }
    }

    /// Absorb requests queued while an opening capture is still inactive.
    /// Returns true when Quit must stop the service loop.
    fn drain_opening_inbox(&mut self) -> bool {
        loop {
            let request = {
                let Some(inbox) = &self.inbox else { break };
                match inbox.try_recv() {
                    Ok(request) => request,
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            };
            if matches!(request, Request::Quit) {
                return true;
            }
            if let Err(e) = self.handle(request) {
                self.notice(e);
            }
            self.sync_update_readiness();
            if self.capture.is_none() || self.capture_ready {
                break;
            }
        }
        false
    }

    fn publish_capture(&self) {
        let opening = self.capture_opening.is_some();
        let lecture_capture = self.capture_opening == Some(OpeningCapture::CaptionsOnly)
            || matches!(&self.capture, Some((_, Capture::Lecture(_))));
        let (status, _ready_to_capture) = if self.device_release_failed {
            ("Native input release is unconfirmed. Restart before recording again.".into(), false)
        } else if self.releasing_input {
            ("Releasing audio input…".into(), false)
        } else if self.stop_tail.is_some() {
            ("Recording · finishing capture…".into(), false)
        } else if self.finalizing >= 4 {
            ("Finishing four previous takes. Start will be available when one finishes.".into(), false)
        } else if lecture_capture {
            let status = if self.capture_ready {
                "Live Lecture · no audio or captions retained"
            } else {
                "Opening Lecture sources · no audio or captions retained"
            };
            (status.into(), false)
        } else if opening {
            ("Opening sources; awaiting first saved audio block".into(), false)
        } else if self.capture.is_none() && !self.capture_storage_authorized() {
            ("Capture unavailable: this recorder requires explicit local storage".into(), false)
        } else {
            self.route_status()
        };
        let can_start = self.can_start();
        let stop_available = self.capture.is_some() || opening;
        self.send(Update::Capture {
            can_edit_notes: self.writable && self.capture.is_none() && !opening,
            mode: self.mode.clone(),
            active: self.capture_ready,
            #[cfg(any(test, feature = "workspace-ui"))]
            can_stop: stop_available,
            can_start,
            #[cfg(any(test, feature = "workspace-ui"))]
            ready_to_capture: _ready_to_capture,
            status,
        });
        #[cfg(any(test, feature = "workspace-ui"))]
        self.send(Update::CaptureGeneration(stop_available.then_some(self.capture_generation)));
        #[cfg(all(target_os = "linux", feature = "workspace-ui"))]
        self.send(Update::GnomeHudCapture {
            generation: self.capture_generation,
            active: self.capture_ready,
            has_take: stop_available,
            can_start,
            stop_tail: self.stop_tail.is_some(),
        });
    }

    fn start_live_speaker_session(
        &self,
        take_id: &str,
        model: PathBuf,
    ) -> Option<(CaptureSpeakers, LiveSpeakerResult)> {
        #[cfg(test)]
        if self.speaker_unavailable {
            return None;
        }
        #[cfg(test)]
        if let Some(factory) = self.speaker_factory.clone() {
            return CaptureSpeakers::start_segment_with_factory(
                take_id,
                model,
                0,
                factory,
                Duration::from_secs(2),
            );
        }
        CaptureSpeakers::start_segment(take_id, model, 0)
    }

    fn set_active_speaker_notice(&mut self, job: &str, notice: impl Into<String>) {
        self.active_speaker_notice = Some((job.to_owned(), notice.into()));
    }

    /// A live mode change applies from this instant without restarting the
    /// capture. The start-time TakeSnapshot keeps the frozen routes, language,
    /// retention and delivery destination for this take.
    fn change_mode_live(&mut self, mode: String) -> io::Result<()> {
        let previous = std::mem::replace(&mut self.mode, mode);
        let was_meeting = previous == "Meeting";
        let now_meeting = self.mode == "Meeting";
        let active = self
            .capture
            .as_ref()
            .map(|(id, _)| format!("take-{id}"));
        if was_meeting && !now_meeting {
            if let Some(job) = active.as_deref() {
                self.clear_active_speaker_notice(job);
            }
            let cutoff_ms = match self.capture.as_mut() {
                Some((_, Capture::Durable(handle))) => {
                    handle.end_live_speakers_at_current().unwrap_or(0)
                }
                #[cfg(test)]
                Some((_, Capture::Fixture(fixture))) => fixture.sink.as_mut().map_or(0, |sink| {
                    sink.fixture_end_live_speakers_at_current()
                }),
                _ => 0,
            };
            if let Some(job) = active.as_deref()
                && let Some(request) = self.job_speakers.remove(job)
            {
                let replacement = request.leave_meeting(cutoff_ms);
                self.job_speakers.insert(job.to_owned(), replacement);
            }
        }
        if !was_meeting && now_meeting {
            let (labels_automatic, one_speaker, model) = self
                .active_preferences
                .as_ref()
                .map_or((false, false, None), |preferences| {
                    (
                        preferences.meeting_speaker_labels && !preferences.meeting_one_speaker,
                        preferences.meeting_one_speaker,
                        preferences.speaker_model.clone(),
                    )
                });
            if labels_automatic {
                if let Some(model) = model {
                    if let Some(take_id) = self.capture.as_ref().map(|(id, _)| id.clone()) {
                        let job = format!("take-{take_id}");
                        match self.start_live_speaker_session(&take_id, model.clone()) {
                            Some((capture, mut result)) => {
                                let attached = match self.capture.as_mut() {
                                    Some((_, Capture::Durable(handle))) => handle
                                        .attach_live_speakers_at_current(capture, &mut result)
                                        .ok(),
                                    #[cfg(test)]
                                    Some((_, Capture::Fixture(fixture))) if fixture.sink.is_some() => {
                                        Some(
                                            fixture
                                                .sink
                                                .as_mut()
                                                .expect("checked fixture sink")
                                                .fixture_attach_live_speakers_at_current(
                                                    capture,
                                                    &mut result,
                                                ),
                                        )
                                    }
                                    Some(_) => {
                                        drop(capture);
                                        Some(0)
                                    }
                                    None => {
                                        drop(capture);
                                        None
                                    }
                                };
                                if let Some(origin_ms) = attached {
                                    let notice = format!(
                                        "Speaker labels from {} — earlier words stay unlabelled",
                                        speaker_offset(origin_ms)
                                    );
                                    self.active_speaker_notice = None;
                                    let existing = self.job_speakers.remove(&job);
                                    let track = match existing {
                                        Some(SpeakerRequest::Segmented { mut track }) => {
                                            track.push(origin_ms, result, notice);
                                            track
                                        }
                                        Some(_) => LiveSpeakerTrack::new(origin_ms, result, notice),
                                        None => LiveSpeakerTrack::new(origin_ms, result, notice),
                                    };
                                    self.job_speakers
                                        .insert(job, SpeakerRequest::Segmented { track });
                                } else {
                                    result.request_cancel();
                                    self.set_active_speaker_notice(
                                        &job,
                                        "Speaker labels unavailable — plain transcription continues",
                                    );
                                }
                            }
                            None => self.set_active_speaker_notice(
                                &job,
                                "Speaker labels unavailable — plain transcription continues",
                            ),
                        }
                    }
                } else if let Some(job) = active.as_deref() {
                    self.set_active_speaker_notice(
                        job,
                        "Speaker labels unavailable — no speaker model selected. Plain transcription continues.",
                    );
                }
            } else if one_speaker {
                if let Some(job) = active.as_deref() {
                    self.set_active_speaker_notice(
                        job,
                        "One speaker applies to new Meeting recordings — earlier words stay unlabelled.",
                    );
                }
            } else if let Some(job) = active.as_deref() {
                self.clear_active_speaker_notice(job);
            }
        }
        self.publish_capture();
        Ok(())
    }

    fn clear_active_speaker_notice(&mut self, job: &str) {
        if self
            .active_speaker_notice
            .as_ref()
            .is_some_and(|(key, _)| key == job)
        {
            self.active_speaker_notice = None;
        }
    }
    fn busy(&self, job: &str) -> bool {
        self.running.contains_key(job)
            || self.waiting.iter().any(|id| id == job)
            || self.archiving.contains(job)
            || self.releasing.contains_key(job)
            || self.speakers_running.contains(job)
    }

    fn journal_busy(&self, id: &str) -> bool {
        self.recovery_exports.contains(id)
            || self.recovery_reading.as_deref() == Some(id)
            || self.compressing.contains(&format!("take-{}", possible_group(id)))
            || self.busy(&format!("take-{id}"))
            || self.busy(&format!("take-{}", possible_group(id)))
    }
    fn remember_job(&mut self, job: Job) {
        if !self.catalog.contains_key(&job.id) {
            self.submission_order
                .insert((history::submission_nanos(self.root(), &job), job.id.clone()));
        }
        if job.status == JobStatus::Completed
            || (job.status == JobStatus::DamagedResult && job.source.is_import())
        {
            self.refresh_assets(&job.id, history::now());
        }
        if job.source.is_import() {
            self.refresh_import_expiry(&job.id, history::now());
        }
        self.history_entries = None;
        self.catalog.insert(job.id.clone(), job);
    }

    fn resume_speaker_intent(&mut self, store: &JobStore, id: &str) -> io::Result<()> {
        let Some(intent) = store.speaker_intent(id)? else { return Ok(()) };
        if matches!(intent, SpeakerIntent::Release | SpeakerIntent::LiveAttempt) {
            // The live evidence belonged to the preceding process. Retire the optional attempt without another speech decode.
            return self.finish_speaker_request(id);
        }
        let job = &self.catalog[id];
        if job.status == JobStatus::Completed {
            if let SpeakerIntent::Automatic(_) = &intent
                && store.import_relabel_parent(id)?.is_none()
            {
                self.notice(format!(
                    "Optional speaker labels unavailable for {id}: automatic live speaker labeling had no timed evidence. Plain transcription is independent."
                ));
                self.finish_speaker_request(id)?;
                return Ok(());
            }
            if store.result(id)?.is_some() && self.speakers_running.insert(id.to_owned())
                && let Some(request) = SpeakerRequest::from_intent(intent)
            {
                self.label_queue.push_back(LabelWork::Take { id: id.to_owned(), request });
            }
        } else if job.status == JobStatus::Pending && !job.import_cancelled
            && store.import_relabel_model(id)?.is_some()
        {
            let selection = job.selection.clone();
            self.queue(job.clone(), &selection)?;
        }
        Ok(())
    }

    fn enqueue_label_request(&mut self, id: &str, request: SpeakerRequest) -> io::Result<()> {
        if !self.speakers_running.contains(id) {
            let store = self.store()?;
            if matches!(store.speaker_intent(id)?, Some(SpeakerIntent::Release)) {
                return Err(problem("The previous speaker request is finishing its release confirmation."));
            }
            store.save_speaker_intent(id, &request.intent())?;
            self.speakers_running.insert(id.to_owned());
            self.label_queue.push_back(LabelWork::Take { id: id.to_owned(), request });
        }
        Ok(())
    }

    fn refresh_assets(&mut self, id: &str, now: u64) -> bool {
        if let Some(old) = self.managed.remove(id)
            && let Some(end) = old.next_expiry
        {
            self.expiries.remove(&(end, id.to_owned()));
        }
        let (status, text_was_disabled) = match retention::status_with_consent(self.root(), id, now) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return false, // Existing unversioned result: no authority to expire it.
            Err(e) => {
                self.notice(format!("Retention information unavailable for {id}: {e}"));
                Default::default()
            }
        };
        if let Some(end) = status.next_expiry {
            self.expiries.insert((end, id.to_owned()));
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        let status = ManagedStatus { assets: status, text_was_disabled };
        self.managed.insert(id.to_owned(), status);
        text_was_disabled
    }

    fn expire_payloads(&mut self, ids: Vec<String>, now: u64) {
        if ids.is_empty() {
            return;
        }
        let root = self.root().to_owned();
        let completed = self.completed_tx.clone();
        self.helpers.push(thread::spawn(move || {
            for id in ids {
                let result = retention::expire(&root, &id, now);
                // Refresh and republish from the controller only after the physical cleanup result is known, including errors that leave `audio-expired` behind.
                if completed.send(WorkerCompletion::Expired(id, result)).is_err() {
                    break;
                }
            }
        }));
    }

    fn expire_due(&mut self) {
        let now = history::now();
        while self.import_expiries.first().is_some_and(|(end, _)| *end <= now) {
            let (_, id) = self.import_expiries.pop_first().unwrap();
            self.refresh_import_expiry(&id, now);
        }
        let mut due = vec![];
        while self.expiries.first().is_some_and(|(end, _)| *end <= now) {
            let (_, id) = self.expiries.pop_first().unwrap();
            due.push(id);
        }
        // Keep the pre-expiry asset state until the background worker reports its cleanup result. The completion handler refreshes managed state, republishes History and notifies the UI.
        if !due.is_empty() {
            self.expire_payloads(due, now);
        }
    }

    fn refresh_import_expiry(&mut self, id: &str, now: u64) {
        let Some(store) = &self.jobs else { return };
        let deadline = match store.maintain_import_recovery(id, now) {
            Ok(deadline) => deadline,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                self.notice(format!("Could not expire pending import text for {id}: {error}"));
                Some(now.saturating_add(60))
            }
        };
        self.import_expiries.retain(|(_, job)| job != id);
        if let Some(deadline) = deadline {
            self.import_expiries.insert((deadline, id.to_owned()));
        }
    }

    fn archive_completed(&mut self, id: &str) {
        if !self.compressing.contains(id)
            && let (Some(job), Some(sender)) = (self.catalog.get(id), &self.archiver)
            && let JobSource::Take(take) = &job.source
            && self.archiving.insert(id.to_owned())
        {
            if sender
                .send(ArchiveWork::Publish { job: id.to_owned(), take: take.clone() })
                .is_err()
            {
                self.archiving.remove(id);
                self.notice("Audio archival worker unavailable. Source audio remains unchanged.");
            }
        }
    }

    fn advance_release(&mut self, job: &str, confirmations: Vec<Confirmation>) {
        self.advance_release_work(job, confirmations, None);
    }

    fn advance_release_work(&mut self, job: &str, confirmations: Vec<Confirmation>, intent: Option<String>) {
        let (Some(key), Some(store)) = (self.release_keys.get(job), self.jobs.as_ref()) else {
            return;
        };
        if self.archiver.as_ref().is_some_and(|worker| {
            worker
                .send(ArchiveWork::Release(
                    store.clone(),
                    key.clone(),
                    confirmations,
                    intent,
                ))
                .is_ok()
        }) {
            *self.releasing.entry(job.to_owned()).or_default() += 1;
        } else {
            self.notice("Journal release unavailable. Recovery data remains protected.");
        }
    }

    fn archive_finished(&mut self, id: &str, report: history::ArchiveReport) {
        if !report.stored.is_empty() {
            self.advance_release(
                id,
                report
                    .stored
                    .into_iter()
                    .map(|ordinal| Confirmation::ArchiveStored { ordinal })
                    .collect(),
            );
        }
        self.refresh_assets(id, history::now());
        self.history_entries = None;
        self.publish_catalog();
        for warning in report.warnings {
            self.notice(warning);
        }
    }

    fn worker_completions(&mut self) {
        while let Ok(event) = self.completed_rx.try_recv() {
            match event {
                WorkerCompletion::Stopped(done) => {
                    self.finalizing -= 1;
                    if let Some(generation) = self.interrupted_captures.remove(&done.id) {
                        let preservation = if let Some(take) = done.takes.iter().find(|take| take.can_export()) {
                            let summary = take.summary.expect("exportable take has a verified summary");
                            let length = if u128::from(summary.frames) * 1000 < u128::from(summary.format.sample_rate) {
                                "<1 ms".to_owned()
                            } else {
                                duration(summary.frames, summary.format.sample_rate)
                            };
                            CapturePreservation::Audio {
                                id: take.id.clone(),
                                duration: length,
                            }
                        } else if let Some(take) = done.takes.iter().find(|take| take.summary.is_some_and(|summary| summary.segments > 0)) {
                            CapturePreservation::Text { id: take.id.clone() }
                        } else {
                            CapturePreservation::Unverified
                        };
                        if let Some(id) = preservation.recovery_id() {
                            self.interruption_recovery_ids.insert(id.to_owned());
                        }
                        self.send(Update::CapturePreservationChecked(generation, preservation));
                    }
                    if let Err(e) = self.stopped(done) {
                        self.notice(e);
                    }
                    self.publish_capture();
                }
                WorkerCompletion::Sealed(key, result) => {
                    if let Err(error) = result {
                        self.notice(format!("Recovery journal release not sealed for {}: {error}. Recording data remains available.", key.take_id()));
                    }
                }
                WorkerCompletion::Expired(id, result) => {
                    if let Err(error) = &result {
                        self.notice(format!(
                            "Could not expire managed History assets for {id}: {error}"
                        ));
                    }
                    let before = self.managed.get(&id).map(|status| {
                        (
                            status.completed,
                            status.has_text,
                            status.text_pinned,
                            status.audio_tracks.clone(),
                            status.audio_cleanup_pending,
                            status.audio_pinned,
                            status.next_expiry,
                        )
                    });
                    let had_text = before.as_ref().is_some_and(|(_, has_text, ..)| *has_text);
                    self.refresh_assets(&id, history::now());
                    let after = self.managed.get(&id).map(|status| {
                        (
                            status.completed,
                            status.has_text,
                            status.text_pinned,
                            status.audio_tracks.clone(),
                            status.audio_cleanup_pending,
                            status.audio_pinned,
                            status.next_expiry,
                        )
                    });
                    if had_text && !after.as_ref().is_some_and(|(_, has_text, ..)| *has_text) {
                        self.delivery.text_expired(&[id.clone()], &self.ui, self.copy);
                    }
                    // Healthy startup passes are no-ops; only publish a retention change or an error that the user must see.
                    if result.is_err() || before != after {
                        self.history_entries = None;
                        self.publish_catalog();
                        self.publish_recovery();
                        self.send(Update::HistoryChanged { id });
                    }
                }
                #[cfg(any(test, feature = "workspace-ui"))]
                WorkerCompletion::TranscriptDeleted(id, result) => {
                    if result.is_ok() || retention::transcript_deleted(self.root(), &id).unwrap_or_default() {
                        self.transcript_deleted(&id);
                        if result.is_err() {
                            self.send(Update::HistoryChanged { id: id.clone() });
                        }
                    }
                    self.send(Update::TranscriptDeleted {
                        id,
                        result: result.map_err(|error| error.to_string()),
                    });
                }
                #[cfg(any(test, feature = "workspace-ui"))]
                WorkerCompletion::HistoryDeleted { id, scope, result } => {
                    let now = history::now();
                    let mut affected: Vec<String> = self
                        .catalog
                        .iter()
                        .filter_map(|(job_id, job)| {
                            (job_id == &id || job.audio_parent.as_deref() == Some(id.as_str()))
                                .then(|| job_id.clone())
                        })
                        .collect();
                    if !affected.iter().any(|job_id| job_id == &id) {
                        // Independent audio-only recordings have no catalog job but still live in managed receipts that must refresh after deletion.
                        affected.push(id.clone());
                    }
                    for job_id in &affected {
                        let transcript_gone = retention::transcript_deleted(self.root(), job_id).unwrap_or_default()
                            || self.jobs.as_ref().and_then(|store| store.result(job_id).ok().flatten()).is_none();
                        if transcript_gone {
                            self.immediate.remove(job_id);
                            self.delivery.joined_groups.retain(|group, jobs| {
                                group != job_id && !jobs.iter().any(|job| job == job_id)
                            });
                            if self.text_cache.as_ref().is_some_and(|(take, _)| {
                                job_id.strip_prefix("take-") == Some(take.id.as_str())
                            }) {
                                self.text_cache = None;
                            }
                        }
                        self.refresh_assets(job_id, now);
                    }
                    self.history_entries = None;
                    self.publish_catalog();
                    self.publish_recovery();
                    let versions = self.transcript_versions(&id, &id);
                    let has_audio = self.managed.get(&id).is_some_and(|status| {
                        !status.audio_tracks.is_empty() || status.audio_cleanup_pending
                    });
                    let result = match result {
                        Ok(()) => Ok(match scope {
                            HistoryDeleteScope::Audio => "Audio recording deleted.".to_owned(),
                            HistoryDeleteScope::Transcript => "Transcript deleted.".to_owned(),
                            HistoryDeleteScope::AllTranscripts => "All transcripts deleted.".to_owned(),
                            HistoryDeleteScope::AudioAndTranscript => "Audio and transcript deleted.".to_owned(),
                            HistoryDeleteScope::AudioAndAllTranscripts => {
                                "Audio and all transcripts deleted.".to_owned()
                            }
                        }),
                        Err(error) => Err(format!(
                            "Could not delete every selected History item: {error}. Remaining items are still shown."
                        )),
                    };
                    self.send(Update::HistoryDeleted {
                        id,
                        scope,
                        versions,
                        has_audio,
                        result,
                    });
                }
                WorkerCompletion::RecoveryRead { take, text, #[cfg(any(test, feature = "workspace-ui"))] description } => {
                    self.recovery_reading = None;
                    if self.recovery.accepts(&take.id) && self.takes.get(&take.id) == Some(&take) {
                        if let Some(text) = text {
                            self.text_cache = Some((take.clone(), text));
                        }
                        #[cfg(any(test, feature = "workspace-ui"))]
                        if let Some(description) = description {
                            self.recovery.description = Some((take, description));
                        }
                    }
                }
                WorkerCompletion::RecoveryExport { take, observed, destination, result } => {
                    let id = take.id.clone();
                    self.recovery_exports.remove(&id);
                    if observed != take && self.takes.get(&id) == Some(&take) {
                        self.takes.insert(id.clone(), observed);
                    }
                    match result {
                        Ok(()) => {
                            self.recovery_export_outcome(&id, Ok(format!("Verified audio exported to {}", destination.display())));
                            let group = possible_group(&id);
                            match release::set_export_hold(self.root(), group, &id, false) {
                                // Recheck existing evidence: export is not an acknowledgement of any release requirement.
                                Ok(true) => self.advance_release(&format!("take-{group}"), vec![]),
                                Ok(false) => (),
                                Err(e) => self.recovery_export_outcome(&id, Ok(format!(
                                    "Verified audio exported to {}. Recovery cleanup remains pending: {e}", destination.display()
                                ))),
                            }
                        }
                        Err(error) => self.recovery_export_outcome(&id, Err(format!(
                            "Could not export audio to {}: {error}", destination.display()
                        ))),
                    }
                }
                WorkerCompletion::Compressed(id, report) => {
                    self.compressing.remove(&id);
                    self.archive_finished(&id, report);
                }
                WorkerCompletion::Archive(id, report) => {
                    self.archiving.remove(&id);
                    self.archive_finished(&id, report);
                }
                WorkerCompletion::Speakers(id, result) => {
                    self.speakers_running.remove(&id);
                    let error = match result {
                        Ok(segments) => {
                            if !segments.is_empty() {
                                self.send(Update::SpeakerLabels { id: id.clone(), segments });
                            }
                            None
                        }
                        Err(e) => Some(format!(
                            "Optional speaker labels unavailable for {id}: {e}. Plain transcription is independent."
                        )),
                    };
                    if let Err(error) = self.finish_speaker_request(&id) {
                        self.notice(format!("Could not persist the final speaker outcome for {id}: {error}"));
                    }
                    #[cfg(any(test, feature = "workspace-ui"))]
                    self.send(Update::SpeakerLabelingFinished { id: id.clone(), error });
                    #[cfg(any(test, feature = "workspace-ui"))]
                    self.finish_hud(&id);
                    #[cfg(not(any(test, feature = "workspace-ui")))]
                    if let Some(error) = error { self.notice(error); }
                }
                WorkerCompletion::RetrySpeakers(id, request) => {
                    if self.recognition.check().is_ok() {
                        self.label_queue.push_front(LabelWork::Take { id, request });
                    } else {
                        self.speakers_running.remove(&id);
                        #[cfg(any(test, feature = "workspace-ui"))]
                        self.send(Update::SpeakerLabelingFinished { id: id.clone(), error: Some("Speaker labeling cancelled while closing; its request is retained.".into()) });
                        #[cfg(any(test, feature = "workspace-ui"))]
                        self.finish_hud(&id);
                    }
                }
                WorkerCompletion::ImportMeeting { id, result, retry, still_enabled } => match result {
                    Ok(labels) => {
                        self.speakers_running.remove(&id);
                        if !labels.segments.is_empty() {
                            let speaker_segments = labels.segments;
                            let segments = speaker_segments.iter()
                                .map(|segment| (segment.start_ms, segment.end_ms, segment.speaker, segment.text.clone()))
                                .collect::<Vec<_>>();
                            if !labels.persisted {
                                self.session_speaker_labels.insert(id.clone(), speaker_segments);
                            }
                            self.send(Update::SpeakerLabels { id: id.clone(), segments });
                        }
                        #[cfg(any(test, feature = "workspace-ui"))]
                        self.send(Update::SpeakerLabelingFinished { id, error: None });
                    }
                    Err(error) => {
                        if let Some(work) = retry
                            && self.recognition.check().is_ok()
                        {
                            // A live recording pre-empted optional labels; keep the same file's request for when ASR is idle again.
                            self.label_queue.push_front(LabelWork::Import(work));
                        } else {
                            self.speakers_running.remove(&id);
                            if still_enabled {
                                let error = format!(
                                    "Optional speaker labels unavailable for {id}: {error}. Plain transcription is independent."
                                );
                                #[cfg(any(test, feature = "workspace-ui"))]
                                self.send(Update::SpeakerLabelingFinished { id: id.clone(), error: Some(error) });
                                #[cfg(not(any(test, feature = "workspace-ui")))]
                                self.notice(error);
                            }
                        }
                    }
                },
                WorkerCompletion::ImportRelabel { previous, fresh } => {
                    self.speakers_running.remove(&previous);
                    let selection = fresh.selection.clone();
                    let queued = if self.recognition.check().is_ok() {
                        self.queue(fresh, &selection)
                    } else {
                        // The fresh manifest is durable; the next controller will see it before dispatch.
                        Ok(())
                    };
                    let error = match queued {
                        Ok(()) => {
                            self.retire_speaker_intent(&previous);
                            self.publish_catalog();
                            self.notice("A fresh transcription with speaker labels was queued in Imports. The earlier transcript is still available.");
                            None
                        }
                        Err(error) => Some(error.to_string()),
                    };
                    #[cfg(any(test, feature = "workspace-ui"))]
                    self.send(Update::SpeakerLabelingFinished { id: previous.clone(), error });
                    #[cfg(any(test, feature = "workspace-ui"))]
                    self.finish_hud(&previous);
                    #[cfg(not(any(test, feature = "workspace-ui")))]
                    if let Some(error) = error { self.notice(error); }
                }
                WorkerCompletion::Release(key, result, intent, confirmed) => {
                    let job = format!("take-{}", key.take_id());
                    if let Some(id) = intent
                        && (confirmed || !self.release_keys.contains_key(&job))
                    {
                        self.retire_speaker_intent(&id);
                    }
                    if let Some(count) = self.releasing.get_mut(&job) {
                        *count -= 1;
                        if *count == 0 {
                            self.releasing.remove(&job);
                        }
                    }
                    match result {
                        Ok(Progress::Released) => {
                            self.release_keys.remove(&job);
                            // A restarted purge can have no remaining route receipt. Forget only absent primary/auxiliary journals in this group, never a new same-name file.
                            let root = self.root().to_owned();
                            self.takes.retain(|id, _| {
                                let path = root.join(format!("capture-{id}.ulc"));
                                possible_group(id) != key.take_id()
                                    || !fs::symlink_metadata(path).is_err_and(|e| e.kind()==io::ErrorKind::NotFound)
                            });
                            #[cfg(any(test, feature = "workspace-ui"))]
                            self.recovery.export_outcomes.retain(|id, _| self.takes.contains_key(id));
                            self.text_cache = None;
                            if let Ok(current) = self.store().and_then(|s| s.get(&job)) {
                                self.remember_job(current);
                            }
                            self.history_entries = None;
                        }
                        Ok(Progress::Absent) => { self.release_keys.remove(&job); }
                        Ok(Progress::Waiting) => (),
                        Err(e) => self.notice(format!("Journal release not confirmed for {}: {e}. Review remaining recovery data.",key.take_id())),
                    }
                }
            }
            self.publish_recovery();
        }
    }

    fn retire_speaker_intent(&self, id: &str) {
        if let Err(error) = self.store().and_then(|store| store.finish_speaker_intent(id)) {
            self.notice(format!("Could not clear the completed speaker request for {id}: {error}"));
        }
    }

    fn finish_speaker_request(&mut self, id: &str) -> io::Result<()> {
        let store = self.store()?;
        let source = store.import_relabel_parent(id)?.unwrap_or_else(|| id.to_owned());
        if self.release_keys.contains_key(&source) && !self.catalog.get(id).is_some_and(|job| job.one_speaker) {
            // A terminal optional attempt cannot authorize deleting anything on its own. Persist this transition before sending the existing release proof.
            store.save_speaker_intent(id, &SpeakerIntent::Release)?;
            self.advance_release_work(&source, vec![Confirmation::SpeakersDone], Some(id.to_owned()));
        } else {
            store.finish_speaker_intent(id)?;
        }
        Ok(())
    }

    /// Finish a re-transcription child that could not start: persist cancellation so startup cannot retry it forever, update the in-memory catalog, and send the terminal version event instead of routing through generic import failure UI.
    fn fail_retranscription(&mut self, id: &str, root_id: &str, error: String) {
        self.failures.remove(id);
        self.job_speakers.remove(id);
        if let Ok(store) = self.store() {
            let _ = store.set_import_cancelled(id, true);
        }
        if let Some(job) = self.catalog.get_mut(id) {
            job.import_cancelled = true;
        }
        self.publish_catalog();
        self.publish_recovery();
        #[cfg(any(test, feature = "workspace-ui"))]
        self.send(Update::RetranscriptionFinished {
            id: root_id.to_owned(),
            version_id: id.to_owned(),
            result: Err(error),
        });
        #[cfg(not(any(test, feature = "workspace-ui")))]
        self.notice(format!(
            "Re-transcription failed: {error}. Existing transcripts remain available."
        ));
    }

    fn text_retained(&self, id: &str) -> bool {
        if let Some(status) = self.managed.get(id) {
            return status.has_text;
        }
        self.jobs
            .as_ref()
            .and_then(|store| store.result(id).ok().flatten())
            .is_some_and(|result| !result.corrected.trim().is_empty())
    }

    /// Available transcript versions of one recording in chronological order,
    /// including the root transcript when it is retained. Child jobs are explicit
    /// re-transcriptions and never appear as separate History recordings.
    fn ordered_transcript_ids(&self, root_id: &str) -> Vec<(Option<u128>, String)> {
        let mut found = Vec::new();
        for (start, id) in &self.submission_order {
            let Some(job) = self.catalog.get(id) else { continue };
            if job.status != JobStatus::Completed {
                continue;
            }
            if id != root_id && job.audio_parent.as_deref() != Some(root_id) {
                continue;
            }
            if !self.text_retained(id) {
                continue;
            }
            found.push((*start, id.clone()));
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        found
    }

    fn transcript_versions(
        &self,
        root_id: &str,
        selected_id: &str,
    ) -> Vec<TranscriptVersion> {
        let ordered = self.ordered_transcript_ids(root_id);
        let has_root = ordered.iter().any(|(_, id)| id == root_id);
        let mut child_number = if has_root { 2 } else { 1 };
        let mut versions: Vec<TranscriptVersion> = ordered
            .into_iter()
            .map(|(_, id)| {
                let job = self.catalog.get(&id);
                let model = job
                    .and_then(|job| job.selection.model.file_stem())
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty())
                    .unwrap_or("speech model");
                let label = if id == root_id {
                    format!("Original · {model}")
                } else {
                    let number = child_number;
                    child_number += 1;
                    format!("Version {number} · {model}")
                };
                TranscriptVersion {
                    text_pinned: self
                        .managed
                        .get(&id)
                        .is_some_and(|status| status.text_pinned),
                    selected: id == selected_id,
                    id,
                    label,
                }
            })
            .collect();
        versions.reverse();
        versions
    }

    fn history_models(&self, root_id: &str) -> (String, Option<String>) {
        let original = self
            .catalog
            .get(root_id)
            .map(|job| model_label(&job.selection))
            .unwrap_or_else(|| "speech model".into());
        let current = self.selection().map(|selection| model_label(&selection));
        (original, current)
    }

    fn history_snapshot(&mut self) -> Arc<[Entry]> {
        if self.history_entries.is_none() {
            let entries = self.build_history_entries();
            self.history_entries = Some(entries);
        }
        self.history_entries.as_ref().expect("cached History entries").clone()
    }

    fn build_history_entries(&self) -> Arc<[Entry]> {
                let mut children: BTreeMap<String, Vec<(Option<u128>, String)>> = BTreeMap::new();
                for (start, id) in &self.submission_order {
                    let Some(job) = self.catalog.get(id) else { continue };
                    if job.status != JobStatus::Completed {
                        continue;
                    }
                    let Some(parent) = job.audio_parent.as_deref() else { continue };
                    if !self.text_retained(id) {
                        continue;
                    }
                    children
                        .entry(parent.to_owned())
                        .or_default()
                        .push((*start, id.clone()));
                }
                let mut entries = Vec::new();
                for (start, id) in self.submission_order.iter().rev() {
                    let Some(job) = self.catalog.get(id) else { continue };
                    if job.audio_parent.is_some() || job.status != JobStatus::Completed {
                        continue;
                    }
                    let root_managed = self.managed.get(id);
                    let root_is_legacy = root_managed.is_none();
                    let root_text = root_managed.is_none_or(|status| status.has_text);
                    let has_audio = root_managed.is_some_and(|status| {
                        !status.audio_tracks.is_empty() || status.audio_cleanup_pending
                    });
                    let mut versions = Vec::new();
                    if root_text {
                        versions.push((*start, id.clone()));
                    }
                    if let Some(extra) = children.get(id) {
                        versions.extend(extra.iter().cloned());
                    }
                    versions.sort_by(|a, b| {
                        a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1))
                    });
                    let transcripts: Vec<String> = versions.into_iter().rev().map(|(_, id)| id).collect();
                    if transcripts.is_empty() && !has_audio && !root_is_legacy {
                        continue;
                    }
                    use utterlane_desktop::statistics::{Kind, local_start_day};
                    let (kind, seconds) = history::measured_source(job, &self.takes);
                    entries.push(Entry {
                        id: job.id.clone(),
                        title: source_title(job),
                        source: HistoryFilter::for_source(&job.source),
                        day: start.and_then(local_start_day),
                        imported: kind == Kind::Import,
                        personal: kind == Kind::Writing,
                        seconds,
                        has_audio,
                        transcripts,
                    });
                }
                entries.extend(
                    self.managed
                        .iter()
                        .filter(|(id, s)| {
                            !self.live_jobs.contains(*id)
                                && !s.completed
                                && (!s.audio_tracks.is_empty() || s.audio_cleanup_pending)
                        })
                        .map(|(id, _)| Entry {
                            id: id.clone(),
                            title: format!("Live recording · {id}"),
                            source: id.strip_prefix("take-").and_then(HistoryFilter::for_take),
                            imported: false,
                            personal: false,
                            seconds: None,
                            day: None,
                            has_audio: true,
                            transcripts: vec![id.clone()],
                        }),
                );
                entries.into()
    }

    fn read(&self, request: ReadRequest) -> io::Result<()> {
        self.reader
            .send((self.store()?.clone(), request))
            .map_err(|_| problem("History reader unavailable."))
    }

    fn open_result(&mut self, id: String, queued: bool, request: Option<u64>) -> io::Result<()> {
        if queued && self.delivery.joined_groups.contains_key(&id) {
            let text = self.text_for_action(&id, true)?;
            self.send(Update::QueuedDetail {
                #[cfg(any(test, feature = "workspace-ui"))]
                request_id: request,
                #[cfg(any(test, feature = "workspace-ui"))]
                original: None,
                #[cfg(any(test, feature = "workspace-ui"))]
                session_only: true,
                #[cfg(any(test, feature = "workspace-ui"))]
                labels: Vec::new(),
                id, title: "Joined takes".into(), info: "Joined delivery · available only in this session".into(), text,
            });
            return Ok(());
        }
        let managed_audio_only = !queued
            && self.managed.get(&id).is_some_and(|s| {
                !s.completed && (!s.audio_tracks.is_empty() || s.audio_cleanup_pending)
            });
        let title = if managed_audio_only {
            format!("Live recording · {id}")
        } else {
            source_title(self.completed_job(&id)?)
        };
        let session_text = if queued { self.immediate.get(&id).cloned() } else { None };
        let labels = if queued {
            Vec::new()
        } else {
            self.session_speaker_labels.get(&id).cloned().unwrap_or_default().into_iter()
                .map(|segment| (segment.start_ms, segment.end_ms, segment.speaker, segment.text))
                .collect()
        };
        let transcript_id = if queued {
            id.clone()
        } else {
            self.ordered_transcript_ids(&id)
                .last()
                .map(|(_, id)| id.clone())
                .unwrap_or_else(|| id.clone())
        };
        let versions = if queued {
            Vec::new()
        } else {
            self.transcript_versions(&id, &transcript_id)
        };
        let (original_model, current_model) = if queued {
            (String::new(), None)
        } else {
            self.history_models(&id)
        };
        self.read(ReadRequest::Open {
            id: transcript_id,
            root_id: id,
            title,
            queued,
            session_text,
            labels,
            request,
            versions,
            original_model,
            current_model,
        })
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn open_version(
        &mut self,
        root_id: String,
        transcript_id: String,
        request: u64,
    ) -> io::Result<()> {
        let root = self
            .catalog
            .get(&root_id)
            .filter(|job| job.audio_parent.is_none())
            .ok_or_else(|| problem("This History recording is no longer available."))?;
        let available = self.ordered_transcript_ids(&root_id);
        if !available.iter().any(|(_, id)| id == &transcript_id) {
            return Err(problem("This transcript version is no longer available."));
        }
        let title = source_title(root);
        let versions = self.transcript_versions(&root_id, &transcript_id);
        let (original_model, current_model) = self.history_models(&root_id);
        let labels = self.session_speaker_labels.get(&transcript_id).cloned().unwrap_or_default().into_iter()
            .map(|segment| (segment.start_ms, segment.end_ms, segment.speaker, segment.text))
            .collect();
        self.read(ReadRequest::Open {
            id: transcript_id,
            root_id,
            title,
            queued: false,
            session_text: None,
            labels,
            request: Some(request),
            versions,
            original_model,
            current_model,
        })
    }

    fn text_for_action(&self, id: &str, allow_immediate: bool) -> io::Result<String> {
        if allow_immediate && let Some(jobs) = self.delivery.joined_groups.get(id) {
            let mut joined = String::new();
            for (index, job) in jobs.iter().enumerate() {
                self.completed_job(job)?;
                if index != 0 { joined.push(' '); }
                if let Some(part) = self.immediate.get(job) {
                    joined.push_str(part);
                } else {
                    // Recheck retention at the moment of the action, including between Open and Save.
                    joined.push_str(&self.text_for_action(job, false)?);
                }
            }
            return Ok(joined);
        }
        self.completed_job(id)?;
        if allow_immediate && let Some(text) = self.immediate.get(id) {
            return Ok(text.clone());
        }
        self.store()?
            .result(id)?
            .map(|r| r.corrected)
            .ok_or_else(|| problem("No completed text is available; it may have expired."))
    }

    fn completed_job(&self, id: &str) -> io::Result<&Job> {
        self.catalog
            .get(id)
            .filter(|j| j.status == JobStatus::Completed)
            .ok_or_else(|| problem("This job has no committed transcript."))
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn transcript_deleted(&mut self, id: &str) {
        self.immediate.remove(id);
        self.delivery.joined_groups.retain(|group, jobs| group != id && !jobs.iter().any(|job| job == id));
        if self.catalog.contains_key(id) {
            self.refresh_assets(id, history::now());
        }
        if self.text_cache.as_ref().is_some_and(|(take, _)| id.strip_prefix("take-") == Some(take.id.as_str())) {
            self.text_cache = None;
        }
        self.history_entries = None;
        self.publish_catalog();
        self.publish_recovery();
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn delete_transcript(&mut self, id: String) -> io::Result<()> {
        if self.delivery.joined_groups.contains_key(&id) {
            self.transcript_deleted(&id);
            self.send(Update::TranscriptDeleted { id, result: Ok(()) });
            return Ok(());
        }
        self.completed_job(&id)?;
        if self.delivery.awaits_delivery(&id) {
            return Err(problem("Resolve the pending delivery for this take before deleting its transcript."));
        }
        if self.running.contains_key(&id) || self.speakers_running.contains(&id) {
            return Err(problem("Wait for processing on this transcript before deleting it."));
        }
        let store = self.store()?.clone();
        let completed = self.completed_tx.clone();
        self.helpers.push(thread::Builder::new().name("utterlane-delete-transcript".into()).spawn(move || {
            let result = store.delete_transcript(&id);
            let _ = completed.send(WorkerCompletion::TranscriptDeleted(id, result));
        })?);
        Ok(())
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn history_pin_snapshot(
        &self,
        id: &str,
        transcript_id: &str,
    ) -> (Vec<TranscriptVersion>, bool, bool) {
        (
            self.transcript_versions(id, transcript_id),
            self.managed.get(transcript_id).is_some_and(|status| status.text_pinned),
            self.managed.get(id).is_some_and(|status| status.audio_pinned),
        )
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn apply_history_pin(
        &mut self,
        id: &str,
        transcript_id: &str,
        target: HistoryPinTarget,
        pinned: bool,
    ) -> Result<String, String> {
        let catalog_root = self
            .catalog
            .get(id)
            .filter(|job| job.audio_parent.is_none());
        let now = history::now();
        let store = self.store().map_err(|error| error.to_string())?.clone();
        let target_text = matches!(target, HistoryPinTarget::Transcript | HistoryPinTarget::Both);
        let target_audio = matches!(target, HistoryPinTarget::Audio | HistoryPinTarget::Both);
        let audio_status = if target_audio {
            Some(
                retention::status(self.root(), id, now)
                    .map_err(|error| format!("Could not update the History pin: {error}"))?
                    .ok_or_else(|| {
                        "Could not update the History pin: This recording has no managed History audio."
                            .to_owned()
                    })?,
            )
        } else {
            None
        };
        if catalog_root.is_none() && !(target_audio && audio_status.is_some()) {
            return Err(
                "Could not update the History pin: This History recording is no longer available."
                    .to_owned(),
            );
        }
        let text_pin_before = self
            .managed
            .get(transcript_id)
            .is_some_and(|status| status.text_pinned);
        if target_text
            && (catalog_root.is_none()
                || !self.ordered_transcript_ids(id).iter().any(|(_, version)| version == transcript_id)
                || !self.text_retained(transcript_id))
        {
            return Err(
                "Could not update the History pin: This transcript version is no longer retained."
                    .into(),
            );
        }
        if let Some(status) = &audio_status {
            if status.audio_tracks.is_empty() {
                return Err(if status.audio_cleanup_pending {
                    "Could not update the History pin: Audio removal is pending. Finish deleting the remaining audio first."
                } else {
                    "Could not update the History pin: This recording has no retained audio."
                }.into());
            }
        }
        let mut text_changed = false;
        if target_text {
            store
                .set_text_pinned(transcript_id, pinned, now)
                .map_err(|error| format!("Could not update the transcript pin: {error}"))?;
            text_changed = true;
        }
        if target_audio
            && let Err(error) = store.set_audio_pinned(id, pinned, now)
        {
            if text_changed && text_pin_before != pinned {
                let _ = store.set_text_pinned(transcript_id, text_pin_before, now);
            }
            let refreshed = history::now();
            self.refresh_assets(id, refreshed);
            self.refresh_assets(transcript_id, refreshed);
            self.history_entries = None;
            self.publish_catalog();
            return Err(format!("Could not update the audio pin: {error}"));
        }
        let refreshed = history::now();
        self.refresh_assets(id, refreshed);
        self.refresh_assets(transcript_id, refreshed);
        self.history_entries = None;
        self.publish_catalog();
        Ok(if pinned {
            match target {
                HistoryPinTarget::Audio => "Audio pinned.".into(),
                HistoryPinTarget::Transcript => "Transcript pinned.".into(),
                HistoryPinTarget::Both => "Audio and transcript pinned.".into(),
            }
        } else {
            match target {
                HistoryPinTarget::Audio => "Unpinned. Audio retention countdown starts now.".into(),
                HistoryPinTarget::Transcript => "Unpinned. Transcript retention countdown starts now.".into(),
                HistoryPinTarget::Both => "Unpinned. Audio and transcript retention countdowns start now.".into(),
            }
        })
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn update_history_pin(
        &mut self,
        id: String,
        transcript_id: String,
        target: HistoryPinTarget,
        pinned: bool,
    ) {
        let result = self.apply_history_pin(&id, &transcript_id, target, pinned);
        let (versions, text_pinned, audio_pinned) = self.history_pin_snapshot(&id, &transcript_id);
        self.send(Update::Pinned {
            id,
            transcript_id,
            versions,
            text_pinned,
            audio_pinned,
            result,
        });
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn delete_history(
        &mut self,
        id: String,
        transcript_id: String,
        scope: HistoryDeleteScope,
    ) -> io::Result<()> {
        let catalog_root = self
            .catalog
            .get(&id)
            .filter(|job| job.audio_parent.is_none());
        // Audio-only managed recordings can live without a catalog job. Transcript scopes still require the catalog root and its verified versions.
        if catalog_root.is_none() && !matches!(scope, HistoryDeleteScope::Audio) {
            return Err(problem("This History recording is no longer available."));
        }
        if self
            .waiting
            .iter()
            .chain(self.running.keys())
            .any(|version| {
                self.catalog
                    .get(version)
                    .is_some_and(|job| job.audio_parent.as_deref() == Some(id.as_str()))
            })
        {
            return Err(problem(
                "Wait for re-transcription to finish before deleting from History.",
            ));
        }
        let now = history::now();
        let all_transcripts: Vec<String> = self
            .ordered_transcript_ids(&id)
            .into_iter()
            .map(|(_, transcript)| transcript)
            .collect();
        let delete_audio = matches!(
            scope,
            HistoryDeleteScope::Audio
                | HistoryDeleteScope::AudioAndTranscript
                | HistoryDeleteScope::AudioAndAllTranscripts
        );
        let transcripts = match scope {
            HistoryDeleteScope::Audio => Vec::new(),
            HistoryDeleteScope::Transcript | HistoryDeleteScope::AudioAndTranscript => {
                vec![transcript_id.clone()]
            }
            HistoryDeleteScope::AllTranscripts | HistoryDeleteScope::AudioAndAllTranscripts => {
                all_transcripts.clone()
            }
        };
        if delete_audio {
            if self.archiving.contains(&id) || self.compressing.contains(&id) {
                return Err(problem(
                    "Wait for audio archival to finish before deleting this recording's audio.",
                ));
            }
            let status = retention::status(self.root(), &id, now)?
                .ok_or_else(|| problem("This recording has no managed History audio."))?;
            if status.audio_tracks.is_empty() && !status.audio_cleanup_pending {
                return Err(problem("This recording has no retained audio to delete."));
            }
        }
        if !transcripts.is_empty() {
            for transcript in &transcripts {
                if !all_transcripts.contains(transcript) {
                    return Err(problem("This transcript version is no longer retained."));
                }
                self.completed_job(transcript)?;
                if self.delivery.awaits_delivery(transcript) {
                    return Err(problem(
                        "Resolve the pending delivery for this take before deleting its transcript.",
                    ));
                }
                if self.running.contains_key(transcript) || self.speakers_running.contains(transcript) {
                    return Err(problem(
                        "Wait for processing on this transcript before deleting it.",
                    ));
                }
            }
        } else if scope != HistoryDeleteScope::Audio {
            return Err(problem("This recording has no retained transcripts to delete."));
        }
        let store = self.store()?.clone();
        let completed = self.completed_tx.clone();
        self.helpers.push(
            thread::Builder::new()
                .name("utterlane-delete-history".into())
                .spawn(move || {
                    let result = (|| -> io::Result<()> {
                        if delete_audio {
                            store.delete_audio(&id)?;
                        }
                        for transcript in transcripts {
                            store.delete_transcript(&transcript)?;
                        }
                        Ok(())
                    })();
                    let _ = completed.send(WorkerCompletion::HistoryDeleted { id, scope, result });
                })?,
        );
        Ok(())
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn retranscribe_history(
        &mut self,
        id: &str,
        transcript_id: &str,
        use_current_model: bool,
    ) -> Result<String, String> {
        let root = self
            .catalog
            .get(id)
            .filter(|job| job.audio_parent.is_none())
            .ok_or_else(|| "This History recording is no longer available.".to_owned())?;
        if self
            .waiting
            .iter()
            .chain(self.running.keys())
            .any(|version| {
                self.catalog
                    .get(version)
                    .is_some_and(|job| job.audio_parent.as_deref() == Some(id))
            })
        {
            return Err("A re-transcription is already in progress for this recording.".into());
        }
        if !transcript_id.is_empty()
            && transcript_id != id
            && self
                .catalog
                .get(transcript_id)
                .is_none_or(|job| job.audio_parent.as_deref() != Some(id))
        {
            return Err("This transcript version does not belong to this recording.".into());
        }
        let selection = if use_current_model {
            self.selection()
                .ok_or_else(|| "Choose a local engine and speech model before re-transcribing.".to_owned())?
        } else {
            root.selection.clone()
        };
        let policy = self.settings.retention_policy();
        if policy.text.is_none() {
            return Err(
                "Turn on automatic transcript history before re-transcribing this recording."
                    .to_owned(),
            );
        }
        let store = self.store().map_err(|error| error.to_string())?.clone();
        let job = store
            .enqueue_retranscription(id, &selection, policy)
            .map_err(|error| format!("Could not prepare re-transcription: {error}"))?;
        let version_id = job.id.clone();
        if let Err(error) = self.queue_job_with_meeting(job, &selection, false, None) {
            let _ = store.set_import_cancelled(&version_id, true);
            return Err(format!("Could not queue re-transcription: {error}"));
        }
        self.publish_catalog();
        #[cfg(any(test, feature = "workspace-ui"))]
        self.publish_import_queue();
        Ok(version_id)
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn publish_import_queue(&self) {
        let paused = self.background_paused.load(Ordering::Acquire);
        let mut jobs = Vec::new();
        let mut running = Vec::new();
        let mut finishing = false;
        for (id, run) in &self.import_runs {
            let Some(job) = self.catalog.get(id) else { continue };
            // Clear the notification before reading. A later worker sample then remains pending for the next controller tick.
            run.take_progress_changed();
            if job.audio_parent.is_some() {
                continue;
            }
            let audio = run.audio_progress();
            let stage = ImportStage::running(run.cancelled(), run.publishing(), audio.decoded, paused);
            finishing |= stage != ImportStage::Decoding;
            running.push(audio);
            jobs.push(ActiveImport {
                id: id.clone(), title: source_title(job), stage, audio,
                meeting: run.meeting_model().is_some(),
            });
        }
        let waiting = self.waiting.iter().filter_map(|id| self.catalog.get(id))
            .filter(|job| job.source.is_import() && job.audio_parent.is_none());
        let mut queued = Vec::new();
        for job in waiting {
            let mut audio = transcription::ImportAudioProgress::default();
            audio.total = job.import_duration;
            queued.push(audio.total);
            let meeting = self.pending_imports.meeting_enabled(&job.id)
                .unwrap_or_else(|| job.import_speaker_model.is_some());
            jobs.push(ActiveImport {
                id: job.id.clone(), title: source_title(job), audio,
                meeting,
                stage: if paused { ImportStage::AwaitingLive } else { ImportStage::Queued },
            });
        }
        let eta = if paused || finishing {
            None
        } else {
            transcription::import_queue_eta(&running, queued)
        };
        self.send(Update::ImportQueue(ImportQueue {
            jobs,
            eta,
            speaker_model_available: self.speaker_model.is_some(),
        }));
    }

    fn publish_catalog(&self) {
        let mut completed = vec![];
        let mut queue = vec![];
        #[cfg(any(test, feature = "workspace-ui"))]
        let mut session = vec![];
        for (_, id) in self.submission_order.iter().rev() {
            let job = &self.catalog[id];
            if job.audio_parent.is_some() {
                continue;
            }
            let detail = if job.status == JobStatus::Completed {
                match self.managed.get(id) {
                    None => "Completed".into(),
                    Some(s) => match (s.has_text, !s.audio_tracks.is_empty()) {
                        (true, true) => "Completed · transcript and audio retained".into(),
                        (true, false) => "Completed · transcript retained".into(),
                        (false, true) => "Completed · audio only".into(),
                        (false, false) if self.immediate.contains_key(id) => {
                            "Completed · text available for this session only".into()
                        }
                        (false, false) => "Completed · no retained result".into(),
                    },
                }
            } else if self.import_runs.get(id).is_some_and(|run| run.cancelled()) {
                "Cancelling…".into()
            } else if self.import_runs.get(id).is_some_and(|run| run.publishing()) {
                "Saving result…".into()
            } else if job.import_cancelled {
                "Cancelled · Retry to resume".into()
            } else if job.status == JobStatus::DamagedResult
                && job.source.is_import()
                && self.managed.contains_key(id)
            {
                "Damaged result · use Add audio files to transcribe again".into()
            } else if let Some(reason) = self.failures.get(&job.id) {
                format!("Pending retry · {reason}")
            } else if self.running.contains_key(id) {
                if job.source.is_import() && self.background_paused.load(Ordering::Acquire) {
                    "Yielding to live transcription".into()
                } else {
                    "Transcribing locally".into()
                }
            } else if self.waiting.contains(&job.id) {
                "Queued".into()
            } else if job.status == JobStatus::DamagedResult
                && job.source.is_import()
            {
                "Pending retry · damaged transcript".into()
            } else if job.status == JobStatus::DamagedResult {
                "Damaged result · source available for explicit retry".into()
            } else {
                "Pending · not running".into()
            };
            let row = (job.id.clone(), source_title(job), detail);
            #[cfg(any(test, feature = "workspace-ui"))]
            if job.status == JobStatus::Completed && matches!(&job.source, JobSource::Take(_)) && self.immediate.contains_key(id) {
                session.push((id.clone(), row.1.clone()));
            }
            if job.status == JobStatus::Completed
                && self
                    .managed
                    .get(id)
                    .is_none_or(|s| s.has_text || !s.audio_tracks.is_empty())
            {
                completed.push(row.clone());
            }
            queue.push(row);
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        for (id, jobs) in &self.delivery.joined_groups {
            if jobs.iter().all(|job| self.immediate.contains_key(job) || self.managed.get(job).is_some_and(|assets| assets.has_text)) {
                session.push((id.clone(), format!("Joined takes · {}", jobs.join(" + "))));
            }
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            self.send(Update::SessionResults(session));
            self.publish_notes_results();
            self.publish_import_queue();
        }
        self.send(Update::Catalog { completed, queue });
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn refresh_note_result(&mut self, id: &str, take: &str) {
        let projected = notes::delivery_state(self.root(), take);
        let (destination, state, can_retry, has_staged_entry, issue) = match projected {
            Ok(status) => {
                let issue = (!status.can_retry && status.state == notes::DeliveryState::Uncertain)
                    .then(|| "This destination cannot be retried safely. Copy or save the entry separately.".into());
                (Some(status.destination), status.state, status.can_retry, status.has_staged_entry, issue)
            }
            Err(error) => {
                let issue = if error.kind() == io::ErrorKind::NotFound {
                    "No Markdown destination was prepared for this take."
                } else {
                    "The private delivery record could not be verified. No delivery will be attempted."
                };
                (None, notes::DeliveryState::Uncertain, false, false, Some(issue.into()))
            }
        };
        let title = self.catalog.get(id).map_or_else(|| take.to_owned(), source_title);
        self.note_results.insert(id.into(), NoteResult {
            id: id.into(), title, destination, state, can_retry, has_staged_entry, busy: false, issue,
        });
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn publish_notes_results(&self) {
        let rows = self.submission_order.iter().rev()
            .filter_map(|(_, id)| self.note_results.get(id))
            .filter(|note| {
                note.has_staged_entry || self.immediate.contains_key(&note.id)
                    || (self.completed_job(&note.id).is_ok()
                        && self.managed.get(&note.id).is_none_or(|assets| assets.has_text))
            })
            .cloned()
            .collect();
        self.send(Update::NotesResults(rows));
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn note_entry(&mut self, id: &str) -> io::Result<String> {
        self.expire_due();
        let take = self.note_source(id).ok_or_else(|| problem("Select a completed Notes take."))?;
        if self.note_results.get(id).is_some_and(|note| note.destination.is_some()) {
            notes::prepared_entry(self.root(), &take, || {
                self.immediate.get(id).cloned().map_or_else(|| self.text_for_action(id, true), Ok)
            })
        } else {
            self.text_for_action(id, true)
        }
    }
    #[cfg(any(test, feature = "workspace-ui"))]
    fn queue_session_retry(&mut self, job: String, source: SessionAudio) -> io::Result<()> {
        if self.immediate.contains_key(&job) {
            self.notice("Transcript already available in Session results.");
            return Ok(());
        }
        if self.busy(&job) {
            return Err(problem("This take is busy."));
        }
        let selection = self.selection().ok_or_else(|| problem("Choose a local engine and model first."))?;
        self.session_retries.insert(job.clone(), (selection, source));
        self.waiting.push_back(job);
        self.publish_recovery();
        Ok(())
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn session_retry_available(&self, take: &str) -> bool {
        let job = format!("take-{take}");
        possible_group(take) == take
            && self.takes.get(take).is_some_and(|t| t.can_export())
            && self.managed.get(&job).is_some_and(|s| s.completed && s.text_was_disabled)
            && self.catalog.get(&job).is_some_and(|j| j.status == JobStatus::Completed && matches!(&j.source, JobSource::Take(id) if id == take))
            && !self.immediate.contains_key(&job)
            && fs::symlink_metadata(self.root().join(format!("capture-{take}.ulc"))).is_ok_and(|m| m.is_file())
    }

    fn publish_recovery(&mut self) {
        self.recovery.ids = self
            .takes
            .values()
            .filter(|take| {
                take.can_discard()
                    && (self
                        .release_keys
                        .contains_key(&format!("take-{}", possible_group(&take.id)))
                        || self.managed.contains_key(&format!("take-{}", take.id))
                        || matches!(
                            take.evidence,
                            Evidence::Damaged | Evidence::Interrupted | Evidence::Empty
                        )
                        || !self
                            .catalog
                            .get(&format!("take-{}", take.id))
                            .is_some_and(|j| j.status == JobStatus::Completed))
            })
            .map(|t| t.id.clone())
            .collect();
        self.interruption_recovery_ids.retain(|id| {
            let available = self.recovery.ids.contains(id);
            if !available {
                let _ = self.ui.send(Update::CaptureRecoveryUnavailable(id.clone()));
            }
            available
        });
        let deferred = self
            .recovery
            .ids
            .iter()
            .filter(|id| self.recovery.deferred.contains(*id))
            .count();
        let id = self.recovery.current().unwrap_or_default().to_owned();
        let mut title = String::new();
        let mut info = String::new();
        let mut text = String::new();
        let mut loss = String::new();
        let mut can_transcribe = false;
        #[cfg(any(test, feature = "workspace-ui"))]
        let mut speech_setup = None;
        #[cfg(any(test, feature = "workspace-ui"))]
        let mut session_retry = false;
        if let Some(take) = self.takes.get(&id) {
            title = format!(
                "{} · {id}",
                match take.evidence {
                    Evidence::Completed => "Saved take",
                    Evidence::Empty => "Empty take",
                    Evidence::Damaged => "Damaged take",
                    _ => "Interrupted take",
                }
            );
            let job = format!("take-{id}");
            let show_saved_words = !retention::transcript_deleted(self.root(), &job).unwrap_or(true);
            let missing_text = show_saved_words && !self
                .text_cache
                .as_ref()
                .is_some_and(|(cached, _)| cached == take);
            let read_text = missing_text && (take.summary.is_some_and(|s| s.segments > 0)
                || cfg!(any(test, feature = "workspace-ui")) && take.evidence == Evidence::Damaged && take.summary.is_some());
            #[cfg(any(test, feature = "workspace-ui"))]
            let read_description = self.recovery.description.as_ref().is_none_or(|(cached, _)| cached != take);
            #[cfg(not(any(test, feature = "workspace-ui")))]
            let read_description = false;
            // Ready has always meant that the initial recovery selection is actionable. Once requests are admitted, keep recovery reads off the controller.
            if self.startup_complete && self.finalizer.is_some() && (read_description || read_text)
            {
                if self.recovery_reading.is_none() {
                    self.recovery_reading = Some(id.clone());
                    let root = self.root().to_owned();
                    let take = take.clone();
                    let tx = self.completed_tx.clone();
                    self.helpers.push(thread::spawn(move || {
                        let text = read_text.then(|| committed_text(&root, &take).map_err(|e| e.to_string()));
                        let _ = tx.send(WorkerCompletion::RecoveryRead {
                            #[cfg(any(test, feature = "workspace-ui"))]
                            description: read_description.then(|| describe_recovery(&root, &take)),
                            take,
                            text,
                        });
                    }));
                }
                // Publish this selection once its reader has dropped the journal. Otherwise Review can expose a discardable ID while that same journal is still locked.
                #[cfg(any(test, feature = "workspace-ui"))]
                if std::mem::take(&mut self.recovery.presented) {
                    // Revoke the old controls while the selected snapshot is being read, including when a Save dialog is already open.
                    self.send(Update::Recovery {
                        id: String::new(), title: String::new(), info: String::new(), text: String::new(), loss: String::new(),
                        can_transcribe: false, can_export: false, export_outcome: None, session_retry: false,
                        speech_setup: None, busy: true, deferred,
                    });
                }
                return;
            }
            if missing_text && (!self.startup_complete || !read_text) {
                self.text_cache = Some((
                    take.clone(),
                    committed_text(self.root(), take).map_err(|e| e.to_string()),
                ));
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            {
                if read_description {
                    self.recovery.description = Some((take.clone(), describe_recovery(self.root(), take)));
                }
                info = self.recovery.description.as_ref().unwrap().1.clone();
            }
            #[cfg(not(any(test, feature = "workspace-ui")))]
            { info = describe(take); }
            if show_saved_words && let Some((cached, value)) = &self.text_cache
                && cached == take
            {
                match value {
                    Ok(value) => text = value.clone(),
                    Err(e) => info.push_str(&format!(" · Could not read committed text: {e}")),
                }
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            {
                loss = format!("Remove the private recovery journal and the text it contains for {id} only. Separate exports and completed job results remain.");
                if let Some(error) = self.failures.get(&job) {
                    info.push_str(&format!("\nTranscription failed: {error}"));
                }
            }
            #[cfg(not(any(test, feature = "workspace-ui")))]
            {
                loss = format!("Remove the private audio journal and its committed text for {id} only. {info}. Separate exports and completed job results remain.");
            }
            if id.starts_with("notes-") {
                loss.push_str(" This leaves your Markdown and any unconfirmed Notes delivery text intact.");
            }
            if take.can_export() {
                let completed = self.catalog.get(&format!("take-{id}")).is_some_and(|job| job.status == JobStatus::Completed);
                let primary = possible_group(&id) == id;
                #[cfg(any(test, feature = "workspace-ui"))]
                { session_retry = primary && completed && self.session_retry_available(&id); }
                #[cfg(not(any(test, feature = "workspace-ui")))]
                let session_retry = false;
                if primary && (!completed || session_retry) {
                    // This checks path metadata only; recovery and Stop never validate or open a model on behalf of the user.
                    let setup = self.recording_setup(self.settings.speech_engine().as_deref());
                    can_transcribe = setup.is_none() && self.writable && self.jobs.is_some();
                    #[cfg(any(test, feature = "workspace-ui"))]
                    { speech_setup = setup; }
                }
                if !primary {
                    info.push_str(" · Auxiliary source: export its audio independently. Transcription uses the primary source.");
                } else if session_retry {
                    info.push_str(" · No transcript was kept. Transcribe the saved audio for this session only; nothing will be inserted, copied or added to History.");
                    if !can_transcribe { info.push_str(" Choose a local engine and model first."); }
                } else if completed {
                    info.push_str(" · Transcription completed. This recovery journal is still available for export or explicit discard.");
                } else if !can_transcribe {
                    if !self.writable || self.jobs.is_none() {
                        info.push_str(" · The transcription queue is unavailable. The audio can still be kept or exported.");
                    } else {
                        info.push_str(" · Check Engine and Models settings to transcribe. Keeping or discarding does not require a model.");
                    }
                }
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            info.push_str("\nThis private recovery copy is separate from History. Keep for later leaves it on disk.");
        }
        let busy = self.journal_busy(&id);
        #[cfg(any(test, feature = "workspace-ui"))]
        let can_export = self.takes.get(&id).is_some_and(Take::can_export) && self.archiver.is_some();
        #[cfg(any(test, feature = "workspace-ui"))]
        let export_outcome = self.recovery.export_outcomes.get(&id).cloned();
        #[cfg(any(test, feature = "workspace-ui"))]
        { self.recovery.presented = !id.is_empty(); }
        self.send(Update::Recovery {
            id,
            title,
            info,
            text,
            loss,
            can_transcribe,
            #[cfg(any(test, feature = "workspace-ui"))]
            can_export,
            #[cfg(any(test, feature = "workspace-ui"))]
            export_outcome,
            #[cfg(any(test, feature = "workspace-ui"))]
            session_retry,
            #[cfg(any(test, feature = "workspace-ui"))]
            speech_setup,
            busy,
            deferred,
        });
    }

    fn recovery_export_outcome(&mut self, _id: &str, outcome: Result<String, String>) {
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            // A completed export can release its journal immediately. Report success only while that same notice is selected.
            if let Ok(message) = &outcome && self.recovery.accepts(_id) {
                self.notice(message);
            }
            self.recovery.export_outcomes.insert(_id.to_owned(), outcome);
        }
        #[cfg(not(any(test, feature = "workspace-ui")))]
        match outcome {
            Ok(message) => self.notice(message),
            Err(message) => self.send(Update::track_export_error(message)),
        }
    }
    fn defer(&mut self, ids: BTreeSet<String>) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(self.root())?;
        serde_json::to_writer(file.as_file_mut(), &ids)?;
        file.as_file().sync_all()?;
        file.persist(self.root().join("deferred-takes.json"))?;
        self.recovery.deferred = ids;
        self.publish_recovery();
        Ok(())
    }
    fn check_recovery(&self, id: &str) -> io::Result<()> {
        if !self.recovery.accepts(id) || self.journal_busy(id) {
            return Err(problem(
                "The recovery selection changed or is busy. Review the current take.",
            ));
        }
        Ok(())
    }
    fn queue_take(&mut self, id: &str) -> io::Result<()> {
        if possible_group(id) != id {
            return Err(problem(
                "This auxiliary route is available for audio export. Only the primary route can submit a transcription.",
            ));
        }
        let cfg = self.selection().ok_or_else(|| {
            problem("Check the CrispASR selection in Engine and the speech model in Models. The take is retained.")
        })?;
        let policy = self.settings.retention_policy();
        let store = self.store()?;
        let job = match store.get(&format!("take-{id}")) {
            Ok(job) => {
                // A later retry can narrow the job's original consent. Never use today's settings as a retry override on its first recovery.
                if !self.busy(&job.id) && job.status != JobStatus::Completed {
                    self.retry_policies.insert(job.id.clone(), policy);
                }
                job
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => store.enqueue_recovered_take(id, &cfg, None)?,
            Err(e) => return Err(e),
        };
        self.queue(job, &cfg)
    }
    fn queue(&mut self, job: Job, cfg: &EngineSelection) -> io::Result<()> {
        self.queue_job(job, cfg, false)
    }

    fn queue_job(&mut self, job: Job, cfg: &EngineSelection, explicit_retry: bool) -> io::Result<()> {
        let meeting_model = job.import_speaker_model.clone();
        self.queue_job_with_meeting(job, cfg, explicit_retry, meeting_model)
    }

    fn queue_job_with_meeting(
        &mut self,
        mut job: Job,
        cfg: &EngineSelection,
        explicit_retry: bool,
        meeting_model: Option<PathBuf>,
    ) -> io::Result<()> {
        if self.busy(&job.id) {
            return Ok(());
        }
        if job.import_cancelled && !explicit_retry {
            return Err(problem("This import was cancelled. Use Retry to resume it."));
        }
        if job.status != JobStatus::Completed {
            let mut selection = cfg.clone();
            if matches!(&job.source, JobSource::Take(_)) {
                selection.language.clone_from(&job.selection.language);
            }
            if job.selection != selection {
                job = self.store()?.reselect(&job.id, &selection)?;
            }
            if job.import_cancelled {
                job = self.store()?.set_import_cancelled(&job.id, false)?;
            }
            if job.status != JobStatus::Completed {
                if job.source.is_import() {
                    self.pending_imports.enqueue(job.id.clone(), job.import_duration, meeting_model);
                }
                self.waiting.push_back(job.id.clone());
            }
        }
        self.failures.remove(&job.id);
        self.remember_job(job);
        Ok(())
    }

    fn finish_import_cancellation(&mut self, id: &str) {
        self.retry_policies.remove(id);
        match self.store().and_then(|store| store.set_import_cancelled(id, true)) {
            Ok(job) => {
                self.failures.remove(id);
                self.remember_job(job);
            }
            Err(error) => {
                if let Some(job) = self.catalog.get_mut(id) {
                    // This attempt is stopped even if storage could not save the choice across a restart.
                    job.import_cancelled = true;
                }
                self.failures.insert(id.into(), format!("Could not save cancellation: {error}"));
                self.notice(format!("Import stopped, but its cancellation could not be saved: {error}"));
            }
        }
    }

    fn cancel_import(&mut self, id: &str) {
        if !self.catalog.get(id).is_some_and(|job| job.source.is_import()) {
            return;
        }
        if let Some(run) = self.import_runs.get(id) {
            if !run.cancelled() {
                run.cancel();
                if run.publishing() {
                    self.notice("This import is already saving its result.");
                }
                self.publish_catalog();
            }
        } else if let Some(index) = self.waiting.iter().position(|waiting| waiting == id) {
            self.waiting.remove(index);
            self.pending_imports.cancel(id);
            self.finish_import_cancellation(id);
            self.publish_catalog();
        }
    }
    fn stop(&mut self, transcribe: bool) -> io::Result<()> {
        self.stop_capture(transcribe, false, None)
    }

    fn request_stop(&mut self) -> io::Result<()> {
        if self.capture.is_none() {
            // Stop can arrive while a queued StartAfterRelease is still in the inbox.
            self.capture_generation = self.capture_generation.wrapping_add(1);
            self.publish_capture();
            return Ok(());
        }
        if self.stop_tail.is_some() {
            return Ok(());
        }
        if !self.capture_ready {
            return self.stop(true);
        }
        self.stop_tail = Some(StopTail {
            deadline: Instant::now() + recording::STOP_TAIL,
            next: None,
        });
        #[cfg(all(feature = "workspace-ui", not(test)))]
        {
            self.start_cue_requested = None;
            if let Some(cancel) = self.start_cue_cancel.take() {
                cancel.cancel();
            }
        }
        self.publish_capture();
        Ok(())
    }

    fn stop_capture(&mut self, transcribe: bool, discard: bool, fault: Option<CaptureFailure>) -> io::Result<()> {
        #[cfg(any(test, feature = "workspace-ui"))]
        let requested_stop = self.stop_tail.is_some();
        self.capture_opening_started_at = None;
        self.stop_tail = None;
        let Some((id, handle)) = self.capture.take() else {
            return Ok(());
        };
        self.active_speaker_notice = None;
        self.capture_route_lost = false;
        let started = self.capture_ready || fault.is_some() && handle.has_accepted_audio();
        let interrupted_generation = fault.map(|cause| {
            let generation = self.capture_generation;
            let preservation = if id.is_empty() {
                CapturePreservation::NotRetained
            } else {
                self.interrupted_captures.insert(id.clone(), generation);
                CapturePreservation::Checking
            };
            // Associate the diagnostic with the capture before publishing the inactive transition.
            self.send(Update::CaptureInterrupted(CaptureInterruption { generation, cause, preservation, started }));
            generation
        });
        // Retire Start/Stop commands observed against the old input before closing it.
        self.capture_generation = self.capture_generation.wrapping_add(1);
        self.releasing_input = true;
        #[cfg(all(feature = "workspace-ui", not(test)))]
        if let Some(cancel) = self.start_cue_cancel.take() {
            cancel.cancel();
        }
        let preferences = self.active_preferences.take().filter(|_| transcribe);
        #[cfg(any(test, feature = "workspace-ui"))]
        if discard || !transcribe {
            self.delivery.finish_stream(&format!("take-{id}"), None);
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        if preferences.as_ref().is_some_and(|prefs| !id.is_empty() && prefs.selection.is_some()) {
            let job = format!("take-{id}");
            let caption = handle.caption().map(|(caption, _)| caption).unwrap_or_default();
            self.finishing_hud.insert(job.clone());
            self.send(Update::HudCaption { id: job, caption });
        }
        self.capture_ready = false;
        // Paint the finalizing state before native teardown can block. Start stays disabled until the input closes.
        self.send(Update::Capture {
            can_edit_notes: false,
            mode: self.mode.clone(),
            active: false,
            #[cfg(any(test, feature = "workspace-ui"))]
            can_stop: false,
            can_start: false,
            #[cfg(any(test, feature = "workspace-ui"))]
            ready_to_capture: false,
            status: "Releasing audio input…".into(),
        });
        #[cfg(any(test, feature = "workspace-ui"))]
        self.send(Update::CaptureGeneration(None));
        #[cfg(all(target_os = "linux", feature = "workspace-ui"))]
        self.send(Update::GnomeHudCapture {
            generation: self.capture_generation, active: false, has_take: false,
            can_start: false, stop_tail: false,
        });
        if let Err(e) = handle.release_devices() {
            self.device_release_failed = true;
            self.notice(format!(
                "Device release unconfirmed: {e}. Restart before opening another input."
            ));
        } else {
            self.cue_playback_block.take();
            #[cfg(any(test, feature = "workspace-ui"))]
            if fault.is_some() && started && !requested_stop {
                self.request_capture_error_cue();
            }
        }
        // Commands queued during native release still belong to the previous input. Publish idle only when their inbox boundary has passed.
        let _ = self.tx.send(Request::InputReleased);
        let key = if preferences.is_some() || discard {
            self.release_keys.get(&format!("take-{id}")).cloned()
        } else {
            None
        };
        #[cfg(all(feature = "workspace-ui", not(test)))]
        {
            self.start_cue_requested = None;
        }
        publish_meter(&mut self.meter, RecordingAwareness::default(), &self.ui);
        self.delivery
            .caption((String::new(), String::new()), &self.ui);
        if discard {
            let job = format!("take-{id}");
            #[cfg(any(test, feature = "workspace-ui"))]
            self.send(Update::HomeDiscarded(job.clone()));
            self.delivery.terminal(&job, true, &self.ui, self.copy);
            self.job_speakers.remove(&job);
        }
        let job = format!("take-{id}");
        let work = StopWork { capture: handle, key, id, preferences, stopped_at: history::now(), discard };
        let accepted = self.finalizer.as_ref().is_some_and(|worker| worker.send(work).is_ok());
        if !accepted {
            if let Some(generation) = interrupted_generation {
                self.interrupted_captures.retain(|_, owner| *owner != generation);
                self.send(Update::CapturePreservationChecked(generation, CapturePreservation::Unverified));
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            self.delivery.finish_stream(&job, None);
            #[cfg(any(test, feature = "workspace-ui"))]
            self.finish_hud(&job);
            #[cfg(not(any(test, feature = "workspace-ui")))]
            let _ = job;
            self.publish_capture();
            return Err(problem("Finalization worker stopped. Review retained recovery journals."));
        }
        self.finalizing += 1;
        self.publish_capture();
        Ok(())
    }

    fn schedule_compression(&mut self, take: &str, tracks: Vec<retention::compressed::PendingTrack>) {
        let id = format!("take-{take}");
        self.refresh_assets(&id, history::now());
        let root = self.root().to_owned();
        let take = take.to_owned();
        let shutdown = self.archive_shutdown.clone();
        let completed = self.completed_tx.clone();
        let job = id.clone();
        match thread::Builder::new().name("history-publish-audio".into()).spawn(move || {
            let report = history::archive_compressed(&root, &take, tracks, &shutdown);
            let _ = completed.send(WorkerCompletion::Compressed(job, report));
        }) {
            Ok(worker) => {
                self.helpers.push(worker);
                self.compressing.insert(id);
            }
            Err(error) => self.notice(format!("M4A archiver unavailable: {error}. Recoverable WAV parts kept.")),
        }
    }

    fn stopped(&mut self, stopped: Stopped) -> io::Result<()> {
        let Stopped {
            archives,
            archive_ready,
            id,
            seal,
            finishing_caption,
            preferences,
            primary_ready,
            takes,
            notices,
            live_warning,
            discarded,
        } = stopped;
        if discarded {
            let job = format!("take-{id}");
            self.release_keys.remove(&job);
            self.live_destinations.remove(&job);
            self.job_speakers.remove(&job);
            if id.starts_with("notes-") && let Err(error) = notes::skip(self.root(), &id)
                && error.kind() != io::ErrorKind::NotFound
            {
                self.notice(format!("Could not clear the discarded take’s Notes slot: {error}"));
            }
            for take in takes {
                self.takes.insert(take.id.clone(), take);
            }
            for notice in notices {
                self.notice(notice);
            }
            self.publish_recovery();
            return Ok(());
        }
        if let Some((key, outcomes)) = seal
            && !self.archiver.as_ref().is_some_and(|worker| worker.send(ArchiveWork::Seal(key, outcomes)).is_ok())
        {
            self.notice("Could not verify journal release. The recording remains recoverable.");
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        if let Some(caption) = finishing_caption {
            self.send(Update::HudCaption { id: format!("take-{id}"), caption });
        }
        #[cfg(not(any(test, feature = "workspace-ui")))]
        let _ = finishing_caption;
        if archive_ready {
            self.schedule_compression(&id, archives);
        }
        for message in notices {
            self.notice(message);
        }
        if let Some(warning) = live_warning {
            self.notice(warning);
        }
        for take in takes {
            self.takes.insert(take.id.clone(), take);
        }
        if id.is_empty() {
            return Ok(());
        }
        if primary_ready
            && let Some(preferences) = preferences
            && let Some(cfg) = &preferences.selection
        {
            // The first selected route alone owns recognition. An auxiliary track cannot trigger another note, writing statistic or clipboard action.
            let enqueued = (|| {
                let store = self.store()?;
                let job = store.enqueue_streamed_take(&id, cfg, preferences.retention)?;
                self.queue(job, cfg)
            })();
            if let Err(error) = enqueued {
                #[cfg(any(test, feature = "workspace-ui"))]
                self.finish_hud(&format!("take-{id}"));
                self.delivery
                    .terminal(&format!("take-{id}"), false, &self.ui, self.copy);
                self.job_speakers.remove(&format!("take-{id}"));
                return Err(error);
            }
            self.live_jobs.insert(format!("take-{id}"));
            self.publish_catalog();
            self.publish_recovery();
        } else {
            #[cfg(any(test, feature = "workspace-ui"))]
            self.finish_hud(&format!("take-{id}"));
            self.delivery
                .terminal(&format!("take-{id}"), false, &self.ui, self.copy);
            self.job_speakers.remove(&format!("take-{id}"));
            if id.starts_with("notes-")
                && fs::symlink_metadata(self.root().join(format!("capture-{id}.ulc")))
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                && let Err(e) = notes::skip(self.root(), &id)
                && e.kind() != io::ErrorKind::NotFound
            {
                self.notice(format!(
                    "Unable to release the empty Notes delivery slot: {e}"
                ));
            }
        }
        Ok(())
    }
    fn refresh_background_pause(&self) -> bool {
        let pause = self.capture.is_some() || self.finalizing > 0 || !self.live_jobs.is_empty();
        if self.background_paused.swap(pause, Ordering::AcqRel) != pause {
            for attempt in self.import_runs.values() {
                attempt.pause_progress(pause);
            }
            self.publish_catalog();
        }
        pause
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn try_cue(&self, kind: utterlane_audio_input::cue::Kind, requested: Instant) -> bool {
        use utterlane_audio_input::cue::Kind;
        use utterlane_desktop::settings::AudioRoute;

        // The system's playback endpoint could also be an active Lecture input, including when an earlier take finishes.
        if self.active_preferences.as_ref().is_some_and(|take| {
            take.routes.iter().any(|route| matches!(route, AudioRoute::Playback(_)))
        }) {
            return true;
        }
        let (enabled, custom) = match kind {
            Kind::Started => (self.settings.start_cue, self.settings.start_cue_file.as_deref()),
            Kind::Completed => (self.settings.completion_cue, self.settings.completion_cue_file.as_deref()),
            Kind::CaptureError => (self.settings.completion_cue, None),
        };
        if !enabled {
            return true;
        }
        #[cfg(test)]
        {
            let _ = (custom, requested);
            self.send(Update::FixtureCue(kind));
            true
        }
        #[cfg(not(test))]
        {
            use utterlane_audio_input::cue;
            if kind == Kind::Started && let Some(cancel) = &self.start_cue_cancel {
                return cue::try_play_cancellable(kind, custom, requested, cancel.clone());
            }
            if kind == Kind::Completed {
                return cue::try_play_cancellable(kind, custom, requested, self.completion_cue_cancel.clone());
            }
            cue::try_play(kind, custom, requested)
        }
    }

    #[cfg(any(test, feature = "workspace-ui"))]
    fn request_capture_error_cue(&mut self) {
        use utterlane_audio_input::cue::Kind;
        #[cfg(not(test))]
        {
            // A previous transcript's ready sound must yield the output to the actual interruption.
            self.completion_cues.clear();
            self.completion_cue_cancel.cancel();
            self.completion_cue_cancel = Default::default();
        }
        let requested = Instant::now();
        if self.capture_error_cues.is_empty() && self.try_cue(Kind::CaptureError, requested) {
            return;
        }
        if self.capture_error_cues.len() == 8 {
            self.capture_error_cues.pop_front();
        }
        self.capture_error_cues.push_back(requested);
    }

    /// Retire a take's finalization display only once the service owns that display. This keeps
    /// old imports and unrelated jobs from clearing or faking the newest take's progress.
    #[cfg(any(test, feature = "workspace-ui"))]
    fn finish_hud(&mut self, id: &str) {
        let owned = self.finishing_hud.remove(id);
        // Live takes always get a terminal event, even a degraded take that never opened a
        // finalization display. Import ids are excluded: an old import must not disturb the
        // current take's display or a test waiting for a fresh engine.
        if owned || id.starts_with("take-") {
            self.send(Update::HudFinished(id.to_owned()));
        }
    }

    fn tick(&mut self) -> bool {
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            // Live speaker counters are cheap snapshots. Send only changes; the finishing view
            // combines them with the plan total so the bar keeps moving while labels drain.
            let mut reports = BTreeMap::new();
            for (id, request) in &self.job_speakers {
                if !self.finishing_hud.contains(id) {
                    continue;
                }
                let progress = match request {
                    SpeakerRequest::Segmented { track } => track.live_progress(),
                    _ => request.current_live().map(|live| {
                        let progress = live.progress();
                        (
                            progress.consumed_frames,
                            progress.processed_frames,
                            progress.audio_per_wall,
                            progress.finishing,
                        )
                    }),
                };
                let Some((consumed, processed, audio_per_wall, finishing)) = progress else {
                    continue;
                };
                let rate_bits = audio_per_wall.to_bits();
                let counters = (consumed, processed, rate_bits, finishing);
                if self.live_speaker_reports.get(id) != Some(&counters) {
                    let _ = self.ui.send(Update::HudLiveSpeaker {
                        id: id.clone(),
                        completed: processed,
                        total: 0,
                        audio_per_wall,
                        finishing,
                        at: Instant::now(),
                    });
                    reports.insert(id.clone(), counters);
                }
            }
            self.live_speaker_reports = reports;
        }
        if self.stop_tail.as_ref().is_some_and(|tail| Instant::now() >= tail.deadline)
            && self.capture.as_ref().is_some_and(|(_, take)| !matches!(take.status(), InputStatus::Failed(_)))
        {
            // A surviving route may still be opening if a ready route failed. Do not extend the deadline for it.
            let next = self.stop_tail.take().and_then(|tail| tail.next);
            if let Err(e) = self.stop(true) {
                self.notice(e);
            } else if let Some(origin) = next.filter(|_| !self.device_release_failed) {
                // Quit may already be queued from while the device was closing. Let the inbox honor that before opening input again.
                let _ = self.tx.send(Request::StartAfterRelease {
                    generation: self.capture_generation,
                    origin,
                });
            }
        }
        local_asr::resident::maintain(
            self.capture.is_some() || self.finalizing > 0 || !self.running.is_empty() || !self.waiting.is_empty(),
        );
        #[cfg(any(test, feature = "workspace-ui"))]
        self.delivery.flush_home_segments(&self.ui);
        self.expire_due();
        self.worker_completions();
        self.refresh_background_pause();
        if let Some((id, take)) = &self.capture {
            let view = take.caption();
            #[cfg(any(test, feature = "workspace-ui"))]
            {
                let caption = if self.active_preferences.as_ref().is_some_and(|p| p.one_speaker) {
                    view.as_ref().and_then(|view| {
                        let text = view.0.trim();
                        let first = text.char_indices().rev().nth(95).map_or(0, |(first, _)| first);
                        (!text.is_empty()).then(|| format!("Speaker 1: {}", &text[first..]))
                    })
                } else {
                    let job = format!("take-{id}");
                    match self.job_speakers.get(&job) {
                        Some(SpeakerRequest::Automatic { live: Some(live), .. }) => {
                            Some(live_speaker_caption(live))
                        }
                        Some(SpeakerRequest::Automatic { .. }) => {
                            (self.mode == "Meeting").then(|| "Speaker labels unavailable".into())
                        }
                        Some(SpeakerRequest::Segmented { track }) => {
                            segmented_speaker_caption(&self.active_speaker_notice, &job, track)
                        }
                        _ if self.mode == "Meeting"
                            && self.active_preferences.as_ref().is_some_and(|preferences| preferences.speaker_labels) => {
                            Some("Speaker labels unavailable".into())
                        }
                        _ => self
                            .active_speaker_notice
                            .as_ref()
                            .and_then(|(key, text)| (key == &job).then(|| text.clone())),
                    }
                };
                self.delivery.speaker_caption(caption, &self.ui);
            }
            #[cfg(not(any(test, feature = "workspace-ui")))]
            let _ = id;
            if let Some(view) = view {
                self.delivery.caption(view, &self.ui);
            }
        }
        #[cfg(test)]
        if self.capture.is_some() && !self.capture_ready
            && let Some((entered, release)) = self.fixture_ready_promotion_gate.take()
        {
            let _ = entered.send(());
            let _ = release.recv();
        }
        // Maintenance above can block long enough for a stop command to arrive
        // after the pre-tick drain. Recheck at the activation boundary so it
        // still closes the opening take without publishing active or a tail.
        if self.capture.is_some() && !self.capture_ready
            && self.drain_opening_inbox()
        {
            return false;
        }
        if let Some((_id, take)) = &self.capture {
            match take.status() {
                InputStatus::Ready if !self.capture_ready => {
                    self.capture_ready = true;
                    self.capture_opening_started_at = None;
                    #[cfg(any(test, feature = "workspace-ui"))]
                    if !_id.is_empty() {
                        self.send(Update::DiagnosticTake(format!("take-{_id}")));
                    }
                    #[cfg(all(feature = "workspace-ui", not(test)))]
                    {
                        // Ready follows the storage consumer's first successful PCM write. A prior take's completion sound must not silently swallow this cue.
                        self.start_cue_requested = Some(Instant::now());
                        self.start_cue_cancel = Some(Default::default());
                    }
                    self.publish_capture();
                    if self.settings.auto_hud {
                        self.send(Update::ShowHud);
                    }
                }
                InputStatus::Failed(e) => {
                    if let Err(error) = self.stop_capture(false, false, Some(CaptureFailure::from(&e))) {
                        self.notice(error);
                    }
                }
                _ => (),
            }
        }
        if self.capture_ready && !self.capture_route_lost
            && self.capture.as_ref().is_some_and(|(_, take)| take.status() == InputStatus::Ready && take.has_failed_route())
        {
            self.capture_route_lost = true;
            self.send(Update::CaptureRouteLost);
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        while let Some(&requested) = self.capture_error_cues.front()
            && self.try_cue(utterlane_audio_input::cue::Kind::CaptureError, requested)
        {
            self.capture_error_cues.pop_front();
        }
        #[cfg(all(feature = "workspace-ui", not(test)))]
        if let Some(requested) = self.start_cue_requested
            && self.capture_error_cues.is_empty()
            && self.try_cue(utterlane_audio_input::cue::Kind::Started, requested)
        {
            self.start_cue_requested = None;
        }
        #[cfg(all(feature = "workspace-ui", not(test)))]
        while let Some(&requested) = self.completion_cues.front()
            && self.capture_error_cues.is_empty()
            && self.try_cue(utterlane_audio_input::cue::Kind::Completed, requested)
        {
            self.completion_cues.pop_front();
        }
        if self.capture_ready
            && let Some((_, take)) = &mut self.capture
        {
            publish_meter(&mut self.meter, take.awareness(), &self.ui);
            if let Some(hour) = take.take_hourly_reminder(self.hourly_reminders && self.stop_tail.is_none()) {
                self.send(Update::HourlyReminder(hour));
            }
        }
        while let Some(id) = self.running.iter().find_map(|(id, worker)| worker.is_finished().then(|| id.clone())) {
            let w = self.running.remove(&id).expect("finished worker");
            let import = self.import_runs.remove(&id);
            if import.is_some() {
                for attempt in self.import_runs.values() {
                    attempt.reset_rate();
                }
            }
            let cancelled_import = import.as_ref().is_some_and(|run| run.cancelled());
            let live = self.live_jobs.remove(&id);
            if live {
                self.history_entries = None;
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            let completed_take = id.clone();
            let session_retry = self.session_retries.remove(&id).is_some();
            let mut pending_import_labels = None;
            match w
                .join()
                .unwrap_or_else(|_| Err(problem("Transcription worker stopped unexpectedly.")))
            {
                Ok(result) if session_retry => {
                    if !result.corrected.trim().is_empty() {
                        self.immediate.insert(id, result.corrected);
                        self.notice("Recovered transcript ready in Session results. The source audio is unchanged.");
                    } else { self.notice("No words were recognized in the saved audio."); }
                }
                Err(error) if session_retry => self.notice(format!("Session recovery failed: {error}")),
                Ok(result) => {
                    #[cfg(all(feature = "workspace-ui", not(test)))]
                    if live && !result.corrected.trim().is_empty() && result.recovery_warning.is_none() {
                        let requested = Instant::now();
                        // A ready cue can overlap the output tail of a new recording's start sound.
                        if !self.capture_error_cues.is_empty() || !self.completion_cues.is_empty()
                            || !self.try_cue(utterlane_audio_input::cue::Kind::Completed, requested)
                        {
                            if self.completion_cues.len() == 8 {
                                self.completion_cues.pop_front();
                            }
                            self.completion_cues.push_back(requested);
                        }
                    }
                    #[cfg(not(all(feature = "workspace-ui", not(test))))]
                    let _ = live;
                    let import_label = import.and_then(|attempt| {
                        attempt.meeting_model().map(|model| (attempt, model))
                    });
                    let plain_for_labels = import_label.as_ref().map(|_| result.clone());
                    self.finish_transcription(id.clone(), result, true);
                    pending_import_labels = import_label.and_then(|(attempt, model)| {
                        plain_for_labels.map(|plain| (id.clone(), model, plain, attempt))
                    });
                }
                Err(_) if cancelled_import => self.finish_import_cancellation(&id),
                Err(e) => {
                    let error = e.to_string();
                    let history_parent = self
                        .catalog
                        .get(&id)
                        .and_then(|job| job.audio_parent.clone());
                    if let Some(root_id) = history_parent {
                        self.fail_retranscription(&id, &root_id, error);
                    } else {
                        if id.starts_with("file-") {
                            self.refresh_import_expiry(&id, history::now());
                        }
                        self.job_speakers.remove(&id);
                        self.delivery.terminal(&id, false, &self.ui, self.copy);
                        self.notice(transcription_failure_notice(&id, &error));
                        self.failures.insert(id.clone(), error);
                    }
                }
            }
            self.publish_catalog();
            self.publish_recovery();
            // Publish the completed plain import before its optional label
            // attempt reports immediate degradation or queues its worker.
            if let Some((id, model, plain, attempt)) = pending_import_labels {
                self.enqueue_import_labels(id, model, plain, attempt);
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            if !self.speakers_running.contains(&completed_take) {
                self.finish_hud(&completed_take);
            }
        }
        let live_busy = self.refresh_background_pause();
        while let Some(id) = queue::next_job(
            &mut self.waiting,
            live_busy,
            usize::from(self.settings.background_jobs()),
            self.running.len(),
            self.running.keys().any(|id| self.live_jobs.contains(id)),
            |id| self.live_jobs.contains(id),
        ) {
            let retry_policy = self.retry_policies.remove(&id);
            let import = self.pending_imports.start(&id);
            #[cfg(test)]
            let injected_start_failure = self.fixture_fail_next_start.take();
            let started = Vocabulary::new(&self.settings.vocabulary)
                .map_err(io::Error::other)
                .and_then(|v| {
                    #[cfg(test)]
                    if let Some(reason) = injected_start_failure {
                        return Err(problem(reason));
                    }
                    let mut store = self.store()?.clone();
                    if let Some(import) = &import {
                        store = store.with_import_attempt(import.clone());
                    }
                    let live_proof = match self.job_speakers.get(&id) {
                        Some(SpeakerRequest::Automatic { live: Some(speaker), .. }) => Some(speaker.proof()),
                        Some(SpeakerRequest::Segmented { track }) => track.proof(),
                        _ => None,
                    };
                    if let Some(proof) = live_proof {
                        store = store.with_live_speaker_proof(proof);
                    }
                    if !self.live_jobs.contains(&id) {
                        let label_import = import.as_ref().and_then(|attempt| attempt.meeting_model()).is_some();
                        let reuse_resident = self.settings.background_jobs() == 1 || label_import;
                        store = store.with_background_gate(self.background_paused.clone(), reuse_resident);
                    }
                    if let Some((selection, source)) = self.session_retries.get(&id).cloned() {
                        let job = id.clone();
                        return thread::Builder::new()
                            .name("utterlane-session-recovery".into())
                            .spawn(move || store.recover_session_audio(&job, &v, &selection, source));
                    }
                    match retry_policy {
                        Some(policy) => store.spawn_with_retention(&id, v, policy),
                        None => store.spawn(&id, v),
                    }
                });
            match started {
                Ok(worker) => {
                    if let Some(import) = import {
                        for attempt in self.import_runs.values() {
                            attempt.reset_rate();
                        }
                        self.import_runs.insert(id.clone(), import);
                    }
                    self.running.insert(id, worker);
                }
                Err(e) => {
                    self.live_jobs.remove(&id);
                    let error = e.to_string();
                    let history_parent = self
                        .catalog
                        .get(&id)
                        .and_then(|job| job.audio_parent.clone());
                    if let Some(root_id) = history_parent {
                        self.fail_retranscription(&id, &root_id, error);
                    } else {
                        #[cfg(any(test, feature = "workspace-ui"))]
                        self.finish_hud(&id);
                        if self.session_retries.remove(&id).is_none() {
                            self.delivery.terminal(&id, false, &self.ui, self.copy);
                        }
                        self.failures.insert(id, error.clone());
                        self.notice(error);
                    }
                }
            }
            self.publish_catalog();
            self.publish_recovery();
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            let mut changed = false;
            for attempt in self.import_runs.values() {
                changed |= attempt.take_progress_changed();
            }
            if changed {
                self.publish_import_queue();
            }
        }
        // Resolve terminal capture and recognition events before submitting any queued words.
        #[cfg(any(test, feature = "workspace-ui"))]
        self.delivery.flush_stream(&self.ui);
        self.helpers.retain(|w| !w.is_finished());
        self.confirm_directed_text();
        if self.label_worker.as_ref().is_some_and(|w| w.is_finished()) {
            let _ = self.label_worker.take().unwrap().join();
            self.label_cancel = None;
        }
        if self.label_worker.is_none()
            && !live_busy
            && let Some(work) = self.label_queue.pop_front()
            && let Some(store) = self.jobs.clone()
        {
            let tx = self.completed_tx.clone();
            let cancel = local_asr::Cancellation::default();
            let paused = self.background_paused.clone();
            self.label_cancel = Some(cancel.clone());
            #[cfg(test)]
            let fixture = self.label_fixture.take();
            #[cfg(any(test, feature = "workspace-ui"))]
            let ui = self.ui.clone();
            #[cfg(any(test, feature = "workspace-ui"))]
            let speaker_ui = self.ui.clone();
            self.label_worker = Some(thread::spawn(move || match work {
                LabelWork::Take { id, request } => {
                    let store = store.with_cancellation(cancel.clone());
                    let retry = SpeakerRequest::from_intent(request.intent());
                    #[cfg(any(test, feature = "workspace-ui"))]
                    let speaker_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>> =
                        id.starts_with("take-").then(|| {
                            let ui = ui.clone();
                            let job = id.clone();
                            let callback: Arc<dyn Fn(u64, u64) + Send + Sync> = Arc::new(move |completed, total| {
                                let _ = ui.send(Update::HudSpeakerProgress {
                                    id: job.clone(),
                                    completed,
                                    total,
                                    at: Instant::now(),
                                });
                            });
                            callback
                        });
                    #[cfg(any(test, feature = "workspace-ui"))]
                    let live_speaker_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>> =
                        id.starts_with("take-").then(|| {
                            let ui = ui.clone();
                            let job = id.clone();
                            let callback: Arc<dyn Fn(u64, u64) + Send + Sync> = Arc::new(move |completed, _| {
                                // This callback is the final stage waiting for the same live stream, rather than a background capture snapshot.
                                let _ = ui.send(Update::HudSpeakerProgress {
                                    id: job.clone(),
                                    completed,
                                    total: 0,
                                    at: Instant::now(),
                                });
                            });
                            callback
                        });
                    #[cfg(not(any(test, feature = "workspace-ui")))]
                    let speaker_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>> = None;
                    #[cfg(not(any(test, feature = "workspace-ui")))]
                    let live_speaker_progress: Option<Arc<dyn Fn(u64, u64) + Send + Sync>> = None;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        #[cfg(test)]
                        if let Some(fixture) = fixture {
                            fixture(&cancel)?;
                        }
                        cancel.check()?;
                        let plain = store
                            .result(&id)?
                            .ok_or_else(|| problem("Plain transcript is no longer retained."))?;
                        let fresh = match &request {
                            // Automatic labeling uses existing live/timed words only.
                            // It never creates a fresh full speech pass.
                            SpeakerRequest::Automatic { .. } => None,
                            SpeakerRequest::Manual { model, selection, policy } => store.enqueue_import_relabel(&id, selection.as_ref(), *policy, model)?,
                            // A switched take must never be relabelled retroactively by a fresh full-take decode.
                            SpeakerRequest::Segmented { .. } | SpeakerRequest::One => None,
                        };
                        if let Some(fresh) = fresh {
                            let _ = tx.send(WorkerCompletion::ImportRelabel { previous: id.clone(), fresh });
                            return Ok(None);
                        }
                        #[cfg(any(test, feature = "workspace-ui"))]
                        if id.starts_with("take-") {
                            let _ = speaker_ui.send(Update::HudSpeakerStarted(id.clone(), Instant::now()));
                        }
                        let segments = match request {
                            SpeakerRequest::Automatic { model, live } => store.run_speaker_labels_with_live_progress(&id, &model, &plain, live, speaker_progress, live_speaker_progress),
                            SpeakerRequest::Segmented { track } => store.run_speaker_labels_segmented(&id, &plain, track.into_results(), live_speaker_progress),
                            SpeakerRequest::Manual { model, .. } => store.run_speaker_labels(&id, &model, &plain),
                            SpeakerRequest::One => store.run_single_speaker_labels(&id, &plain),
                        }?;
                        Ok::<_, io::Error>(
                            Some(segments
                                .into_iter()
                                .map(|s| (s.start_ms, s.end_ms, s.speaker, s.text))
                                .collect()),
                        )
                    })).unwrap_or_else(|_| Err(problem("Final speaker labeling panicked.")));
                    if result.is_err() && cancel.check().is_err() {
                        if let Some(retry) = retry {
                            let _ = tx.send(WorkerCompletion::RetrySpeakers(id, retry));
                        } else {
                            let _ = tx.send(WorkerCompletion::Speakers(id, Err(problem(
                                "Live speaker labeling was discarded after cancellation; its transcript is unchanged.",
                            ))));
                        }
                    } else if let Some(result) = result.transpose() {
                        let _ = tx.send(WorkerCompletion::Speakers(id, result));
                    }
                }
                LabelWork::Import(work) => {
                    let id = work.id.clone();
                    let store = store.with_cancellation(cancel.clone()).with_background_gate(paused, true);
                    let still_enabled = |work: &ImportLabelWork| {
                        work.attempt.labels_current(&work.model, work.generation)
                    };
                    let result = if !still_enabled(&work) {
                        Err(problem("Speaker labels were turned off before they started."))
                    } else {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            #[cfg(test)]
                            if let Some(fixture) = fixture {
                                fixture(&cancel)?;
                            }
                            cancel.check()?;
                            store.run_import_speaker_labels(&id, &work.model, &work.plain, &work.attempt, work.generation)
                        })).unwrap_or_else(|_| Err(problem("Optional import speaker labeling panicked.")))
                    };
                    let still = still_enabled(&work);
                    let retry = (result.is_err() && cancel.check().is_err() && still).then(|| work.clone());
                    let _ = tx.send(WorkerCompletion::ImportMeeting { id, result, retry, still_enabled: still });
                }
            }));
        }
        true
    }

    /// While active, workers expose short snapshots rather than posting every audio block. While idle, sleep until a request or maintenance deadline.
    fn next_tick(&self) -> Option<Duration> {
        #[cfg(any(test, feature = "workspace-ui"))]
        if !self.capture_error_cues.is_empty() {
            return Some(Duration::from_millis(20));
        }
        if let Some(tail) = &self.stop_tail {
            return Some(tail.deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)));
        }
        #[cfg(all(feature = "workspace-ui", not(test)))]
        if (self.capture.is_some() && (!self.capture_ready || self.start_cue_requested.is_some()))
            || !self.completion_cues.is_empty()
        {
            return Some(Duration::from_millis(20));
        }
        if self.capture.is_some()
            || self.finalizing != 0
            || !self.running.is_empty()
            || !self.waiting.is_empty()
            || self.label_worker.is_some()
            || !self.label_queue.is_empty()
            || !self.helpers.is_empty()
            || self.recovery_reading.is_some()
            || !self.recovery_exports.is_empty()
            || !self.archiving.is_empty()
            || !self.compressing.is_empty()
            || !self.releasing.is_empty()
        {
            return Some(Duration::from_millis(100));
        }
        // History deadlines are wall-clock times. Recheck occasionally if the system clock or calendar changes.
        let expiry = self.expiries.first().into_iter().chain(self.import_expiries.first()).min().map(|(end, _)| {
            Duration::from_secs(end.saturating_sub(history::now()).min(30))
        });
        expiry.into_iter().chain(local_asr::resident::next_idle_check()).min()
    }
}

impl Service {
    fn begin_import(&mut self, paths: Vec<PathBuf>, speaker_model: Option<PathBuf>) -> io::Result<()> {
        if self.importing.is_some() {
            return Err(problem("An import selection is already being queued."));
        }
        let cfg = self.selection().ok_or_else(|| {
            problem(
                "Configure the local speech model and engine before importing audio.",
            )
        })?;
        let store = self.store()?.clone();
        let policy = self.settings.retention_policy();
        let tx = self.tx.clone();
        self.importing = Some(ImportSelection {
            policy,
            engine: cfg.clone(),
            retried_after_start: BTreeSet::new(),
            speaker_model,
        });
        self.notice("Inspecting local audio files…");
        self.helpers.push(thread::spawn(move || {
            let mut queued = vec![];
            let mut skipped = vec![];
            let mut seen = std::collections::HashSet::new();
            let pending = match store.pending_imports() {
                Ok(jobs) => jobs,
                Err(e) => {
                    let _ = tx.send(Request::Imported(Err(e)));
                    return;
                }
            };
            for path in paths {
                match transcription::discover_imports(&path) {
                    Ok(discovery) => {
                        skipped.extend(
                            discovery.skipped.into_iter().map(|(file, reason)| {
                                format!("{}: {reason}", file.display())
                            }),
                        );
                        for file in discovery.files {
                            if seen.insert(file.clone()) {
                                let job = match pending.get(&file) {
                                    Some(job) => Ok(job.clone()),
                                    None => store.enqueue_discovered_with_retention(
                                        &file, &cfg, policy,
                                    ),
                                };
                                match job {
                                    Ok(job) => queued.push(job),
                                    Err(e) => skipped.push(format!(
                                        "{}: {e}", file.path().display()
                                    )),
                                }
                            }
                        }
                    }
                    Err(e) => skipped.push(format!("{}: {e}", path.display())),
                }
            }
            let _ = tx.send(Request::Imported(Ok((queued, skipped))));
        }));
        Ok(())
    }

    fn enqueue_import_labels(
        &mut self,
        id: String,
        model: PathBuf,
        plain: transcription::JobResult,
        attempt: transcription::ImportAttempt,
    ) {
        if self.recognition.check().is_err() {
            return;
        }
        if !attempt.has_bound_clock(&plain.raw) {
            let error = format!(
                "Optional speaker labels unavailable for {id}: this import did not capture verified word timing. Plain transcription is independent."
            );
            #[cfg(any(test, feature = "workspace-ui"))]
            self.send(Update::SpeakerLabelingFinished { id, error: Some(error) });
            #[cfg(not(any(test, feature = "workspace-ui")))]
            self.notice(error);
            return;
        }
        let generation = attempt.meeting_generation();
        self.speakers_running.insert(id.clone());
        self.label_queue.push_back(LabelWork::Import(ImportLabelWork { id, model, plain, attempt, generation }));
    }

    fn set_import_meeting(&mut self, id: &str, enabled: bool) -> io::Result<()> {
        let model = if enabled {
            Some(self.speaker_model.clone().ok_or_else(|| {
                problem("Choose a local speaker model before enabling Meeting labels.")
            })?)
        } else {
            None
        };
        let changed = if let Some(run) = self.import_runs.get(id) {
            run.set_meeting_model(model)
        } else if self.waiting.iter().any(|waiting| waiting == id) {
            self.pending_imports.set_meeting_model(id, model)
        } else {
            return Err(problem("Meeting labels can only be changed while this import is waiting or transcribing."));
        };
        if !changed {
            return Err(problem("This import is already cancelling or saving its result."));
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        self.publish_import_queue();
        Ok(())
    }

    fn finish_transcription(
        &mut self,
        id: String,
        result: transcription::JobResult,
        session_open: bool,
    ) {
        self.history_entries = None;
        let history_parent = self.catalog.get(&id).and_then(|job| job.audio_parent.clone());
        let mut one_speaker = false;
        if let Some(job) = self.catalog.get_mut(&id) {
            if session_open && history_parent.is_none() && job.status != JobStatus::Completed {
                history::observe_completion(&mut self.session_statistics, &self.workspace.root, job, &self.takes, &result.corrected);
            }
            job.status = JobStatus::Completed;
            one_speaker = job.one_speaker;
        }
        let text_was_disabled = self.refresh_assets(&id, history::now());
        let assets = self.managed.get(&id);
        let has_text = assets.is_some_and(|s| s.has_text);
        let relabel = if session_open && has_text {
            match self.store().and_then(|store| store.speaker_intent(&id)) {
                Ok(intent) => intent.and_then(SpeakerRequest::from_intent),
                Err(error) => {
                    self.notice(format!("Could not restore the speaker label request: {error}"));
                    None
                }
            }
        } else {
            None
        };
        let assets = self.managed.get(&id);
        let temporary = session_open
            && assets.is_some_and(|s| s.completed) && text_was_disabled
            && !result.corrected.trim().is_empty();
        if let Some(root_id) = history_parent {
            self.publish_catalog();
            let result: Result<(), String> = if result.corrected.trim().is_empty() {
                Err("No speech was recognized in this recording.".into())
            } else {
                Ok(())
            };
            #[cfg(any(test, feature = "workspace-ui"))]
            self.send(Update::RetranscriptionFinished {
                id: root_id,
                version_id: id,
                result,
            });
            #[cfg(not(any(test, feature = "workspace-ui")))]
            {
                let _ = (root_id, result);
            }
            return;
        }
        if let Some(request) = self.job_speakers.remove(&id)
            .or(relabel)
            .or_else(|| (has_text && one_speaker).then_some(SpeakerRequest::One))
            && session_open
        {
            if has_text {
                let fresh_relabel = self
                    .store()
                    .ok()
                    .and_then(|store| store.import_relabel_parent(&id).ok().flatten())
                    .is_some();
                if matches!(&request, SpeakerRequest::Automatic { live: None, .. }) && !fresh_relabel {
                    let error = format!(
                        "Optional speaker labels unavailable for {id}: live speaker labeling did not start. Plain transcription is independent."
                    );
                    if let Err(error) = self.finish_speaker_request(&id) {
                        self.notice(format!("Could not persist the final speaker outcome for {id}: {error}"));
                    }
                    #[cfg(any(test, feature = "workspace-ui"))]
                    self.send(Update::SpeakerLabelingFinished { id: id.clone(), error: Some(error) });
                    #[cfg(any(test, feature = "workspace-ui"))]
                    self.finish_hud(&id);
                    #[cfg(not(any(test, feature = "workspace-ui")))]
                    self.notice(error);
                } else if let Err(error) = self.enqueue_label_request(&id, request) {
                    self.notice(format!("Could not queue speaker labels: {error}"));
                }
            } else {
                self.advance_release(&id, vec![Confirmation::SpeakersDone]);
                self.notice("Speaker labels were not saved because this transcript is not retained.");
            }
        }
        if temporary {
            self.immediate.insert(id.clone(), result.corrected.clone());
        }
        if self.live_destinations.contains_key(&id)
            && result.recovery_warning.is_none()
            && !result.corrected.trim().is_empty()
            && (temporary
                || self
                    .store()
                    .and_then(|s| s.result(&id))
                    .is_ok_and(|published| published.as_ref() == Some(&result)))
        {
            self.verified_plain.insert(id.clone());
        }
        // Serialize archive access before any release verification. A shutdown can finish an in-progress job but cannot attest a temporary result that no one could see.
        self.archive_completed(&id);
        if let Some(take) = self.note_source(&id) {
            self.delivery.terminal(&id, false, &self.ui, self.copy);
            match self.deliver_note(&id, &take, Some(&result.corrected)) {
                Ok(()) => (),
                Err(error) => self.notice(error),
            }
        } else {
            if session_open {
                #[cfg(any(test, feature = "workspace-ui"))]
                let stream = self.delivery.finish_stream(
                    &id,
                    result.recovery_warning.is_none().then_some(result.corrected.as_str()),
                );
                #[cfg(not(any(test, feature = "workspace-ui")))]
                let stream = "";
                let delivery = self
                    .delivery
                    .finished(&id, result.corrected, &self.ui, self.copy);
                let available = if temporary {
                    "for this session"
                } else {
                    "in History"
                };
                self.notice(format!("Transcript ready {available}: {id}.{stream}{delivery}"));
            }
            self.confirm_text(&id, TextDestination::Queue);
        }
    }
    fn note_source(&self, job: &str) -> Option<String> {
        match &self.catalog.get(job)?.source {
            JobSource::Take(id) if id.starts_with("notes-") => Some(id.clone()),
            _ => None,
        }
    }
    fn deliver_note(&mut self, id: &str, take: &str, text: Option<&str>) -> io::Result<()> {
        // All attempts use the controller's single request loop and the same take receipt, so another attempt cannot overtake this completion.
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            self.refresh_note_result(id, take);
            if let Some(note) = self.note_results.get_mut(id).filter(|note| note.can_retry) {
                note.state = notes::DeliveryState::Pending;
                note.busy = true;
                note.issue = None;
                self.publish_notes_results();
            }
        }
        let result = notes::deliver_take_using(self.root(), take, || {
            text.map(str::to_owned).map_or_else(|| self.text_for_action(id, true), Ok)
        });
        #[cfg(any(test, feature = "workspace-ui"))]
        {
            self.refresh_note_result(id, take);
            if let Err(error) = &result
                && let Some(note) = self.note_results.get_mut(id)
                && note.state != notes::DeliveryState::Confirmed
            {
                note.state = notes::DeliveryState::Uncertain;
                note.issue = Some(error.to_string());
            }
            self.publish_notes_results();
        }
        let path = result.map_err(|error| problem(format!("Note delivery for {take} was not confirmed: {error}. Open Session results to copy or save the available text.")))?;
        self.notice(format!("Note delivered to {}", path.display()));
        self.confirm_text(id, TextDestination::Notebook);
        Ok(())
    }

    fn confirm_text(&mut self, job: &str, destination: TextDestination) {
        if self.live_destinations.get(job) == Some(&destination) && self.verified_plain.remove(job)
        {
            self.live_destinations.remove(job);
            self.advance_release(job, vec![Confirmation::TextDelivered]);
        }
    }

    fn confirm_directed_text(&mut self) {
        for job in self.delivery.drain_confirmed_jobs() {
            self.confirm_text(&job, TextDestination::Directed);
        }
    }
    fn start(
        &mut self,
        origin: CaptureOrigin,
    ) -> io::Result<()> {
        if let Some(tail) = &mut self.stop_tail {
            tail.next.get_or_insert(origin);
            return Ok(());
        }
        if self.capture.is_some() || self.capture_opening.is_some() {
            return Ok(());
        }
        if !self.can_start() {
            return Err(problem(
                "Recording is unavailable. Check input, mode and local retention settings.",
            ));
        }
        self.active_speaker_notice = None;
        if !self.capture_storage_authorized() {
            self.require_recording_setup(RecordingSetup::StorageUnavailable, origin);
            return Ok(());
        }
        let mut preferences = match self.take_preferences() {
            Ok(preferences) => preferences,
            Err(error) => {
                self.notice(error);
                self.require_recording_setup(RecordingSetup::AudioRoutes, origin);
                return Ok(());
            }
        };
        let captions_only = preferences.captions_only();
        // Check path metadata just once; unknown compatibility is left to the existing asynchronous recognizer.
        if let Some(setup) = self.recording_setup(preferences.selection.as_ref().map(|s| s.executable.as_path())) {
            if captions_only {
                self.require_recording_setup(setup, origin);
                return Ok(());
            }
            preferences.disable_transcription();
        }
        let transcribing = preferences.selection.is_some();
        let model_for_speakers = self
            .speaker_model
            .clone()
            .filter(|_| preferences.speaker_labels);
        if (transcribing || model_for_speakers.is_some()) && let Some(cancel) = &self.label_cancel {
            cancel.request();
        }
        let cue_playback_block = preferences.routes.iter()
            .any(|route| matches!(route, utterlane_desktop::settings::AudioRoute::Playback(_)))
            .then(utterlane_audio_input::cue::PlaybackBlock::begin);
        if captions_only {
            // Deliberately choose this before creating any ID, journal, route receipt, notebook slot or job. Failure never falls back to saved recording.
            self.begin_capture_opening(OpeningCapture::CaptionsOnly);
            let handle = match TransientLecture::start(
                preferences.native_sources(),
                preferences.selection.clone(),
            ) {
                Ok(handle) => handle,
                Err(error) => {
                    self.notice(error.to_string());
                    self.discard_capture_opening();
                    return Ok(());
                }
            };
            self.delivery.started("", "Lecture", origin, self.settings.auto_copy, self.settings.auto_paste, &self.ui);
            self.active_preferences = Some(preferences);
            self.cue_playback_block = cue_playback_block;
            self.install_capture(String::new(), Capture::Lecture(handle));
            return Ok(());
        }
        let mode = self.mode.to_ascii_lowercase();
        let started = SystemTime::now();
        let now = started
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let id = format!("{mode}-v2-{now}");
        // Publish the opening state before note preparation, speaker startup,
        // group/route preparation, native open and release registration can block.
        self.begin_capture_opening(OpeningCapture::Durable);
        #[cfg(test)]
        if let Some((entered, release)) = self.fixture_start_gate.take() {
            let _ = entered.send(());
            let _ = release.recv();
        }
        #[cfg(test)]
        if let Some(mut capture) = self.fixture_routes.pop_front() {
            let id = match &capture {
                Capture::Fixture(fixture) => fixture.sink_capture_id.clone().unwrap_or(id),
                _ => id,
            };
            if let Capture::Fixture(fixture) = &mut capture
                && fixture.sink_capture_id.is_some()
            {
                let mut sink = match utterlane_desktop::recording::PcmSink::new(self.root(), &id) {
                    Ok(sink) => sink,
                    Err(error) => {
                        self.discard_capture_opening();
                        return Err(error);
                    }
                };
                if fixture.live_sink {
                    let selection = preferences.selection.clone().unwrap_or_else(|| EngineSelection {
                        executable: self.root().join("unused-engine"),
                        model: self.root().join("unused-model.gguf"),
                        language: None,
                        resources: Default::default(),
                    });
                    sink = sink
                        .fixture_with_owned_live(selection)
                        .with_live_join_mode(preferences.live_join_mode);
                }
                fixture.sink = Some(sink);
            }
            #[cfg(test)]
            let fixture_speaker = model_for_speakers.clone().map(|model| {
                let started = self.start_live_speaker_session(&id, model.clone());
                (model, started.map(|(_capture, result)| result))
            });
            if transcribing {
                self.delivery.started(&id, &self.mode, origin, self.settings.auto_copy, self.settings.auto_paste, &self.ui);
            }
            self.active_preferences = Some(preferences);
            self.cue_playback_block = cue_playback_block;
            #[cfg(test)]
            if let Some((model, live)) = fixture_speaker {
                self.job_speakers.insert(
                    format!("take-{id}"),
                    SpeakerRequest::Automatic { model, live },
                );
            }
            self.send(Update::FixtureCaptureOpened(id.clone()));
            self.install_capture(id, capture);
            if !transcribing {
                self.delivery.started_audio_only(&self.ui);
            }
            return Ok(());
        }
        let planned = if transcribing && self.mode == "Notes" {
            match self.settings.notes.as_ref() {
                Some(prefs) => match notes::prepare_for_capture(self.root(), &id, started, prefs) {
                    Ok(_) => true,
                    Err(e) => {
                        self.notice(format!("Note destination unavailable: {e}. Recording locally; copy or save the final text from Session results."));
                        false
                    }
                },
                None => {
                    self.notice(
                        "No Notes destination selected. Recording locally; copy or save the final text from Session results.",
                    );
                    false
                }
            }
        } else {
            false
        };
        let stream_requested = transcribing && cfg!(any(test, feature = "workspace-ui"))
            && self.settings.stream_typing && origin == CaptureOrigin::Shortcut
            && matches!(preferences.mode.as_str(), "Dictation" | "Agentic");
        #[cfg(any(test, feature = "workspace-ui"))]
        let stream_typing = stream_requested && platform_actions::supports_direct_text_input();
        #[cfg(any(test, feature = "workspace-ui"))]
        let (live_text, committed_segments) = if transcribing && (stream_typing
            || (origin == CaptureOrigin::Home && matches!(preferences.mode.as_str(), "Dictation" | "Agentic")))
        {
            let (send, receive) = mpsc::channel();
            (Some(send), Some(receive))
        } else {
            (None, None)
        };
        #[cfg(not(any(test, feature = "workspace-ui")))]
        let live_text = None;
        let (speaker_capture, mut speaker_result) = model_for_speakers
            .as_ref()
            .and_then(|model| self.start_live_speaker_session(&id, model.clone()))
            .map_or((None, None), |(capture, result)| (Some(capture), Some(result)));
        let handle = MultiTrackTake::start_with_behavior(
            self.root(),
            &id,
            preferences.native_sources(),
            preferences.selection.clone(),
            preferences.language.as_deref(),
            preferences.retention,
            live_text,
            speaker_capture,
            recording::tracks::CaptureBehavior {
                one_speaker: preferences.one_speaker,
                live_join_mode: preferences.live_join_mode,
            },
        );
        let mut handle = match handle {
            Ok(handle) => handle,
            Err(e) => {
                if planned
                    && recording::discover(self.root())
                        .is_ok_and(|takes| !takes.iter().any(|take| take.id == id))
                    && let Err(skip) = notes::skip(self.root(), &id).map_err(|skip| {
                        problem(format!(
                            "Microphone start failed: {e}. Could not release the notebook slot for {id}: {skip}"
                        ))
                    })
                {
                    self.discard_capture_opening();
                    return Err(skip);
                }
                self.notice(e);
                self.require_recording_setup(RecordingSetup::StorageUnavailable, origin);
                self.discard_capture_opening();
                return Ok(());
            }
        };
        if let Some(result) = speaker_result.as_mut() {
            handle.bind_live_speaker_transcript(result);
        }
        let speaker_job_eligible = transcribing && model_for_speakers.is_some() && preferences.retention.text.is_some();
        let registration = {
            #[cfg(test)]
            if let Some(reason) = self.fixture_fail_next_release.take() {
                Err(io::Error::other(reason))
            } else {
                release::register(self.root(),&handle,preferences.keep_audio_tracks,speaker_job_eligible)
            }
            #[cfg(not(test))]
            {
                release::register(self.root(),&handle,preferences.keep_audio_tracks,speaker_job_eligible)
            }
        };
        match registration {
            Ok(key) => { self.release_keys.insert(format!("take-{id}"),key); }
            Err(e) => self.notice(format!("Automatic journal release unavailable: {e}. Recording continues; use recovery to review the source.")),
        }
        let delivery = transcribing.then(|| self.delivery.started(
            &id, &self.mode, origin, self.settings.auto_copy, self.settings.auto_paste && !stream_requested, &self.ui,
        ));
        #[cfg(any(test, feature = "workspace-ui"))]
        if stream_requested && !stream_typing {
            self.notice("Direct text input is unavailable in this desktop session. Turn off Type while recording to restore the usual delivery settings.");
        }
        #[cfg(any(test, feature = "workspace-ui"))]
        if let Some(committed) = committed_segments {
            if stream_typing {
                let allow_partial = self.settings.vocabulary.is_empty();
                self.delivery.watch_stream(format!("take-{id}"), committed, allow_partial);
            } else {
                self.delivery.watch_home_segments(committed);
            }
        }
        let job = format!("take-{id}");
        if let Some(delivery) = delivery && self.release_keys.contains_key(&job) {
            match delivery {
                StartedDelivery::Clipboard(bound)
                | StartedDelivery::CurrentFocus(bound)
                    if bound == job =>
                {
                    self.live_destinations
                        .insert(job, TextDestination::Directed);
                }
                StartedDelivery::NoDestination => {
                    self.live_destinations.insert(
                        job,
                        if self.mode == "Notes" {
                            TextDestination::Notebook
                        } else {
                            TextDestination::Queue
                        },
                    );
                }
                _ => (), // Unknown ownership cannot relax the release requirement.
            }
        }
        if let Some(model) = model_for_speakers {
            self.job_speakers.insert(
                format!("take-{id}"), SpeakerRequest::Automatic { model: model.clone(), live: speaker_result },
            );
        } else if transcribing && preferences.speaker_labels {
            if self.speaker_model.is_none() {
                self.notice("Speaker labels unavailable: no verified speaker model selected. Recording and plain transcription continue.");
            }
        }
        self.active_preferences = Some(preferences);
        self.cue_playback_block = cue_playback_block;
        self.install_capture(id, Capture::Durable(handle));
        if !transcribing {
            self.delivery.started_audio_only(&self.ui);
        }
        Ok(())
    }

    fn install_engine(
        &mut self,
        request_id: u64,
        staged_root: PathBuf,
        identity: local_asr::engine::EngineIdentity,
        migrations: Vec<utterlane_desktop::migration::MigrationNotice>,
    ) {
        let result = self.install_engine_result(&staged_root, &identity, &migrations);
        self.send(Update::EngineInstallFinished { request_id, result });
    }

    fn install_engine_result(
        &mut self,
        staged_root: &Path,
        identity: &local_asr::engine::EngineIdentity,
        migrations: &[utterlane_desktop::migration::MigrationNotice],
    ) -> Result<EngineSummary, EngineOperationError> {
        let engines_root = self.root().join("engines");
        let engines_metadata = fs::symlink_metadata(&engines_root).map_err(|_| {
            EngineOperationError::Failed("The managed engine directory is unavailable.".into())
        })?;
        if engines_metadata.file_type().is_symlink() || !engines_metadata.is_dir() {
            return Err(EngineOperationError::Failed(
                "The managed engine directory is unavailable.".into(),
            ));
        }
        let canonical_staged =
            local_asr::engine::validate_staged_engine_root(&engines_root, staged_root).map_err(
                |_| {
                    EngineOperationError::Failed(
                        "The staged engine is outside the managed engine store.".into(),
                    )
                },
            )?;
        let read_identity = local_asr::engine::read_identity(&canonical_staged)
            .map_err(|_| EngineOperationError::Failed("The staged engine could not be verified.".into()))?;
        if &read_identity != identity
            || local_asr::engine::verify_inventory(&canonical_staged, identity).is_err()
        {
            return Err(EngineOperationError::Failed(
                "The staged engine could not be verified.".into(),
            ));
        }
        if let Some(reason) = self.update_readiness().reason {
            return Err(EngineOperationError::Busy(reason));
        }
        let store = local_asr::engine::ManagedEngines::new(self.root());
        store.preflight_install(&canonical_staged, identity).map_err(|_| {
            EngineOperationError::Failed(
                "The managed engine could not be activated; the previous engine remains active."
                    .into(),
            )
        })?;
        let mut guard = local_asr::engine::begin_engine_switch()
            .map_err(|_| EngineOperationError::Failed("An engine switch is already in progress.".into()))?;
        guard.stop_resident().map_err(|_| {
            EngineOperationError::Failed(
                "The resident speech worker could not be stopped; the previous engine remains active.".into(),
            )
        })?;
        let timestamp = utterlane_desktop::migration::timestamp_now();
        let registry = {
            #[cfg(test)]
            {
                self.engine_migrations
            }
            #[cfg(not(test))]
            {
                utterlane_desktop::migration::ENGINE_MIGRATIONS
            }
        };
        utterlane_desktop::migration::run_engine_migrations_for_engine(
            self.root(),
            &identity.version,
            &identity.engine_id,
            migrations,
            &timestamp,
            registry,
        )
        .map_err(|error| {
            use utterlane_desktop::migration::MigrationError;
            let message = match error {
                MigrationError::Recovery(_) => {
                    "The engine update migration failed and original data restoration is still pending; the previous engine remains active."
                }
                MigrationError::InterruptedRestored(_) => {
                    "The interrupted engine update migration was restored from backup; retry the engine installation. The previous engine remains active."
                }
                _ => {
                    "The engine update migration could not be applied; original data was restored."
                }
            };
            EngineOperationError::Failed(message.into())
        })?;
        let previous_pointer = store.active_pointer().ok();
        if guard
            .activate(&store, &canonical_staged, identity)
            .is_err()
        {
            let restored = utterlane_desktop::migration::rollback_engine_migration_batch(
                self.root(),
                &identity.version,
                &timestamp,
            )
            .is_ok();
            return Err(EngineOperationError::Failed(if restored {
                "The managed engine could not be activated; the previous engine remains active and migration data was restored."
                    .into()
            } else {
                "The managed engine could not be activated; the previous engine remains active and migration data restoration is pending."
                    .into()
            }));
        }
        if utterlane_desktop::migration::commit_engine_migrations(
            self.root(),
            &identity.version,
            &timestamp,
        )
        .is_err()
        {
            let pointer_restored = match &previous_pointer {
                Some(pointer) => store.restore_active_pointer(pointer).is_ok(),
                None => store.use_bundled().is_ok(),
            };
            let restored = pointer_restored
                && utterlane_desktop::migration::rollback_engine_migration_batch(
                    self.root(),
                    &identity.version,
                    &timestamp,
                )
                .is_ok();
            drop(guard);
            return Err(EngineOperationError::Failed(if restored {
                "The engine update migration could not be committed; the previous engine remains active and migration data was restored."
                    .into()
            } else if pointer_restored {
                "The engine update migration could not be committed; the previous engine remains active and migration data restoration is pending."
                    .into()
            } else {
                "The engine update migration could not be committed and the previous engine pointer could not be restored; restart Utterlane before switching engines."
                    .into()
            }));
        }
        drop(guard);
        local_asr::resident::select(
            self.settings.engine.is_none().then(|| self.settings.model.clone()).flatten(),
        );
        let summary = EngineSummary::active(self.settings.engine.as_deref());
        self.send(Update::EngineSummary(summary.clone()));
        Ok(summary)
    }

    fn use_bundled_engine(&mut self, request_id: u64) {
        let result = self.use_bundled_engine_result();
        self.send(Update::EngineInstallFinished { request_id, result });
    }

    fn bundled_engine_executable(&self) -> Option<PathBuf> {
        #[cfg(test)]
        let package = self.bundled_package_executable.clone()?;
        #[cfg(not(test))]
        let package = std::env::current_exe().ok()?;
        let resolved =
            local_asr::engine::resolve_bundled_engine(&package, local_asr::CpuFeatures::detect())?;
        matches!(resolved.source, local_asr::engine::EngineSource::Bundled)
            .then_some(resolved.executable)
    }

    /// Validate the package engine that will actually become active instead of
    /// the managed engine that `active_executable` would resolve while the
    /// pointer still exists.
    fn validate_bundled_engine_for_switch(&self) -> Result<(), EngineOperationError> {
        let rejected = || {
            EngineOperationError::Failed(
                "The bundled CrispASR engine is unavailable or incompatible with the selected speech model; the current engine selection was kept."
                    .into(),
            )
        };
        let executable = self.bundled_engine_executable().ok_or_else(rejected)?;
        match self.settings.model.as_deref() {
            Some(model) if model.is_file() => {
                local_asr::CrispAsr::new_with_cancellation(
                    &executable,
                    model,
                    self.recognition.clone(),
                )
                .map(drop)
                .map_err(|_| rejected())
            }
            Some(_) => Err(rejected()),
            None => local_asr::validate_executable(&executable)
                .map(drop)
                .map_err(|_| rejected()),
        }
    }

    fn use_bundled_engine_result(&mut self) -> Result<EngineSummary, EngineOperationError> {
        if let Some(reason) = self.update_readiness().reason {
            return Err(EngineOperationError::Busy(reason));
        }
        self.validate_bundled_engine_for_switch()?;
        let before = EngineSummary::active(self.settings.engine.as_deref());
        let engines_root = self.root().join("engines");
        let pointer_path = engines_root.join(local_asr::engine::ACTIVE_POINTER_FILE);
        let pointer_present = fs::symlink_metadata(&pointer_path).is_ok();
        if self.settings.engine.is_none()
            && !matches!(before.source(), local_asr::engine::EngineSource::Managed { .. })
            && !pointer_present
        {
            return Err(EngineOperationError::Failed(
                "The bundled engine is already active.".into(),
            ));
        }
        let switching_external = self.settings.engine.is_some();
        let canonical_engines = engines_root.canonicalize().ok();
        let mut referenced = BTreeSet::new();
        let raw_references = match self.store() {
            Ok(store) => match store.referenced_engine_paths() {
                Ok(paths) => Some(paths),
                Err(_) => None,
            },
            Err(_) => None,
        };
        let cleanup_skipped = raw_references.is_none();
        if let Some(paths) = raw_references {
            for path in paths {
                let canonical = path.canonicalize().ok().or_else(|| {
                    path.parent()
                        .and_then(|parent| parent.canonicalize().ok())
                        .and_then(|parent| path.file_name().map(|name| parent.join(name)))
                });
                let relevant = canonical_engines.as_ref().is_some_and(|root| {
                    path.starts_with(root)
                        || canonical
                            .as_ref()
                            .is_some_and(|canonical| canonical.starts_with(root))
                });
                if relevant {
                    referenced.insert(path);
                    if let Some(canonical) = canonical {
                        referenced.insert(canonical);
                    }
                }
            }
        }
        let store = local_asr::engine::ManagedEngines::new(self.root());
        if let Ok(pointer) = store.active_pointer() {
            referenced.insert(engines_root.join(&pointer.directory));
            if let Some(previous) = &pointer.previous_directory {
                referenced.insert(engines_root.join(previous));
            }
        }
        if let Some(root) = before.status.root.clone() {
            referenced.insert(root.clone());
            if let Ok(canonical) = root.canonicalize() {
                referenced.insert(canonical);
            }
        }
        let pointer_snapshot = pointer_present.then(|| store.active_pointer().ok()).flatten();
        let mut guard = local_asr::engine::begin_engine_switch()
            .map_err(|_| EngineOperationError::Failed("An engine switch is already in progress.".into()))?;
        guard.stop_resident().map_err(|_| {
            EngineOperationError::Failed(
                "The resident speech worker could not be stopped; the previous engine remains active.".into(),
            )
        })?;
        guard.use_bundled(&store).map_err(|_| {
            EngineOperationError::Failed(
                "The managed engine pointer could not be cleared; the previous engine remains active.".into(),
            )
        })?;
        if switching_external {
            let mut next = self.settings.clone();
            next.engine = None;
            if self.save(next).is_err() {
                let pointer_restored = if pointer_present {
                    pointer_snapshot
                        .as_ref()
                        .is_some_and(|pointer| store.restore_active_pointer(pointer).is_ok())
                } else {
                    true
                };
                drop(guard);
                return Err(EngineOperationError::Failed(if pointer_restored {
                    "The bundled engine selection could not be saved; the previous engine selection was kept."
                        .into()
                } else {
                    "The bundled engine selection could not be saved and the managed engine pointer could not be restored; restart Utterlane before switching engines."
                        .into()
                }));
            }
        }
        drop(guard);
        if !switching_external {
            local_asr::resident::select(
                self.settings.engine.is_none().then(|| self.settings.model.clone()).flatten(),
            );
        }
        let cleanup_error = if cleanup_skipped {
            None
        } else {
            store.cleanup_unreferenced(&referenced).err()
        };
        let summary = EngineSummary::active(self.settings.engine.as_deref());
        self.send(Update::EngineSummary(summary.clone()));
        if cleanup_skipped {
            self.notice(
                "Engine switched to bundled; old managed engine cleanup was skipped because the job store could not be read.",
            );
        } else if cleanup_error.is_some() {
            self.notice("Engine switched to bundled; old managed engine cleanup was incomplete.");
        }
        Ok(summary)
    }

    fn handle(&mut self, request: Request) -> io::Result<()> {
        let include_audio = matches!(&request, Request::SearchLibrary { .. });
        let queued_result = matches!(
            &request,
            Request::OpenQueued(_) | Request::CopyQueued(_) | Request::ExportQueued(..)
        );
        match request {
            #[cfg(test)]
            Request::FixtureStoppedArchives(id, archives) => {
                retention::begin_compressed_audio(self.root(), &id, history::now())?;
                self.schedule_compression(&id, archives);
            }
            #[cfg(test)]
            Request::FixtureFailNextStart(reason) => {
                self.fixture_fail_next_start = Some(reason);
            }
            #[cfg(test)]
            Request::FixtureStartGate(entered, release) => {
                self.fixture_start_gate = Some((entered, release));
            }
            #[cfg(test)]
            Request::FixtureReadyPromotionGate(entered, release) => {
                self.fixture_ready_promotion_gate = Some((entered, release));
            }
            #[cfg(test)]
            Request::FixtureFailurePublicationGate(entered, release) => {
                self.fixture_failure_publication_gate = Some((entered, release));
            }
            #[cfg(test)]
            Request::FixtureFailNextRelease(reason) => {
                self.fixture_fail_next_release = Some(reason);
            }
            #[cfg(test)]
            Request::FixtureRoute(released, drain, gate) => {
                self.fixture_routes.push_back(Capture::Fixture(FixtureCapture {
                    released, drain, release_gate: gate, ready: None, entered_finalization: None, route_statuses: None,
                    sink_capture_id: None, live_sink: false, sink: None,
                }));
            }
            #[cfg(test)]
            Request::FixtureSinkRoute(released, drain, id) => {
                self.fixture_routes.push_back(Capture::Fixture(FixtureCapture {
                    released, drain, release_gate: None, ready: None, entered_finalization: None, route_statuses: None,
                    sink_capture_id: Some(id), live_sink: false, sink: None,
                }));
            }
            #[cfg(test)]
            Request::FixtureLiveSinkRoute(released, drain, id) => {
                self.fixture_routes.push_back(Capture::Fixture(FixtureCapture {
                    released, drain, release_gate: None, ready: None, entered_finalization: None, route_statuses: None,
                    sink_capture_id: Some(id), live_sink: true, sink: None,
                }));
            }
            #[cfg(test)]
            Request::FixtureSinkAudio(frames, sample) => {
                if let Some((_, Capture::Fixture(fixture))) = &mut self.capture
                    && let Some(sink) = &mut fixture.sink
                {
                    sink.accept(
                        recording::InputFormat { sample_rate: 16_000, channels: 1 },
                        &vec![sample; frames],
                    )?;
                }
            }
            #[cfg(test)]
            Request::FixtureSinkWords(boundary, words) => {
                if let Some((_, Capture::Fixture(fixture))) = &mut self.capture
                    && let Some(sink) = &fixture.sink
                {
                    sink.fixture_words(boundary, words);
                }
            }
            #[cfg(test)]
            Request::FixturePendingRoute(released, drain, ready, entered) => {
                self.fixture_routes.push_back(Capture::Fixture(FixtureCapture {
                    released, drain, release_gate: None, ready: Some(ready), entered_finalization: entered, route_statuses: None,
                    sink_capture_id: None, live_sink: false, sink: None,
                }));
            }
            #[cfg(test)]
            Request::FixtureFaultRoute(released, gate, routes) => {
                let (_, drain) = mpsc::channel();
                self.fixture_routes.push_back(Capture::Fixture(FixtureCapture {
                    released, drain, release_gate: Some(gate), ready: None, entered_finalization: None, route_statuses: Some(routes),
                    sink_capture_id: None, live_sink: false, sink: None,
                }));
            }
            #[cfg(test)]
            Request::FixtureQueueDestination(id) => {
                self.live_destinations.insert(id, TextDestination::Queue);
            }
            #[cfg(test)]
            Request::FixtureArchiveGate(entered, release) => {
                self.archiver.as_ref().unwrap()
                    .send(ArchiveWork::FixtureGate(entered, release)).unwrap();
            }
            #[cfg(test)]
            Request::FixtureCompleted(id, result) => {
                self.live_jobs.remove(&id);
                self.finish_transcription(id, result, true);
                self.publish_catalog();
            }
            #[cfg(test)]
            Request::FixtureFailedStream => {
                let id = String::from("take-stream-failure");
                let (send, receive) = mpsc::channel();
                send.send("Queued before the failure".into()).unwrap();
                self.delivery.watch_stream(id.clone(), receive, true);
                let worker = thread::spawn(|| Err(problem("Fixture recognition failed.")));
                let deadline = Instant::now() + Duration::from_secs(3);
                while !worker.is_finished() {
                    assert!(Instant::now() < deadline, "fixture worker must finish before the tick");
                    thread::yield_now();
                }
                self.running.insert(id, worker);
            }
            Request::ChooseOverlap {
                earlier,
                later,
                append,
            } => {
                self.expire_due();
                let before = self.delivery.joined_groups.len();
                self.delivery.choose(&earlier, &later, append, &self.ui, self.copy);
                if self.delivery.joined_groups.len() != before { self.publish_catalog(); }
            }
            Request::NoteDestination(destination) => {
                if self.capture.is_some() {
                    return Err(problem("Stop the take before changing its destination."));
                }
                let mut next = self.settings.clone();
                let (prefix, separator) = next
                    .notes
                    .take()
                    .map(|n| (n.prefix, n.separator))
                    .unwrap_or_else(|| (String::new(), "\n\n".into()));
                next.notes = Some(NotesPreferences::selected(destination, prefix, separator)?);
                self.save(next)?;
                self.send(Update::NotesSettings(self.settings.notes.clone()));
            }
            Request::NoteFormat(prefix, separator) => {
                if self.capture.is_some() {
                    return Err(problem("Stop the take before changing its format."));
                }
                let mut next = self.settings.clone();
                let prefs = next
                    .notes
                    .as_mut()
                    .ok_or_else(|| problem("Choose a notebook or folder first."))?;
                prefs.prefix = prefix;
                prefs.separator = separator;
                self.save(next)?;
                self.notice("Note format saved for future takes.");
            }
            Request::DeliverNote(id) => {
                let take = self
                    .note_source(&id)
                    .ok_or_else(|| problem("Select a completed Notes take."))?;
                if self.completed_job(&id).is_err()
                    && !notes::delivery_state(self.root(), &take).is_ok_and(|note| note.has_staged_entry)
                {
                    return Err(problem("This take has no completed text or prepared entry."));
                }
                #[cfg(any(test, feature = "workspace-ui"))]
                if !self.immediate.contains_key(&id)
                    && self.managed.get(&id).is_some_and(|status| status.text_was_disabled)
                    && let Ok(Some(transcript)) = notes::staged_transcript(self.root(), &take)
                {
                    // This explicit action may clear the last durable copy. Keep the recovered words available until Quit, without creating History text.
                    self.immediate.insert(id.clone(), transcript);
                }
                self.deliver_note(&id, &take, None)?;
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::OpenNote { id, request_id } => {
                let entry = self.note_entry(&id).map_err(|error| error.to_string());
                self.send(Update::NoteDetail { id, request_id, entry });
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::CopyNote(id) => {
                (self.copy)(&self.note_entry(&id)?)?;
                self.notice("Prepared entry copied.");
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::ExportNote(id, dest) => {
                save_text_file(&dest, &self.note_entry(&id)?)?;
                self.notice(format!("Prepared entry saved to {}", dest.display()));
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::DiscardNoteRetry(id) => {
                let take = self.note_source(&id).ok_or_else(|| problem("Select a Notes take."))?;
                let status = notes::delivery_state(self.root(), &take)?;
                if !status.can_retry {
                    return Err(problem("This take has no active Notes delivery to discard."));
                }
                notes::discard(self.root(), &take)?;
                self.refresh_note_result(&id, &take);
                self.publish_notes_results();
                self.notice("Notes retry discarded. The source recording and Markdown destination were left unchanged.");
            }
            Request::Start => self.start(CaptureOrigin::Hud)?,
            Request::StartFrom(origin) => self.start(origin)?,
            Request::StartAfterRelease { generation, origin } => {
                if self.capture.is_none() && self.capture_generation == generation {
                    self.start(origin)?;
                }
            }
            Request::InputReleased => {
                self.releasing_input = false;
                self.publish_capture();
            }
            Request::HourlyReminders(enabled) => self.hourly_reminders = enabled,
            Request::RecheckJob(id) => {
                if let Ok(current) = self.store()?.get(&id)
                    && self
                        .catalog
                        .get(&id)
                        .is_some_and(|old| old.status != current.status)
                {
                    self.remember_job(current);
                    self.send(Update::HistoryChanged { id });
                    self.publish_catalog();
                    self.publish_recovery();
                }
            }
            Request::SpeakerModel(model) => {
                self.speaker_model = model;
                #[cfg(any(test, feature = "workspace-ui"))]
                self.publish_import_queue();
            }
            #[cfg(test)]
            Request::FixtureLabelGate(entered, release) => {
                self.label_fixture = Some(Box::new(move |_| {
                    let _ = entered.send(());
                    release.recv().expect("injected final speaker panic");
                    Ok(())
                }));
            }
            #[cfg(test)]
            Request::FixtureLabelTask(task) => self.label_fixture = Some(task),
            #[cfg(test)]
            Request::FixtureSpeakerFactory(factory) => self.speaker_factory = Some(factory),
            #[cfg(test)]
            Request::FixtureSpeakerUnavailable => self.speaker_unavailable = true,
            #[cfg(test)]
            Request::FixtureTimedLabel(id, plain) => {
                self.job_speakers.insert(id.clone(), SpeakerRequest::Automatic {
                    model: self.root().join("speaker.gguf"),
                    live: Some(LiveSpeakerResult::timed_label_fixture(&id)),
                });
                self.finish_transcription(id, plain, true);
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::LabelSpeakers(id) => {
                let request = self.completed_job(&id).and_then(|job| {
                    if job.one_speaker {
                        Ok(SpeakerRequest::One)
                    } else {
                        self.speaker_model.clone().map(|model| SpeakerRequest::Manual {
                            model,
                            selection: self.selection(),
                            policy: self.settings.retention_policy(),
                        }).ok_or_else(|| problem("Select a local speaker model before labeling."))
                    }
                });
                let error = request.and_then(|request| self.enqueue_label_request(&id, request))
                    .err().map(|error| error.to_string());
                if error.is_some() {
                    self.send(Update::SpeakerLabelingFinished { id, error });
                }
            }
            Request::CapturePreference(change) => self.set_capture_preference(change)?,
            Request::RetentionPolicy { policy, revision } => {
                let mut next = self.settings.clone();
                next.keep_history = policy.text.is_some();
                next.keep_audio = policy.audio.is_some();
                next.audio_format = policy.audio_format;
                if let Some(window) = policy.text {
                    next.text_retention = window;
                }
                if let Some(window) = policy.audio {
                    next.audio_retention = window;
                }
                next.import_max_seconds = policy.import_max_seconds;
                next.import_max_mb = policy.import_max_mb;
                // Settings::save validates both numeric limits before replacing the existing file.
                match self.save(next) {
                    Ok(()) => {
                        self.send(Update::RetentionPolicySaved { revision, result: Ok(policy) });
                        self.refresh_inputs()?;
                    }
                    Err(error) => self.send(Update::RetentionPolicySaved {
                        revision,
                        result: Err(error.to_string()),
                    }),
                }
            }
            Request::Stop => self.request_stop()?,
            #[cfg(all(target_os = "linux", feature = "workspace-ui"))]
            Request::StopHudTake(generation) => {
                if self.capture.is_some() && self.capture_generation == generation {
                    self.request_stop()?;
                }
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::DiscardActive { generation, key, at } => {
                // A double-press sent while the opening UI was visible can age past
                // 500 ms behind a slow blocking open. Accept it when the press occurred
                // after this opening began; stale presses from before the opening and
                // active-take presses keep the normal 500 ms window.
                let during_opening = self.capture.is_some() && !self.capture_ready
                    && self
                        .capture_opening_started_at
                        .is_some_and(|started| at >= started);
                if self.capture_generation == generation
                    && self.settings.discard_key == key
                    && key != utterlane_desktop::settings::DiscardKey::Off
                    && (during_opening || at.elapsed() <= Duration::from_millis(500))
                {
                    self.stop_capture(false, true, None)?;
                }
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::CancelTake { generation } => {
                if self.capture_generation == generation
                    && self.capture.is_some()
                    && !self.releasing_input
                {
                    // Same explicit discard path as the double-press shortcut:
                    // skip the capture tail and never enqueue delivery or History.
                    self.stop_capture(false, true, None)?;
                }
            }
            Request::Toggle => {
                if self.capture.is_some() {
                    self.request_stop()?;
                } else if !self.releasing_input {
                    self.start(CaptureOrigin::Shortcut)?;
                }
            }
            Request::Notes => {
                if self.releasing_input {
                    return Ok(());
                }
                if self.capture.is_none() {
                    self.mode = "Notes".into();
                    self.publish_capture();
                    self.start(CaptureOrigin::Shortcut)?;
                } else if self.mode == "Notes" {
                    self.request_stop()?;
                } else {
                    return Err(problem("Stop the current take before starting Notes."));
                }
            }
            Request::Mode(mode) => {
                if !capture_preferences::MODES.contains(&mode.as_str()) {
                    return Ok(());
                }
                if self.capture.is_some() {
                    if self.mode == "Lecture" && mode != "Lecture" {
                        return Err(problem(capture_preferences::LECTURE_CAPTURE_SWITCH_REASON));
                    }
                    if mode == "Lecture" && self.mode != "Lecture" {
                        return Err(problem(capture_preferences::LECTURE_SWITCH_REASON));
                    }
                    if mode == self.mode {
                        return Ok(());
                    }
                    self.change_mode_live(mode)?;
                } else {
                    self.mode = mode;
                    if self.mode == "Lecture"
                        && !self.settings.keep_history
                        && !self.settings.keep_audio
                    {
                        self.refresh_inputs()?;
                    } else {
                        self.publish_capture();
                    }
                }
            }
            Request::RefreshInputs => self.refresh_inputs()?,
            Request::Microphone(id) => {
                if self.capture.is_some() {
                    return Err(problem("Stop recording before changing the microphone."));
                }
                let mut next = self.settings.clone();
                next.microphone = if id == "default" {
                    None
                } else {
                    let name = id
                        .strip_prefix("device:")
                        .ok_or_else(|| problem("Unknown input"))?;
                    if self.inputs.iter().filter(|n| n.as_str() == name).count() != 1 {
                        return Err(problem(
                            "Microphone missing or ambiguous; refresh inputs or use the system default.",
                        ));
                    }
                    Some(name.into())
                };
                self.save(next)?;
            }
            Request::Onboard => {
                let mut next = self.settings.clone();
                next.onboarding_complete = true;
                self.save(next)?;
            }
            Request::Configure(executable, model) => self.configure_speech(SpeechPaths {
                engine: Some(executable),
                model: Some(model),
                staged_model: None,
            }, SpeechChange::Pair)?,
            Request::Configured(result) => {
                self.configuring = false;
                let cfg = result?;
                self.save_speech(SpeechPaths {
                    engine: Some(cfg.executable),
                    model: Some(cfg.model),
                    staged_model: None,
                })?;
            }
            Request::SelectEngine(engine) => {
                self.configure_speech(SpeechPaths {
                    engine,
                    model: self.settings.model.clone(),
                    staged_model: None,
                }, SpeechChange::Engine)?;
            }
            Request::SelectSpeechModel(model) => self.configure_speech(SpeechPaths {
                engine: self.settings.engine.clone(),
                model: Some(model),
                staged_model: None,
            }, SpeechChange::Model)?,
            Request::SelectCopiedSpeechModel(staged, destination) => self.configure_speech(SpeechPaths {
                engine: self.settings.engine.clone(),
                model: Some(destination),
                staged_model: Some(staged),
            }, SpeechChange::Model)?,
            Request::SpeechConfigured {
                result, model_selection,
                #[cfg(any(test, feature = "workspace-ui"))]
                pair_checked,
            } => {
                self.configuring = false;
                let result = result.and_then(|paths| self.save_speech(paths));
                #[cfg(any(test, feature = "workspace-ui"))]
                {
                    if result.is_ok() {
                        self.send(Update::SpeechPairChecked(pair_checked));
                    }
                    self.speech_selection_finished(model_selection, result.is_ok());
                }
                #[cfg(not(any(test, feature = "workspace-ui")))]
                let _ = model_selection;
                result?;
            }
            Request::Vocabulary(heard, written) => {
                self.save_correction(None, &heard, &written)?;
                self.send(Update::ClearDraft(heard, written));
                self.notice("Correction saved for future transcription.");
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::SaveCorrection { submission, original, heard, written } => {
                let result = self.save_correction(original.as_ref(), &heard, &written);
                self.send(Update::CorrectionSaved { submission, applied: result.is_ok() });
                result?;
                self.notice("Correction saved for future transcription.");
            }
            Request::RemoveWord(heard) => {
                let mut next = self.settings.clone();
                next.vocabulary.retain(|(h, _)| h != &heard);
                self.save(next)?;
            }
            Request::Import(paths) => self.begin_import(paths, None)?,
            Request::ImportWithOptions { paths, speaker_model } => self.begin_import(paths, speaker_model)?,
            Request::Imported(result) => {
                let selection = self.importing.take();
                let (jobs, mut skipped) = result?;
                let mut count = 0;
                for job in jobs {
                    let id = job.id.clone();
                    // Discovery can finish after a cancellation, retry or publication for the same job. The controller's newer state takes precedence.
                    let job = self.catalog.get(&id).cloned().unwrap_or(job);
                    if self.busy(&id) || job.status == JobStatus::Completed
                        || selection.as_ref().is_some_and(|s| s.retried_after_start.contains(&id))
                    {
                        continue;
                    }
                    let title = source_title(&job);
                    let cfg = selection.as_ref().map_or_else(|| job.selection.clone(), |s| s.engine.clone());
                    let meeting_model = selection.as_ref().map_or_else(
                        || job.import_speaker_model.clone(),
                        |selection| selection.speaker_model.clone(),
                    );
                    match self.queue_job_with_meeting(job, &cfg, false, meeting_model) {
                        Ok(()) => {
                            if let Some(selection) = &selection {
                                self.retry_policies.insert(id, selection.policy);
                            }
                            count += 1;
                        }
                        Err(error) => skipped.push(format!("{title}: {error}")),
                    }
                }
                self.publish_catalog();
                let notice = format!("{count} audio files queued; {} skipped.", skipped.len());
                #[cfg(any(test, feature = "workspace-ui"))]
                self.send(Update::SkippedImports(skipped));
                #[cfg(not(any(test, feature = "workspace-ui")))]
                let notice = if skipped.is_empty() { notice } else { format!("{notice}\n{}", skipped.join("\n")) };
                self.notice(notice);
            }
            Request::CancelImport(id) => self.cancel_import(&id),
            Request::SetImportMeeting { id, enabled } => self.set_import_meeting(&id, enabled)?,
            Request::Open(id) | Request::OpenQueued(id) => self.open_result(id, queued_result, None)?,
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::OpenWorkspaceResult { id, queued, request_id } => self.open_result(id, queued, Some(request_id))?,
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::OpenVersion { id, transcript_id, request_id } => {
                self.open_version(id, transcript_id, request_id)?;
            }
            Request::PickTranscript { request_id, id } => {
                // Even a missing result must release this particular pending picker action, not a later one for the same job.
                if let Err(e) = self.completed_job(&id).and_then(|_| {
                    self.read(ReadRequest::Pick {
                        request_id,
                        id: id.clone(),
                    })
                }) {
                    self.send(Update::PickedTranscript {
                        request_id,
                        id,
                        result: Err(e.to_string()),
                    });
                }
            }
            search @ (Request::SearchHistory { .. } | Request::SearchLibrary { .. }) => {
                let (request_id, query, offset, limit, filter) = match search {
                    Request::SearchHistory { request_id, query, offset, limit, imports_only } => (
                        request_id, query, offset, limit,
                        if imports_only { HistoryFilter::Imports } else { HistoryFilter::All },
                    ),
                    Request::SearchLibrary { request_id, query, offset, limit, filter } =>
                        (request_id, query, offset, limit, filter),
                    _ => unreachable!(),
                };
                let entries = self.history_snapshot();
                self.searches.retain(|_, flag| flag.strong_count() != 0);
                let cancelled = Arc::new(AtomicBool::new(false));
                self.searches.insert(request_id, Arc::downgrade(&cancelled));
                self.read(ReadRequest::Search {
                    entries,
                    cancelled,
                    request_id,
                    query,
                    offset,
                    limit,
                    filter,
                    include_audio,
                })?;
            }
            Request::CancelSearch(id) => {
                if let Some(cancelled) = self.searches.remove(&id).and_then(|weak| weak.upgrade()) {
                    cancelled.store(true, Ordering::Relaxed);
                }
            }
            Request::Statistics => {
                let entries = self.history_snapshot();
                self.read(ReadRequest::Statistics(entries, self.session_statistics.clone()))?;
            }
            Request::Copy(id) | Request::CopyQueued(id) => {
                if queued_result && self.delivery.joined_groups.contains_key(&id) {
                    (self.copy)(&self.text_for_action(&id, true)?)?;
                    self.notice("Transcript copied.");
                    return Ok(());
                }
                self.completed_job(&id)?;
                if queued_result && let Some(text) = self.immediate.get(&id) {
                    (self.copy)(text)?;
                    self.notice("Transcript copied.");
                } else {
                    self.read(ReadRequest::Copy(id))?;
                }
            }
            Request::ExportTrack {
                id,
                track,
                destination,
            } => {
                if let Err(e) = self.read(ReadRequest::ExportTrack { id, track, destination }) {
                    self.send(Update::track_export_error(format!("Could not start audio export: {e}")));
                }
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::PreparePlayback { id, request, track, cancel } => {
                let store = match self.store() {
                    Ok(store) => store.clone(),
                    Err(error) => {
                        self.send(Update::PlaybackReady { id, request, result: Err(error.into()) });
                        return Ok(());
                    }
                };
                let root = self.root().to_owned();
                let ui = self.ui.clone();
                let selected = id.clone();
                match thread::Builder::new().name("utterlane-playback-files".into()).spawn(move || {
                    let result = history::playback_files(&root, &store, &selected, track, &cancel);
                    if cancel.check().is_ok() {
                        let _ = ui.send(Update::PlaybackReady { id: selected, request, result });
                    }
                }) {
                    Ok(worker) => self.helpers.push(worker),
                    Err(error) => self.send(Update::PlaybackReady { id, request, result: Err(error.into()) }),
                }
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::DeleteTranscript(id) => {
                if let Err(error) = self.delete_transcript(id.clone()) {
                    self.send(Update::TranscriptDeleted { id, result: Err(error.to_string()) });
                }
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::SetPinned { id, transcript_id, target, pinned } => {
                self.update_history_pin(id, transcript_id, target, pinned);
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::Retranscribe { id, transcript_id, use_current_model } => {
                let result = self.retranscribe_history(&id, &transcript_id, use_current_model);
                let version_id = result.as_ref().cloned().unwrap_or_default();
                self.send(Update::RetranscriptionStarted {
                    id,
                    version_id,
                    result: result.map(|_| ()),
                });
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::DeleteHistory { id, transcript_id, scope } => {
                if let Err(error) = self.delete_history(id.clone(), transcript_id, scope) {
                    let versions = self.transcript_versions(&id, &id);
                    let has_audio = self.managed.get(&id).is_some_and(|status| {
                        !status.audio_tracks.is_empty() || status.audio_cleanup_pending
                    });
                    self.send(Update::HistoryDeleted {
                        id,
                        scope,
                        versions,
                        has_audio,
                        result: Err(format!("Could not delete History items: {error}")),
                    });
                }
            }
            Request::Export(id, dest) | Request::ExportQueued(id, dest) => {
                let text = self.text_for_action(&id, queued_result)?;
                if !(queued_result && (self.immediate.contains_key(&id) || self.delivery.joined_groups.contains_key(&id)))
                    && self.note_source(&id).is_none()
                    && dest
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                {
                    // The job ID was validated by result(). One receipt, one intended notebook addition, even after a crash.
                    utterlane_desktop::notes::deliver(
                        &self.root().join("note-delivery").join(&id),
                        &dest,
                        "\n\n",
                        &text,
                    )?;
                } else {
                    save_text_file(&dest, &text)?;
                }
                self.notice(format!("Transcript saved to {}", dest.display()));
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::RecoverSession(id) => {
                self.check_recovery(&id)?;
                if !self.session_retry_available(&id) {
                    self.publish_recovery();
                    return Err(problem("No eligible session-only recovery source is available."));
                }
                self.queue_session_retry(format!("take-{id}"), SessionAudio::Journal)?;
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            Request::RecoverArchived(job) => {
                if !self.catalog.get(&job).is_some_and(|j| matches!(&j.source, JobSource::Take(take) if possible_group(take) == take && format!("take-{take}") == job))
                    || !retention::recovery_status(self.root(), &job, history::now())?.is_some_and(|s| s.can_retry_archived_take())
                {
                    return Err(problem("No eligible retained primary audio is available."));
                }
                self.queue_session_retry(job, SessionAudio::RetainedPrimary)?;
            }
            Request::Transcribe(id) => {
                self.check_recovery(&id)?;
                if !self.takes.get(&id).is_some_and(Take::can_export) {
                    return Err(problem("This take has no verified audio to transcribe."));
                }
                self.queue_take(&id)?;
                self.publish_catalog();
                self.publish_recovery();
            }
            Request::RetryJob(id) => {
                if self.busy(&id) {
                    return Ok(());
                }
                let job = self.store()?.get(&id)?;
                let cfg = self
                    .selection()
                    .ok_or_else(|| problem("Choose a compatible local model to retry."))?;
                self.queue_job(job, &cfg, true)?;
                if self.waiting.contains(&id) {
                    if let Some(selection) = &mut self.importing {
                        selection.retried_after_start.insert(id.clone());
                    }
                    self.retry_policies.insert(id, self.settings.retention_policy());
                }
                self.publish_catalog();
                self.publish_recovery();
            }
            Request::Defer(id) => {
                self.check_recovery(&id)?;
                let mut ids = self.recovery.deferred.clone();
                ids.insert(id);
                self.defer(ids)?;
                self.notice("Take kept privately. Use Review saved recordings to return to it.");
            }
            Request::Review => {
                // Bring one deferred take to the front even when another pending take is already visible.
                if let Some(id) = self
                    .recovery
                    .ids
                    .iter()
                    .find(|id| self.recovery.deferred.contains(*id))
                    .cloned()
                {
                    let mut ids = self.recovery.deferred.clone();
                    ids.remove(&id);
                    self.recovery.reviewing = Some(id);
                    self.defer(ids)?;
                }
            }
            Request::ReviewInterrupted(id) => {
                if !self.recovery.ids.contains(&id) {
                    return Err(problem("This take is no longer available in Recovery."));
                }
                self.recovery.reviewing = Some(id.clone());
                if self.recovery.deferred.contains(&id) {
                    let mut remaining = self.recovery.deferred.clone();
                    remaining.remove(&id);
                    self.defer(remaining)?;
                } else {
                    self.publish_recovery();
                }
            }
            Request::Discard(id) => {
                self.check_recovery(&id)?;
                let current = recording::inspect(self.root(), &id)?;
                if !current.can_discard() || self.takes.get(&id) != Some(&current) {
                    return Err(problem(
                        "Take changed or unavailable. No material discarded.",
                    ));
                }
                recording::discard(self.root(), &id)?;
                #[cfg(any(test, feature = "workspace-ui"))]
                self.send(Update::HomeDiscarded(format!("take-{id}")));
                if let Err(e) = release::set_export_hold(self.root(), possible_group(&id), &id, false) {
                    self.notice(format!("Audio discarded; recovery metadata remains: {e}"));
                }
                self.discarded_group_member(&id);
                self.advance_release(&format!("take-{}", possible_group(&id)), vec![]);
                self.delivery
                    .terminal(&format!("take-{id}"), true, &self.ui, self.copy);
                if id.starts_with("notes-")
                    && let Err(e) = notes::skip(self.root(), &id)
                    && e.kind() != io::ErrorKind::NotFound
                {
                    self.notice(format!(
                        "Audio discarded, but the Notes delivery slot could not be released: {e}"
                    ));
                }
                self.takes.remove(&id);
                #[cfg(any(test, feature = "workspace-ui"))]
                self.recovery.export_outcomes.remove(&id);
                self.text_cache = None;
                self.publish_recovery();
                self.notice(format!("Discarded the confirmed journal: {id}"));
            }
            Request::ExportAudio(id, destination) => {
                self.check_recovery(&id)?;
                let Some(take) = self.takes.get(&id).filter(|take| take.can_export()).cloned() else {
                    return Err(problem("This take has no verified audio to export."));
                };
                // Persist the per-track veto before accepting the save. A failed or interrupted write leaves it in place for retry, including after relaunch.
                let accepted = (|| {
                    let worker = self.archiver.as_ref()
                        .ok_or_else(|| problem("Recovery export unavailable."))?;
                    release::set_export_hold(self.root(), possible_group(&id), &id, true)?;
                    worker.send(ArchiveWork::ExportRecovery { take, destination: destination.clone() })
                        .map_err(|_| problem("Recovery export unavailable."))
                })();
                if let Err(e) = accepted {
                    self.recovery_export_outcome(&id, Err(format!(
                        "Could not export audio to {}: {e}", destination.display()
                    )));
                } else {
                    self.recovery_exports.insert(id.clone());
                    #[cfg(any(test, feature = "workspace-ui"))]
                    self.recovery.export_outcomes.remove(&id);
                }
                self.publish_recovery();
            }
            Request::InstallEngine {
                request_id,
                staged_root,
                identity,
                migrations,
            } => self.install_engine(request_id, staged_root, identity, migrations),
            Request::UseBundledEngine { request_id } => self.use_bundled_engine(request_id),
            Request::Quit => unreachable!(),
        }
        Ok(())
    }

    fn discarded_group_member(&mut self, id: &str) {
        let group = possible_group(id);
        // Never invalidate a pending generation, including an unreadable enrollment that discovery could not load.
        if !fs::symlink_metadata(self.root().join(format!("capture-release-{group}.json")))
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return;
        }
        if let Ok(receipt) = tracks::load_receipt(self.root(), group)
            && receipt.tracks.iter().any(|t| t.journal_id == id)
        {
            self.discarded_tracks.insert(id.to_owned());
            if receipt
                .tracks
                .iter()
                .all(|t| self.discarded_tracks.contains(&t.journal_id))
            {
                match tracks::discard_receipt(self.root(), group) {
                    Ok(()) => {
                        for track in receipt.tracks {
                            self.discarded_tracks.remove(&track.journal_id);
                        }
                    }
                    Err(e) => self.notice(format!("Track receipt retained: {e}")),
                }
            }
        }
    }
}

#[cfg(test)]
mod segmented_track_tests {
    use super::*;

    fn fixture(origin_ms: u64) -> LiveSpeakerResult {
        LiveSpeakerResult::at_origin_for_fixture("take-segmented-track", origin_ms)
    }

    #[test]
    fn switched_away_sessions_still_report_drain_work_without_a_finishing_estimate() {
        let mut track = LiveSpeakerTrack::from_single(
            fixture(0),
            Some(5_000),
            "Speaker labels stopped - earlier labels kept".into(),
        );
        track.push(
            8_000,
            fixture(8_000),
            "Speaker labels from 0:08 - earlier words stay unlabelled".into(),
        );
        track.end_active(Some(12_000), "Speaker labels stopped - earlier labels kept".into());
        assert!(track.live_progress().is_some(), "inactive switched-away sessions still report drain work");
        assert!(!track.live_progress().unwrap().3);
    }

    #[test]
    fn leaving_meeting_without_live_evidence_never_retains_a_full_take_relabel() {
        let model = PathBuf::from("speaker.gguf");
        let stopped = SpeakerRequest::Automatic { model, live: None }.leave_meeting(1_500);
        match &stopped {
            SpeakerRequest::Segmented { track } => {
                assert!(track.sessions.is_empty(), "no live session existed to keep");
                assert!(track.caption().is_none(), "switching away clears the unavailable caption");
                assert!(matches!(stopped.intent(), SpeakerIntent::LiveAttempt));
            }
            _ => panic!("switch-away retained a full-take Automatic relabel request"),
        }
    }

    #[test]
    fn active_failure_notice_takes_precedence_over_an_earlier_stop_notice() {
        let track = LiveSpeakerTrack::from_single(
            fixture(0),
            Some(5_000),
            "Speaker labels stopped — earlier labels kept".into(),
        );
        let job = "take-segmented-track";
        let notice = Some((
            job.to_owned(),
            "Speaker labels unavailable — no speaker model selected. Plain transcription continues.".into(),
        ));
        assert_eq!(
            segmented_speaker_caption(&notice, job, &track).as_deref(),
            Some("Speaker labels unavailable — no speaker model selected. Plain transcription continues.")
        );
        assert_eq!(
            segmented_speaker_caption(&None, job, &track).as_deref(),
            Some("Speaker labels stopped — earlier labels kept")
        );
    }
}

#[cfg(test)]
mod failure_notice_tests {
    use super::transcription_failure_notice;

    /// The exact stderr of the 0.31.2 Windows package on an i7-12700H.
    const AVX512_REFUSAL: &str = "CrispASR model probe failed (exit code: 1): error: this build was compiled for AVX512F/AVX2/FMA/F16C/AVX, but this CPU lacks: AVX512F (host CPU is missing instructions this build emits).";

    #[test]
    fn an_instruction_set_mismatch_does_not_offer_a_model_change_or_retry() {
        let notice = transcription_failure_notice("take-1", AVX512_REFUSAL);
        assert!(notice.contains("Source retained"), "{notice}");
        assert!(notice.contains("AVX512F"), "{notice}");
        assert!(notice.contains("cannot fix an instruction-set mismatch"), "{notice}");
        // The old advice must not survive anywhere in the message, with or
        // without the source-retained clause before it.
        assert!(!notice.contains("choose a model or retry"), "{notice}");
        assert!(!notice.contains("Source retained; choose"), "{notice}");
        assert!(!notice.contains(").."), "double sentence break: {notice}");
    }

    #[test]
    fn an_ordinary_failure_keeps_the_model_and_retry_advice() {
        let notice = transcription_failure_notice(
            "file-2",
            "CrispASR model probe failed (exit code: 1): error: failed to load model: invalid magic",
        );
        assert!(notice.contains("Source retained; choose a model or retry"), "{notice}");
        assert!(!notice.contains("instruction-set mismatch"), "{notice}");
    }
}
