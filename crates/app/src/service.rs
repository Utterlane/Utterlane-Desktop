pub use crate::history::WritingStatistics;
pub mod capture_preferences;
mod delivery;
mod overlap;
use crate::{
    history::{self, Entry, ReadRequest},
    recovery::RecoveryList,
};
use delivery::TakeDelivery;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use utterlane_desktop::{
    app_data::AppData,
    live::{LivePhase, LiveStatus},
    notes::{self, Destination, NotesPreferences},
    recording::{
        self, Evidence, InputStatus, RecordingAwareness, Take, tracks::MultiTrackTake,
        transient::TransientLecture,
    },
    retention::{self, RetainedStatus, RetentionPolicy},
    settings::Settings,
    transcription::{self, EngineSelection, Job, JobSource, JobStatus, JobStore},
    vocabulary::Vocabulary,
};

pub type Row = (String, String, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOrigin {
    Home,
    Hud,
    Shortcut,
}

pub enum Request {
    ChooseOverlap {
        earlier: String,
        later: String,
        append: bool,
    },
    Start,
    StartFrom(CaptureOrigin),
    HourlyReminders(bool),
    Archived {
        id: String,
        warnings: Vec<String>,
    },
    RecheckJob(String),
    CapturePreference(capture_preferences::CapturePreference),
    RetentionPolicy(RetentionPolicy),
    SpeakerModel(Option<PathBuf>),
    Stop,
    Toggle(Option<platform_actions::Target>),
    Notes,
    NoteDestination(Destination),
    NoteFormat(String, String),
    DeliverNote(String),
    Mode(String),
    RefreshInputs,
    Microphone(String),
    Onboard,
    Configure(PathBuf, PathBuf),
    Configured(io::Result<EngineSelection>),
    Vocabulary(String, String),
    RemoveWord(String),
    Import(Vec<PathBuf>),
    Imported(io::Result<(Vec<Job>, Vec<String>)>),
    Open(String),
    OpenQueued(String),
    CopyQueued(String),
    ExportQueued(String, PathBuf),
    /// Read only. The picker binds this ticket to an explicit selection and its original target.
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
        imports_only: bool,
    },
    ExportTrack {
        id: String,
        track: u16,
        destination: PathBuf,
    },
    Statistics,
    RetryJob(String),
    Export(String, PathBuf),
    Copy(String),
    Transcribe(String),
    Defer(String),
    Review,
    Discard(String),
    ExportAudio(String, PathBuf),
    Quit,
}

pub enum Update {
    OverlapChoices(Vec<(String, String)>),
    Ready,
    Guide,
    Live(String, String),
    HudLive(String, String),
    Meter {
        levels: Vec<u8>,
        warning: Option<String>,
    },
    HourlyReminder(u64),
    CapturePreferences(capture_preferences::CapturePreferences),
    RetentionPolicy(RetentionPolicy),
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
        tracks: Vec<u16>,
    },
    QueuedDetail {
        id: String,
        title: String,
        info: String,
        text: String,
    },
    SpeakerLabels {
        id: String,
        segments: Vec<(u64, u64, Option<u8>, String)>,
    },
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
        can_start: bool,
        status: String,
    },
    ShowHud,
    ClearDraft(String, String),
    Catalog {
        completed: Vec<Row>,
        queue: Vec<Row>,
    },
    Detail {
        id: String,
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
        busy: bool,
        deferred: usize,
    },
    Quit,
}

