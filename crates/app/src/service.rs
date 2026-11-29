use crate::recovery::RecoveryList;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use utterlane_desktop::{
    app_data::AppData,
    live::{LivePhase, LiveStatus},
    notes::{self, Destination, NotesPreferences},
    recording::{self, Evidence, InputStatus, RunningTake, Take},
    settings::Settings,
    transcription::{self, EngineSelection, Job, JobSource, JobStatus, JobStore},
    vocabulary::Vocabulary,
};

pub type Row = (String, String, String);

pub enum Request {
    Start,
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
    Ready,
    Guide,
    Live(String, String),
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
    run_with_inputs(workspace, inbox, tx, ui, || {
        utterlane_audio_input::list_input_devices().map_err(io::Error::other)
    });
}

pub(crate) fn run_with_inputs(
    workspace: AppData,
    inbox: Receiver<Request>,
    tx: Sender<Request>,
    ui: Sender<Update>,
    list_inputs: fn() -> io::Result<Vec<String>>,
) {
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
        last_live: (String::new(), String::new()),
        capture: None,
        capture_ready: false,
        takes: BTreeMap::new(),
        recovery: RecoveryList::default(),
        text_cache: None,
        catalog: BTreeMap::new(),
        waiting: VecDeque::new(),
        running: None,
        failures: BTreeMap::new(),
        targets: BTreeMap::new(),
        helpers: vec![],
        configuring: false,
        importing: false,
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
    // Drain the microphone before releasing the instance lock. Already enqueued jobs retain their manifests; finish only the one inference already in progress.
    service.notice("Closing: releasing microphone and waiting for active local work.");
    if let Some((_, take)) = service.capture.take() {
        if let Err(e) = take.stop() {
            service.notice(format!("Capture ended with a retained prefix: {e}"));
        }
    }
    if let Some((id, worker)) = service.running.take() {
        if let Ok(Ok(result)) = worker.join() {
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
    last_live: (String, String),
    capture: Option<(String, RunningTake)>,
    capture_ready: bool,
    takes: BTreeMap<String, Take>,
    recovery: RecoveryList,
    text_cache: Option<(String, String)>,
    catalog: BTreeMap<String, Job>,
    waiting: VecDeque<String>,
    running: Option<(String, JoinHandle<io::Result<transcription::JobResult>>)>,
    failures: BTreeMap<String, String>,
    targets: BTreeMap<String, platform_actions::Target>,
    helpers: Vec<JoinHandle<()>>,
    configuring: bool,
    importing: bool,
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
                        self.catalog = listing
                            .jobs
                            .into_iter()
                            .map(|j| (j.id.clone(), j))
                            .collect();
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
        if !self.writable || !self.settings.keep_history || self.jobs.is_none() {
            return None;
        }
        Some(EngineSelection {
            executable: self.settings.engine.clone()?,
            model: self.settings.model.clone()?,
            language: None,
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
        let found = if self.writable && self.settings.keep_history {
            (self.list_inputs)()
        } else {
            Ok(vec![])
        };
        self.inputs = found.as_ref().cloned().unwrap_or_default();
        self.send(Update::Inputs(self.inputs.clone()));
        self.publish_capture();
        found.map(|_| ())
    }
    fn can_start(&self) -> bool {
        self.writable
            && self.settings.keep_history
            && self.capture.is_none()
            && self.mode != "Lecture"
            && self
                .settings
                .microphone
                .as_ref()
                .map_or(!self.inputs.is_empty(), |name| {
                    self.inputs.iter().filter(|n| *n == name).count() == 1
                })
    }
    fn publish_capture(&self) {
        let status = if self.capture_ready {
            format!(
                "Recording · {}",
                self.settings
                    .microphone
                    .as_deref()
                    .unwrap_or("system default microphone")
            )
        } else if self.capture.is_some() {
            "Opening input; awaiting first saved audio block".into()
        } else if self.mode == "Lecture" {
            "System playback capture and live captions unavailable".into()
        } else if !self.writable || !self.settings.keep_history {
            "Capture unavailable: this recorder requires explicit local storage".into()
        } else if !self.can_start() {
            "Input unavailable · refresh microphones in Settings".into()
        } else {
            "Microphone ready to start".into()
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
    fn publish_catalog(&self) {
        let mut completed = vec![];
        let mut queue = vec![];
        for job in self.catalog.values().rev() {
            let detail = if job.status == JobStatus::Completed {
                "Completed".into()
            } else if let Some(reason) = self.failures.get(&job.id) {
                format!("Pending retry · {reason}")
            } else if self.running.as_ref().is_some_and(|(id, _)| id == &job.id) {
                "Transcribing locally".into()
            } else if self.waiting.contains(&job.id) {
                "Queued".into()
            } else {
                "Pending · not running".into()
            };
            let row = (job.id.clone(), source_title(job), detail);
            if job.status == JobStatus::Completed {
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
        let job = self.store()?.enqueue_take(id, &cfg)?;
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
        self.catalog.insert(job.id.clone(), job);
        Ok(())
    }
    fn stop(&mut self, transcribe: bool) -> io::Result<()> {
        let Some((id, handle)) = self.capture.take() else {
            return Ok(());
        };
        self.capture_ready = false;
        self.publish_capture();
        let monitor = handle.live_monitor();
        let stopped = handle.stop();
        if let Some(monitor) = monitor {
            let snapshot = monitor.snapshot();
            let (_, status) = live_view(&snapshot);
            self.update_live((
                String::new(),
                if snapshot.skipped_frames > 0 || snapshot.error.is_some() {
                    format!("{status}. Final transcription uses saved audio.")
                } else {
                    String::new()
                },
            ));
        }
        match stopped {
            Ok(take) => {
                self.takes.insert(id.clone(), take);
            }
            Err(e) => {
                self.targets.remove(&format!("take-{id}"));
                if let Ok(take) = recording::inspect(self.root(), &id) {
                    self.takes.insert(id, take);
                }
                self.publish_recovery();
                return Err(problem(format!(
                    "Capture stopped: {e}. Any committed prefix was retained."
                )));
            }
        }
        self.publish_recovery();
        if transcribe && self.selection().is_some() {
            if let Err(error) = self.queue_take(&id) {
                self.targets.remove(&format!("take-{id}"));
                return Err(error);
            }
            self.publish_catalog();
            self.publish_recovery();
        } else {
            self.targets.remove(&format!("take-{id}"));
        }
        Ok(())
    }
    fn tick(&mut self) {
        if let Some(monitor) = self
            .capture
            .as_ref()
            .and_then(|(_, take)| take.live_monitor())
        {
            self.update_live(live_view(&monitor.snapshot()));
        }
        if let Some((id, take)) = &self.capture {
            match take.status() {
                InputStatus::Ready if !self.capture_ready => {
                    self.capture_ready = true;
                    self.publish_capture();
                    // Showing a new native window can activate it. Keep a shortcut-captured insertion target undisturbed.
                    if self.settings.auto_hud && !self.targets.contains_key(&format!("take-{id}")) {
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
        if self.running.as_ref().is_some_and(|(_, w)| w.is_finished()) {
            let (id, w) = self.running.take().unwrap();
            match w
                .join()
                .unwrap_or_else(|_| Err(problem("Transcription worker stopped unexpectedly.")))
            {
                Ok(result) => {
                    if let Some(job) = self.catalog.get_mut(&id) {
                        job.status = JobStatus::Completed;
                    }
                    if let Some(take) = self.note_source(&id) {
                        self.targets.remove(&id);
                        if let Err(error) = self.deliver_note(&take, &result.corrected) {
                            self.notice(error);
                        }
                    } else {
                        let delivery = self.targets.remove(&id).map(|target| {
                        match platform_actions::insert_text(&target,&result.corrected) {
                            platform_actions::Insertion::Submitted => " Text submitted to the original control.",
                            platform_actions::Insertion::Fallback(_) => " Destination unavailable. Use Copy text in History.",
                            platform_actions::Insertion::Unconfirmed => " Insertion unconfirmed. Check the destination before copying; insertion will not be retried.",
                        }
                    }).unwrap_or("");
                        self.notice(format!("Transcript ready in History: {id}.{delivery}"));
                    }
                }
                Err(e) => {
                    self.targets.remove(&id);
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
            let started = Vocabulary::new(&self.settings.vocabulary)
                .map_err(io::Error::other)
                .and_then(|v| self.store()?.spawn(&id, v));
            match started {
                Ok(worker) => self.running = Some((id, worker)),
                Err(e) => {
                    self.failures.insert(id, e.to_string());
                    self.notice(e);
                }
            }
            self.publish_catalog();
            self.publish_recovery();
        }
        self.helpers.retain(|w| !w.is_finished());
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
    fn update_live(&mut self, view: (String, String)) {
        if self.last_live != view {
            self.send(Update::Live(view.0.clone(), view.1.clone()));
            self.last_live = view;
        }
    }
    fn start(&mut self, target: Option<platform_actions::Target>) -> io::Result<()> {
        if self.capture.is_some() {
            return Ok(());
        }
        if !self.can_start() {
            return Err(problem(
                "Recording is unavailable. Check input, mode and local retention settings.",
            ));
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
        let mic = self.settings.microphone.as_deref();
        let handle = match (&self.settings.engine, &self.settings.model) {
            (Some(executable), Some(model)) => RunningTake::start_with_live(
                self.root(),
                &id,
                mic,
                EngineSelection {
                    executable: executable.clone(),
                    model: model.clone(),
                    language: None,
                },
            ),
            _ => RunningTake::start(self.root(), &id, mic),
        };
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
        self.update_live(Default::default());
        if matches!(self.mode.as_str(), "Dictation" | "Agentic")
            && let Some(target) = target
        {
            self.targets.insert(format!("take-{id}"), target);
        }
        self.capture = Some((id, handle));
        self.publish_capture();
        Ok(())
    }

    fn handle(&mut self, request: Request) -> io::Result<()> {
        match request {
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
                let result = self
                    .store()?
                    .result(&id)?
                    .ok_or_else(|| problem("Final transcript unavailable."))?;
                self.deliver_note(&take, &result.corrected)?;
            }
            Request::Start => self.start(None)?,
            Request::Stop => self.stop(true)?,
            Request::Toggle(target) => {
                if self.capture.is_some() {
                    self.stop(true)?;
                } else {
                    self.start(target)?;
                }
            }
            Request::Notes => {
                if self.capture.is_none() {
                    self.mode = "Notes".into();
                    self.publish_capture();
                    self.start(None)?;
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
                    self.publish_capture();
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
                if self.importing {
                    return Err(problem("An import selection is already being queued."));
                }
                let cfg = self.selection().ok_or_else(|| {
                    problem(
                        "Configure the local speech model and engine before importing WAV audio.",
                    )
                })?;
                let store = self.store()?.clone();
                let tx = self.tx.clone();
                self.importing = true;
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
                                JobSource::File(file) if job.status == JobStatus::Pending => {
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
                                            None => store.enqueue_file(&file, &cfg),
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
                self.importing = false;
                let (jobs, skipped) = result?;
                let count = jobs.len();
                for job in jobs {
                    let cfg = job.selection.clone();
                    self.queue(job, &cfg)?;
                }
                self.publish_catalog();
                self.notice(format!(
                    "{count} WAV files queued; {} skipped. {}",
                    skipped.len(),
                    skipped.first().map(String::as_str).unwrap_or("")
                ));
            }
            Request::Open(id) => {
                let job = self.store()?.get(&id)?;
                let result = self
                    .store()?
                    .result(&id)?
                    .ok_or_else(|| problem("This job has no committed transcript yet."))?;
                self.send(Update::Detail {
                    title: source_title(&job),
                    id,
                    info: result
                        .recovery_warning
                        .unwrap_or_else(|| "Completed local transcription".into()),
                    text: result.corrected,
                });
            }
            Request::Copy(id) => {
                let result = self
                    .store()?
                    .result(&id)?
                    .ok_or_else(|| problem("No completed text to copy."))?;
                platform_actions::copy_text(&result.corrected)?;
                self.notice("Transcript copied.");
            }
            Request::Export(id, dest) => {
                let result = self
                    .store()?
                    .result(&id)?
                    .ok_or_else(|| problem("No completed transcript to save."))?;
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
                        &result.corrected,
                    )?;
                } else {
                    use std::io::Write;
                    let mut staged = tempfile::NamedTempFile::new_in(
                        dest.parent()
                            .ok_or_else(|| problem("Select a local destination."))?,
                    )?;
                    staged.write_all(result.corrected.as_bytes())?;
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