fn problem(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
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

fn committed_text(root: &Path, take: &Take) -> io::Result<String> {
    let mut text = String::new();
    if take.summary.is_some_and(|s| s.segments > 0) {
        recording::visit_segments(root, &take.id, |_, _, line| {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
            Ok(())
        })?;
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
        JobSource::Take(id) => id.to_owned(),
    }
}

pub(crate) fn live_view(status: &LiveStatus) -> (String, String) {
    let text = status
        .latest
        .as_ref()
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
    let (read_tx, read_rx) = mpsc::channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let reader = {
        let root = workspace.root.clone();
        let ui = ui.clone();
        let tx = tx.clone();
        let stopped = stopped.clone();
        thread::spawn(move || history::run_reader(&root, read_rx, ui, tx, &stopped, copy))
    };
    let (archive_tx, archive_rx) = mpsc::channel::<(JobStore, Job)>();
    let archiver = {
        let tx = tx.clone();
        let root = workspace.root.clone();
        thread::spawn(move || {
            for (store, job) in archive_rx {
                let warnings = history::archive_audio(&root, &store, &job);
                let _ = tx.send(Request::Archived {
                    id: job.id,
                    warnings,
                });
            }
        })
    };
    let mut service = Service {
        workspace,
        ui,
        tx,
        settings: Settings::default(),
        writable: false,
        jobs: None,
        mode: "Dictation".into(),
        inputs: vec![],
        list_inputs,
        list_playback,
        playback: vec![],
        active_preferences: None,
        speaker_model: None,
        job_speakers: BTreeMap::new(),
        label_queue: VecDeque::new(),
        label_worker: None,
        copy,
        delivery: TakeDelivery::default(),
        meter: RecordingAwareness::default(),
        hourly_reminders: true,
        capture: None,
        capture_ready: false,
        takes: BTreeMap::new(),
        recovery: RecoveryList::default(),
        text_cache: None,
        catalog: BTreeMap::new(),
        submission_order: BTreeSet::new(),
        history_entries: None,
        managed: BTreeMap::new(),
        expiries: BTreeSet::new(),
        immediate: BTreeMap::new(),
        retry_policies: BTreeMap::new(),
        reader: read_tx,
        archiver: archive_tx,
        searches: BTreeMap::new(),
        waiting: VecDeque::new(),
        running: None,
        failures: BTreeMap::new(),
        helpers: vec![],
        configuring: false,
        importing: None,
    };
    service.startup();
    loop {
        match inbox.recv_timeout(Duration::from_millis(100)) {
            Ok(Request::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(request) => {
                if let Err(e) = service.handle(request) {
                    service.notice(e);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        service.tick();
    }
    stopped.store(true, Ordering::Relaxed);
    // Drain the microphone before releasing the instance lock. Already enqueued jobs retain their manifests; finish only the one inference already in progress.
    service.notice("Closing: releasing microphone and waiting for active local work.");
    if let Err(e) = service.stop(false) {
        service.notice(e);
    }
    if let Some((id, worker)) = service.running.take() {
        if let Ok(Ok(result)) = worker.join() {
            service.archive_completed(&id);
            if let Some(take) = service.note_source(&id) {
                if let Err(e) = service.deliver_note(&take, &result.corrected) {
                    service.notice(e);
                }
            }
        }
    }
    for worker in service.helpers.drain(..) {
        let _ = worker.join();
    }
    if let Some(worker) = service.label_worker.take() {
        let _ = worker.join();
    }
    drop(service.archiver);
    let _ = archiver.join();
    drop(service.reader);
    let _ = reader.join();
    let _ = service.ui.send(Update::Quit);
}

struct Service {
    workspace: AppData,
    ui: Sender<Update>,
    tx: Sender<Request>,
    settings: Settings,
    writable: bool,
    jobs: Option<JobStore>,
    mode: String,
    inputs: Vec<String>,
    list_inputs: fn() -> io::Result<Vec<String>>,
    list_playback: fn() -> io::Result<Vec<String>>,
    playback: Vec<String>,
    active_preferences: Option<capture_preferences::TakePreferences>,
    speaker_model: Option<PathBuf>,
    job_speakers: BTreeMap<String, PathBuf>,
    label_queue: VecDeque<(String, PathBuf)>,
    label_worker: Option<JoinHandle<()>>,
    copy: fn(&str) -> io::Result<()>,
    delivery: TakeDelivery,
    meter: RecordingAwareness,
    hourly_reminders: bool,
    capture: Option<(String, Capture)>,
    capture_ready: bool,
    takes: BTreeMap<String, Take>,
    recovery: RecoveryList,
    text_cache: Option<(String, String)>,
    catalog: BTreeMap<String, Job>,
    submission_order: BTreeSet<(u128, String)>,
    history_entries: Option<Arc<[Entry]>>,
    managed: BTreeMap<String, RetainedStatus>,
    expiries: BTreeSet<(u64, String)>,
    // Only immediate jobs for which text was explicitly not retained. Never load an expired transcript into this map.
    immediate: BTreeMap<String, String>,
    retry_policies: BTreeMap<String, RetentionPolicy>,
    reader: Sender<(JobStore, ReadRequest)>,
    archiver: Sender<(JobStore, Job)>,
    searches: BTreeMap<u64, Weak<AtomicBool>>,
    waiting: VecDeque<String>,
    running: Option<(String, JoinHandle<io::Result<transcription::JobResult>>)>,
    failures: BTreeMap<String, String>,
    helpers: Vec<JoinHandle<()>>,
    configuring: bool,
    importing: Option<RetentionPolicy>,
}

enum Capture {
    Durable(MultiTrackTake),
    Lecture(TransientLecture),
}

impl Capture {
    fn status(&self) -> InputStatus {
        match self {
            Self::Durable(t) => t.status(),
            Self::Lecture(t) => t.status(),
        }
    }
    fn caption(&self) -> Option<(String, String)> {
        match self {
            Self::Durable(t) => Some(live_view(&t.primary()?.live_monitor()?.snapshot())),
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
        }
    }
    fn take_hourly_reminder(&mut self, enabled: bool) -> Option<u64> {
        match self {
            Self::Durable(t) => t.take_hourly_reminder(enabled),
            Self::Lecture(t) => t.take_hourly_reminder(enabled),
        }
    }
}

fn publish_meter(last: &mut RecordingAwareness, next: RecordingAwareness, ui: &Sender<Update>) {
    if last != &next {
        let _ = ui.send(Update::Meter {
            levels: next.levels.clone(),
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
        delivery.started("a", "Agentic", CaptureOrigin::Home, None, &ui);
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
            delivery.started("b", mode, origin, None, &ui);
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
            warning: Some(recording::RecordingWarning::NoWords),
        };
        publish_meter(&mut last, measured.clone(), &ui);
        publish_meter(&mut last, measured, &ui);
        publish_meter(&mut last, RecordingAwareness::default(), &ui);
        let events: Vec<_> = events.try_iter().collect();
        assert!(
            matches!(&events[..], [Update::Meter{levels,warning:Some(_) },Update::Meter { levels:cleared, warning:None }] if levels == &[9,50] && cleared.is_empty())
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
                match store.scan() {
                    Ok(listing) => {
                        for job in listing.jobs {
                            self.remember_job(job);
                        }
                        if let Some((id, reason)) = listing.unavailable.first() {
                            self.notice(format!("{} job receipts unavailable, including {id}: {reason}. Other results remain accessible.",listing.unavailable.len()));
                        }
                    }
                    Err(e) => self.notice(format!("Could not read all jobs: {e}")),
                }
                self.jobs = Some(store);
            }
            Err(e) => self.notice(format!("Transcription queue unavailable: {e}")),
        }
        self.publish_catalog();
        self.expire_payloads(self.managed.keys().cloned().collect(), history::now());
        self.publish_recovery();
        match Settings::load(self.root()) {
            Ok(settings) => {
                self.settings = settings;
                self.writable = true;
            }
            Err(e) => self.notice(format!(
                "Preferences unreadable; leaving them untouched. Recovery remains available. {e}"
            )),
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
        self.send(Update::Ready);
    }
    fn selection(&self) -> Option<EngineSelection> {
        if !self.writable || self.jobs.is_none() {
            return None;
        }
        Some(EngineSelection {
            executable: self.settings.engine.clone()?,
            model: self.settings.model.clone()?,
            language: self.settings.recognition_language.clone(),
        })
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
            self.settings.retention_policy(false),
        ));
        self.publish_capture_preferences();
    }
    fn save(&mut self, next: Settings) -> io::Result<()> {
        if !self.writable {
            return Err(problem(
                "Preferences cannot be changed until the existing settings file is readable.",
            ));
        }
        next.save(self.root())?;
        self.settings = next;
        self.publish_options();
        self.publish_capture();
        self.publish_recovery();
        Ok(())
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
        self.writable
            && self.capture.is_none()
            && self
                .take_preferences()
                .is_ok_and(|p| p.keep_transcript || p.keep_audio_tracks || p.mode == "Lecture")
    }
    fn publish_capture(&self) {
        let status = if self.capture.is_none()
            && (!self.writable
                || self.take_preferences().is_ok_and(|p| {
                    !p.keep_transcript && !p.keep_audio_tracks && p.mode != "Lecture"
                })) {
            "Capture unavailable: this recorder requires explicit local storage".into()
        } else {
            self.route_status()
        };
        self.send(Update::Capture {
            can_edit_notes: self.writable && self.capture.is_none(),
            mode: self.mode.clone(),
            active: self.capture_ready,
            can_start: self.can_start(),
            status,
        });
    }
    fn busy(&self, job: &str) -> bool {
        self.running.as_ref().is_some_and(|(id, _)| id == job)
            || self.waiting.iter().any(|id| id == job)
    }
    fn remember_job(&mut self, job: Job) {
        if !self.catalog.contains_key(&job.id) {
            self.submission_order
                .insert((history::submission_nanos(self.root(), &job), job.id.clone()));
        }
        if job.status == JobStatus::Completed {
            self.refresh_assets(&job.id, history::now());
        }
        self.history_entries = None;
        self.catalog.insert(job.id.clone(), job);
    }

    fn refresh_assets(&mut self, id: &str, now: u64) {
        if let Some(old) = self.managed.remove(id)
            && let Some(end) = old.next_expiry
        {
            self.expiries.remove(&(end, id.to_owned()));
        }
        let status = match retention::status(self.root(), id, now) {
            Ok(Some(status)) => status,
            Ok(None) => return, // Existing unversioned result: no authority to expire it.
            Err(e) => {
                self.notice(format!("Retention information unavailable for {id}: {e}"));
                RetainedStatus::default()
            }
        };
        if let Some(end) = status.next_expiry {
            self.expiries.insert((end, id.to_owned()));
        }
        self.managed.insert(id.to_owned(), status);
    }

    fn expire_payloads(&mut self, ids: Vec<String>, now: u64) {
        if ids.is_empty() {
            return;
        }
        let root = self.root().to_owned();
        let ui = self.ui.clone();
        self.helpers.push(thread::spawn(move || {
            for id in ids {
                if let Err(e) = retention::expire(&root, &id, now) {
                    let _ = ui.send(Update::Notice(format!(
                        "Could not expire managed History assets for {id}: {e}"
                    )));
                }
            }
        }));
    }

    fn expire_due(&mut self) {
        let now = history::now();
        let mut due = vec![];
        while self.expiries.first().is_some_and(|(end, _)| *end <= now) {
            let (_, id) = self.expiries.pop_first().unwrap();
            self.refresh_assets(&id, now);
            self.send(Update::HistoryChanged { id: id.clone() });
            due.push(id);
        }
        if !due.is_empty() {
            self.history_entries = None;
            self.publish_catalog();
            self.expire_payloads(due, now);
        }
    }

    fn archive_completed(&self, id: &str) {
        if let (Some(store), Some(job)) = (&self.jobs, self.catalog.get(id))
            && self.archiver.send((store.clone(), job.clone())).is_err()
        {
            self.notice("Audio archival worker unavailable. Source audio remains unchanged.");
        }
    }

    fn history_snapshot(&mut self) -> Arc<[Entry]> {
        self.history_entries
            .get_or_insert_with(|| {
                self.submission_order
                    .iter()
                    .rev()
                    .filter_map(|(_, id)| self.catalog.get(id))
                    .filter(|job| job.status == JobStatus::Completed)
                    .filter(|job| {
                        self.managed
                            .get(&job.id)
                            .is_none_or(|s| s.has_text || !s.audio_tracks.is_empty())
                    })
                    .map(|job| {
                        let (imported, personal, seconds) = match &job.source {
                            JobSource::Take(id) => {
                                let personal = matches!(
                                    id.split('-').next(),
                                    Some("dictation" | "notes" | "agentic")
                                );
                                let seconds = self
                                    .takes
                                    .get(id)
                                    .and_then(|t| t.summary)
                                    .filter(|s| s.frames > 0 && s.format.sample_rate > 0)
                                    .map(|s| s.frames as f64 / f64::from(s.format.sample_rate));
                                (false, personal, seconds)
                            }
                            JobSource::File(_) => (true, false, None),
                        };
                        Entry {
                            id: job.id.clone(),
                            title: source_title(job),
                            imported,
                            personal,
                            seconds,
                            has_audio: self
                                .managed
                                .get(&job.id)
                                .is_some_and(|s| !s.audio_tracks.is_empty()),
                        }
                    })
                    .collect()
            })
            .clone()
    }

    fn read(&self, request: ReadRequest) -> io::Result<()> {
        self.reader
            .send((self.store()?.clone(), request))
            .map_err(|_| problem("History reader unavailable."))
    }

    fn text_for_action(&self, id: &str, allow_immediate: bool) -> io::Result<String> {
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

    fn publish_catalog(&self) {
        let mut completed = vec![];
        let mut queue = vec![];
        for (_, id) in self.submission_order.iter().rev() {
            let job = &self.catalog[id];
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
            } else if let Some(reason) = self.failures.get(&job.id) {
                format!("Pending retry · {reason}")
            } else if self.running.as_ref().is_some_and(|(id, _)| id == &job.id) {
                "Transcribing locally".into()
            } else if self.waiting.contains(&job.id) {
                "Queued".into()
            } else if job.status == JobStatus::DamagedResult {
                "Damaged result · source available for explicit retry".into()
            } else {
                "Pending · not running".into()
            };
            let row = (job.id.clone(), source_title(job), detail);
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
        self.send(Update::Catalog { completed, queue });
    }
    fn publish_recovery(&mut self) {
        self.recovery.ids = self
            .takes
            .values()
            .filter(|take| {
                take.can_discard()
                    && !self
                        .catalog
                        .get(&format!("take-{}", take.id))
                        .is_some_and(|j| j.status == JobStatus::Completed)
            })
            .map(|t| t.id.clone())
            .collect();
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
            info = describe(take);
            if !self
                .text_cache
                .as_ref()
                .is_some_and(|(cached, _)| cached == &id)
            {
                match committed_text(self.root(), take) {
                    Ok(value) => self.text_cache = Some((id.clone(), value)),
                    Err(e) => info.push_str(&format!(" · Could not read committed text: {e}")),
                }
            }
            if let Some((cached, value)) = &self.text_cache
                && cached == &id
            {
                text = value.clone();
            }
            loss = format!(
                "Remove the private audio journal and its committed text for {id} only. {info}. Separate exports and completed job results remain."
            );
            can_transcribe = take.can_export() && self.selection().is_some();
            if take.can_export() && !can_transcribe {
                info.push_str(" · Configure a local engine and model in Models to transcribe. Keeping or discarding does not require a model.");
            }
        }
        let busy = self.busy(&format!("take-{id}"));
        self.send(Update::Recovery {
            id,
            title,
            info,
            text,
            loss,
            can_transcribe,
            busy,
            deferred,
        });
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
        if !self.recovery.accepts(id) || self.busy(&format!("take-{id}")) {
            return Err(problem(
                "The recovery selection changed or is busy. Review the current take.",
            ));
        }
        Ok(())
    }
    fn queue_take(&mut self, id: &str) -> io::Result<()> {
        let cfg = self.selection().ok_or_else(|| {
            problem("Choose a local engine and speech model in Models. The take is retained.")
        })?;
        let policy = self.settings.retention_policy(id.starts_with("lecture-"));
        let job = self
            .store()?
            .enqueue_take_with_retention(id, &cfg, policy)?;
        self.retry_policies.insert(job.id.clone(), policy);
        self.queue(job, &cfg)
    }
    fn queue(&mut self, mut job: Job, cfg: &EngineSelection) -> io::Result<()> {
        if self.busy(&job.id) {
            return Ok(());
        }
        if job.status != JobStatus::Completed {
            if &job.selection != cfg {
                job = self.store()?.reselect(&job.id, cfg)?;
            }
            self.waiting.push_back(job.id.clone());
        }
        self.failures.remove(&job.id);
        self.remember_job(job);
        Ok(())
    }
    fn stop(&mut self, transcribe: bool) -> io::Result<()> {
        let Some((id, handle)) = self.capture.take() else {
            return Ok(());
        };
        let preferences = self.active_preferences.take();
        self.capture_ready = false;
        publish_meter(&mut self.meter, RecordingAwareness::default(), &self.ui);
        self.publish_capture();
        let handle = match handle {
            Capture::Durable(handle) => handle,
            Capture::Lecture(handle) => {
                self.delivery.caption(Default::default(), &self.ui);
                if handle.stop().into_iter().any(|route| route.result.is_err()) {
                    self.notice("Lecture ended with a source unavailable. This session did not retain audio or captions.");
                }
                return Ok(());
            }
        };
        let monitor = handle.primary().and_then(|t| t.live_monitor());
        let stopped = handle.stop();
        if let Some(monitor) = monitor {
            let snapshot = monitor.snapshot();
            let (_, status) = live_view(&snapshot);
            self.delivery.caption(
                (
                    String::new(),
                    if snapshot.skipped_frames > 0 || snapshot.error.is_some() {
                        format!("{status}. Final transcription uses saved audio.")
                    } else {
                        String::new()
                    },
                ),
                &self.ui,
            );
        }
        let mut primary_ready = false;
        for track in stopped {
            let journal = track.journal_id;
            if let Some(e) = track.metadata_error {
                self.notice(format!(
                    "Track timing metadata unavailable for {journal}: {e}"
                ));
            }
            match track.result {
                Ok(take) => {
                    if journal == id {
                        primary_ready = take.can_export();
                    }
                    self.takes.insert(journal, take);
                }
                Err(e) => {
                    self.notice(format!(
                        "Track {journal} stopped: {e}. Any committed prefix remains available."
                    ));
                    if let Ok(take) = recording::inspect(self.root(), &journal)
                        && take.summary.is_some()
                    {
                        self.takes.insert(journal, take);
                    }
                }
            }
        }
        self.publish_recovery();
        if transcribe
            && primary_ready
            && let Some(preferences) = preferences
            && let Some(cfg) = preferences.selection
        {
            // The first selected route alone owns recognition. An auxiliary track cannot trigger another note, writing statistic or clipboard action.
            let enqueued = self
                .store()
                .and_then(|s| s.enqueue_take_with_retention(&id, &cfg, preferences.retention))
                .and_then(|job| self.queue(job, &cfg));
            if let Err(error) = enqueued {
                self.delivery
                    .terminal(&format!("take-{id}"), false, &self.ui, self.copy);
                self.job_speakers.remove(&format!("take-{id}"));
                return Err(error);
            }
            self.publish_catalog();
            self.publish_recovery();
        } else {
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
    fn tick(&mut self) {
        self.expire_due();
        if let Some(view) = self.capture.as_ref().and_then(|(_, take)| take.caption()) {
            self.delivery.caption(view, &self.ui);
        }
        if let Some((_, take)) = &self.capture {
            match take.status() {
                InputStatus::Ready if !self.capture_ready => {
                    self.capture_ready = true;
                    self.publish_capture();
                    // Showing a new native window can activate it. Keep a shortcut-captured insertion target undisturbed.
                    if self.settings.auto_hud && !self.delivery.protects_focus() {
                        self.send(Update::ShowHud);
                    }
                }
                InputStatus::Failed(e) => {
                    let err = self.stop(false).err();
                    self.notice(err.map_or_else(|| e.to_string(), |e| e.to_string()));
                }
                _ => (),
            }
        }
        if self.capture_ready
            && let Some((_, take)) = &mut self.capture
        {
            publish_meter(&mut self.meter, take.awareness(), &self.ui);
            if let Some(hour) = take.take_hourly_reminder(self.hourly_reminders) {
                self.send(Update::HourlyReminder(hour));
            }
        }
        if self.running.as_ref().is_some_and(|(_, w)| w.is_finished()) {
            let (id, w) = self.running.take().unwrap();
            match w
                .join()
                .unwrap_or_else(|_| Err(problem("Transcription worker stopped unexpectedly.")))
            {
                Ok(result) => {
                    self.history_entries = None;
                    if let Some(job) = self.catalog.get_mut(&id) {
                        job.status = JobStatus::Completed;
                    }
                    self.refresh_assets(&id, history::now());
                    if let Some(model) = self.job_speakers.remove(&id) {
                        if self.managed.get(&id).is_some_and(|s| s.has_text) {
                            self.label_queue.push_back((id.clone(), model));
                        } else {
                            self.notice("Speaker labels require retained text. The plain result remains available in this session.");
                        }
                    }
                    let temporary = self
                        .managed
                        .get(&id)
                        .is_some_and(|s| s.completed && !s.has_text)
                        && !result.corrected.trim().is_empty();
                    if temporary {
                        self.immediate.insert(id.clone(), result.corrected.clone());
                    }
                    if let Some(take) = self.note_source(&id) {
                        self.delivery.terminal(&id, false, &self.ui, self.copy);
                        if let Err(error) = self.deliver_note(&take, &result.corrected) {
                            self.notice(error);
                        }
                    } else {
                        let delivery =
                            self.delivery
                                .finished(&id, result.corrected, &self.ui, self.copy);
                        let available = if temporary {
                            "for this session"
                        } else {
                            "in History"
                        };
                        self.notice(format!("Transcript ready {available}: {id}.{delivery}"));
                    }
                    self.archive_completed(&id);
                }
                Err(e) => {
                    self.job_speakers.remove(&id);
                    self.delivery.terminal(&id, false, &self.ui, self.copy);
                    self.failures.insert(id.clone(), e.to_string());
                    self.notice(format!(
                        "{id}: {e}. Source retained; choose a model or retry."
                    ));
                }
            }
            self.publish_catalog();
            self.publish_recovery();
        }
        if self.running.is_none()
            && let Some(id) = self.waiting.pop_front()
        {
            let retry_policy = self.retry_policies.remove(&id);
            let started = Vocabulary::new(&self.settings.vocabulary)
                .map_err(io::Error::other)
                .and_then(|v| match retry_policy {
                    Some(policy) => self.store()?.spawn_with_retention(&id, v, policy),
                    None => self.store()?.spawn(&id, v),
                });
            match started {
                Ok(worker) => self.running = Some((id, worker)),
                Err(e) => {
                    self.delivery.terminal(&id, false, &self.ui, self.copy);
                    self.failures.insert(id, e.to_string());
                    self.notice(e);
                }
            }
            self.publish_catalog();
            self.publish_recovery();
        }
        self.helpers.retain(|w| !w.is_finished());
        if self.label_worker.as_ref().is_some_and(|w| w.is_finished()) {
            let _ = self.label_worker.take().unwrap().join();
        }
        if self.label_worker.is_none()
            && let Some((id, model)) = self.label_queue.pop_front()
            && let Some(store) = self.jobs.clone()
        {
            let ui = self.ui.clone();
            self.label_worker = Some(thread::spawn(move || {
                let result = (|| {
                    let plain = store
                        .result(&id)?
                        .ok_or_else(|| problem("Plain transcript is no longer retained."))?;
                    let segments = store.run_speaker_labels(&id, &model, &plain)?;
                    Ok::<_, io::Error>(
                        segments
                            .into_iter()
                            .map(|s| (s.start_ms, s.end_ms, s.speaker, s.text))
                            .collect(),
                    )
                })();
                let _ = ui.send(match result {
                    Ok(segments)=>Update::SpeakerLabels{id,segments},
                    Err(e)=>Update::Notice(format!("Optional speaker labels unavailable for {id}: {e}. Plain transcription is independent.")),
                });
            }));
        }
    }
}

impl Service {
    fn note_source(&self, job: &str) -> Option<String> {
        match &self.catalog.get(job)?.source {
            JobSource::Take(id) if id.starts_with("notes-") => Some(id.clone()),
            _ => None,
        }
    }
    fn deliver_note(&self, take: &str, text: &str) -> io::Result<()> {
        let path = notes::deliver_take(self.root(),take,Some(text)).map_err(|e|problem(format!("Note delivery for {take} was not confirmed: {e}. Final text remains in History; use Retry note delivery or Save as a new file.")))?;
        self.notice(format!("Note delivered to {}", path.display()));
        Ok(())
    }
    fn start(
        &mut self,
        origin: CaptureOrigin,
        target: Option<platform_actions::Target>,
    ) -> io::Result<()> {
        if self.capture.is_some() {
            return Ok(());
        }
        if !self.can_start() {
            return Err(problem(
                "Recording is unavailable. Check input, mode and local retention settings.",
            ));
        }
        let preferences = self.take_preferences()?;
        if preferences.mode == "Lecture"
            && !preferences.keep_transcript
            && !preferences.keep_audio_tracks
        {
            // Deliberately choose this before creating any ID, journal, route receipt, notebook slot or job. Failure never falls back to saved recording.
            let handle = TransientLecture::start(
                preferences.native_sources(),
                preferences.selection.clone(),
            )?;
            self.delivery.started("", "Lecture", origin, None, &self.ui);
            self.active_preferences = Some(preferences);
            self.capture = Some((String::new(), Capture::Lecture(handle)));
            self.publish_capture();
            return Ok(());
        }
        let mode = self.mode.to_ascii_lowercase();
        let started = SystemTime::now();
        let now = started
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let id = format!("{mode}-{now}");
        let planned = if self.mode == "Notes" {
            match self.settings.notes.as_ref() {
                Some(prefs) => match notes::prepare(self.root(), &id, started, prefs) {
                    Ok(_) => true,
                    Err(e) => {
                        self.notice(format!("Note destination unavailable: {e}. Recording locally; export the final text from History."));
                        false
                    }
                },
                None => {
                    self.notice(
                        "No Notes destination selected. Recording locally; export from History.",
                    );
                    false
                }
            }
        } else {
            false
        };
        let handle = MultiTrackTake::start(
            self.root(),
            &id,
            preferences.native_sources(),
            preferences.selection.clone(),
        );
        let handle = match handle {
            Ok(handle) => handle,
            Err(e) => {
                if planned
                    && recording::discover(self.root())
                        .is_ok_and(|takes| !takes.iter().any(|take| take.id == id))
                {
                    notes::skip(self.root(), &id).map_err(|skip|problem(format!("Microphone start failed: {e}. Could not release the notebook slot for {id}: {skip}")))?;
                }
                return Err(e);
            }
        };
        self.delivery
            .started(&id, &self.mode, origin, target, &self.ui);
        if preferences.speaker_labels {
            if let Some(model) = &self.speaker_model {
                self.job_speakers
                    .insert(format!("take-{id}"), model.clone());
            } else {
                self.notice("Speaker labels unavailable: no verified speaker model selected. Recording and plain transcription continue.");
            }
        }
        self.active_preferences = Some(preferences);
        self.capture = Some((id, Capture::Durable(handle)));
        self.publish_capture();
        Ok(())
    }

    fn handle(&mut self, request: Request) -> io::Result<()> {
        let include_audio = matches!(&request, Request::SearchLibrary { .. });
        let queued_result = matches!(
            &request,
            Request::OpenQueued(_) | Request::CopyQueued(_) | Request::ExportQueued(..)
        );
        match request {
            Request::ChooseOverlap {
                earlier,
                later,
                append,
            } => self
                .delivery
                .choose(&earlier, &later, append, &self.ui, self.copy),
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
                self.deliver_note(&take, &self.text_for_action(&id, true)?)?;
            }
            Request::Start => self.start(CaptureOrigin::Hud, None)?,
            Request::StartFrom(origin) => self.start(origin, None)?,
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
            Request::Archived { id, warnings } => {
                if self.completed_job(&id).is_ok() {
                    self.refresh_assets(&id, history::now());
                    self.history_entries = None;
                    self.publish_catalog();
                }
                for warning in warnings {
                    self.notice(warning);
                }
            }
            Request::SpeakerModel(model) => self.speaker_model = model,
            Request::CapturePreference(change) => self.set_capture_preference(change)?,
            Request::RetentionPolicy(policy) => {
                let mut next = self.settings.clone();
                next.keep_history = policy.text.is_some();
                next.keep_audio = policy.audio.is_some();
                if let Some(window) = policy.text {
                    next.text_retention = window;
                }
                if let Some(window) = policy.audio {
                    next.audio_retention = window;
                }
                next.import_max_seconds = policy.import_max_seconds;
                next.import_max_mb = policy.import_max_mb;
                // Settings::save validates both numeric limits before replacing the existing file.
                self.save(next)?;
                self.refresh_inputs()?;
            }
            Request::Stop => self.stop(true)?,
            Request::Toggle(target) => {
                if self.capture.is_some() {
                    self.stop(true)?;
                } else {
                    self.start(CaptureOrigin::Shortcut, target)?;
                }
            }
            Request::Notes => {
                if self.capture.is_none() {
                    self.mode = "Notes".into();
                    self.publish_capture();
                    self.start(CaptureOrigin::Shortcut, None)?;
                } else if self.mode == "Notes" {
                    self.stop(true)?;
                } else {
                    return Err(problem("Stop the current take before starting Notes."));
                }
            }
            Request::Mode(mode) => {
                if self.capture.is_none()
                    && matches!(
                        mode.as_str(),
                        "Dictation" | "Meeting" | "Lecture" | "Notes" | "Agentic"
                    )
                {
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
            Request::Configure(executable, model) => {
                if self.configuring || !self.writable {
                    return Err(problem(
                        "Model selection unavailable or already in progress.",
                    ));
                }
                let tx = self.tx.clone();
                self.notice("Checking the selected local CrispASR executable and model…");
                self.configuring = true;
                self.helpers.push(thread::spawn(move || {
                    let result = local_asr::CrispAsr::new(&executable, &model)
                        .map_err(io::Error::other)
                        .map(|_| EngineSelection {
                            executable,
                            model,
                            language: None,
                        });
                    let _ = tx.send(Request::Configured(result));
                }));
            }
            Request::Configured(result) => {
                self.configuring = false;
                let cfg = result?;
                let mut next = self.settings.clone();
                next.engine = Some(cfg.executable);
                next.model = Some(cfg.model);
                self.save(next)?;
                self.notice("Local model selected. Recognition runs on saved audio.");
            }
            Request::Vocabulary(heard, written) => {
                let (h, w) = (heard.trim(), written.trim());
                if h.is_empty() || w.is_empty() {
                    return Err(problem("Enter both the heard phrase and its replacement."));
                }
                let mut next = self.settings.clone();
                if next
                    .vocabulary
                    .iter()
                    .any(|(old, _)| old.to_lowercase() == h.to_lowercase())
                {
                    return Err(problem(
                        "This phrase already has a correction; remove the old correction before replacing it.",
                    ));
                }
                next.vocabulary.push((h.into(), w.into()));
                Vocabulary::new(&next.vocabulary).map_err(io::Error::other)?;
                self.save(next)?;
                self.send(Update::ClearDraft(heard, written));
                self.notice("Correction saved for future transcription.");
            }
            Request::RemoveWord(heard) => {
                let mut next = self.settings.clone();
                next.vocabulary.retain(|(h, _)| h != &heard);
                self.save(next)?;
            }
            Request::Import(paths) => {
                if self.importing.is_some() {
                    return Err(problem("An import selection is already being queued."));
                }
                let cfg = self.selection().ok_or_else(|| {
                    problem(
                        "Configure the local speech model and engine before importing WAV audio.",
                    )
                })?;
                let store = self.store()?.clone();
                let policy = self.settings.retention_policy(false);
                let tx = self.tx.clone();
                self.importing = Some(policy);
                self.notice("Inspecting local audio files…");
                self.helpers.push(thread::spawn(move || {
                    let mut queued = vec![];
                    let mut skipped = vec![];
                    let mut seen = BTreeSet::new();
                    // A user explicitly picking the same file again after a failed or interrupted import retries its pending job rather than creating another transcript.
                    let pending: BTreeMap<_, _> = match store.list() {
                        Ok(jobs) => jobs
                            .into_iter()
                            .filter_map(|job| match &job.source {
                                JobSource::File(file) if job.status != JobStatus::Completed => {
                                    Some((file.clone(), job))
                                }
                                _ => None,
                            })
                            .collect(),
                        Err(e) => {
                            let _ = tx.send(Request::Imported(Err(e)));
                            return;
                        }
                    };
                    for path in paths {
                        match transcription::discover(&path) {
                            Ok(discovery) => {
                                skipped.extend(
                                    discovery.skipped.into_iter().map(|(file, reason)| {
                                        format!("{}: {reason}", file.display())
                                    }),
                                );
                                for file in discovery.files {
                                    if seen.insert(file.clone()) {
                                        let job = match pending.get(&file) {
                                            Some(job) if job.selection != cfg => {
                                                store.reselect(&job.id, &cfg)
                                            }
                                            Some(job) => Ok(job.clone()),
                                            None => store
                                                .enqueue_file_with_retention(&file, &cfg, policy),
                                        };
                                        match job {
                                            Ok(job) => queued.push(job),
                                            Err(e) => {
                                                skipped.push(format!("{}: {e}", file.display()))
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => skipped.push(format!("{}: {e}", path.display())),
                        }
                    }
                    let _ = tx.send(Request::Imported(Ok((queued, skipped))));
                }));
            }
            Request::Imported(result) => {
                let policy = self.importing.take();
                let (jobs, skipped) = result?;
                let count = jobs.len();
                for job in jobs {
                    let cfg = job.selection.clone();
                    if job.status != JobStatus::Completed
                        && let Some(policy) = policy
                    {
                        self.retry_policies.insert(job.id.clone(), policy);
                    }
                    self.queue(job, &cfg)?;
                }
                self.publish_catalog();
                self.notice(format!(
                    "{count} WAV files queued; {} skipped. {}",
                    skipped.len(),
                    skipped.first().map(String::as_str).unwrap_or("")
                ));
            }
            Request::Open(id) | Request::OpenQueued(id) => {
                let title = source_title(self.completed_job(&id)?);
                if queued_result && let Some(text) = self.immediate.get(&id) {
                    self.send(Update::QueuedDetail {
                        id,
                        title,
                        info: "Immediate transcript · available only in this session".into(),
                        text: text.clone(),
                    });
                } else {
                    self.read(ReadRequest::Open {
                        id,
                        title,
                        queued: queued_result,
                    })?;
                }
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
            Request::SearchHistory {
                request_id,
                query,
                offset,
                limit,
                imports_only,
            }
            | Request::SearchLibrary {
                request_id,
                query,
                offset,
                limit,
                imports_only,
            } => {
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
                    imports_only,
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
                self.read(ReadRequest::Statistics(entries))?;
            }
            Request::Copy(id) | Request::CopyQueued(id) => {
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
                self.completed_job(&id)?;
                self.read(ReadRequest::ExportTrack {
                    id,
                    track,
                    destination,
                })?;
            }
            Request::Export(id, dest) | Request::ExportQueued(id, dest) => {
                let text = self.text_for_action(&id, queued_result)?;
                if self.note_source(&id).is_none()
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
                    use std::io::Write;
                    let mut staged = tempfile::NamedTempFile::new_in(
                        dest.parent()
                            .ok_or_else(|| problem("Select a local destination."))?,
                    )?;
                    staged.write_all(text.as_bytes())?;
                    staged.as_file().sync_all()?;
                    staged.persist_noclobber(&dest)?;
                }
                self.notice(format!("Transcript saved to {}", dest.display()));
            }
            Request::Transcribe(id) => {
                self.check_recovery(&id)?;
                self.queue_take(&id)?;
                self.publish_catalog();
                self.publish_recovery();
            }
            Request::RetryJob(id) => {
                let job = self.store()?.get(&id)?;
                if !self.busy(&id) && job.status != JobStatus::Completed {
                    self.retry_policies.insert(
                        id.clone(),
                        self.settings.retention_policy(
                            matches!(&job.source,JobSource::Take(t) if t.starts_with("lecture-")),
                        ),
                    );
                }
                let cfg = self
                    .selection()
                    .ok_or_else(|| problem("Choose a compatible local model to retry."))?;
                self.queue(job, &cfg)?;
                self.publish_catalog();
                self.publish_recovery();
            }
            Request::Defer(id) => {
                self.check_recovery(&id)?;
                let mut ids = self.recovery.deferred.clone();
                ids.insert(id);
                self.defer(ids)?;
                self.notice(
                    "Take kept privately. Open History → Review interrupted takes to return to it.",
                );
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
            Request::Discard(id) => {
                self.check_recovery(&id)?;
                let current = recording::inspect(self.root(), &id)?;
                if !current.can_discard() || self.takes.get(&id) != Some(&current) {
                    return Err(problem(
                        "Take changed or unavailable. No material discarded.",
                    ));
                }
                recording::discard(self.root(), &id)?;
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
                self.text_cache = None;
                self.publish_recovery();
                self.notice(format!("Discarded the confirmed journal: {id}"));
            }
            Request::ExportAudio(id, dest) => {
                self.check_recovery(&id)?;
                recording::export_wav(self.root(), &id, &dest)?;
                self.notice(format!("Verified audio exported to {}", dest.display()));
            }
            Request::Quit => unreachable!(),
        }
        Ok(())
    }
}
