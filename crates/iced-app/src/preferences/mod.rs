//! Shared native Settings state. Picker ownership, window focus, and service transport stay with the application.

mod diagnostics;
mod hotkeys;
mod reminders;
mod retention;
mod routes;
mod storage;
#[cfg(test)]
mod tests;
mod view;
pub(crate) use view::{DIAGNOSTICS_OPEN_ID, MODEL_CANCEL_ID, MODEL_CONFIRM_SCOPE, SETTINGS_CLOSE_ID, SETTINGS_CONTENT_SCOPE, SETTINGS_FOCUS_SCOPE, catalog_control_id};

pub use diagnostics::{DiagnosticFailure, TransferStage};
pub use reminders::ReminderAction;
use iced::widget::text_editor;
use platform_actions::{Bindings, Chord, Shortcut};
pub use retention::RetentionMessage;
pub use routes::RouteMessage;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
pub use storage::ThemeChoice;
use storage::UiSettings;
use utterlane_controller::service::{Request, Update};
use utterlane_desktop::{
    notes::{Destination, NotesPreferences},
    vocabulary::Vocabulary,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    General,
    Hotkeys,
    Floating,
    Reminders,
    Capture,
    Models,
    Vocabulary,
    Audio,
    Engine,
    Advanced,
    Storage,
    About,
}

#[derive(Debug, Clone, Copy)]
pub enum AboutLink {
    License,
    Repository,
    Website,
    Engine,
}

impl AboutLink {
    pub fn url(self) -> &'static str {
        match self {
            Self::License => "https://github.com/lrq3000/Utterlane-Desktop/blob/main/licenses/GPL-3.0-only.txt",
            Self::Repository => "https://github.com/lrq3000/Utterlane-Desktop",
            Self::Website => "https://utterlane.app/",
            Self::Engine => "https://github.com/lrq3000/CrispASR",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Navigate(Section),
    OpenAboutLink(AboutLink),
    OpenGuide,
    Close,
    ReviewDiagnostics,
    LeaveDiagnostics,
    ReadDiagnostics(text_editor::Action),
    CopyDiagnosticSelection,
    CopyDiagnostics,
    ExportDiagnostics,
    Theme(ThemeChoice),
    HudScale(u16),
    CollapseHud(bool),
    OpenHudAtLaunch(bool),
    StartAtSystemStartup(bool),
    HourlyReminders(bool),
    Reminder(ReminderAction),
    EditHotkey(Shortcut),
    DefaultHotkey(Shortcut),
    HotkeyPressed(iced::keyboard::Key, iced::keyboard::Modifiers),
    CapturedChord(Chord),
    SaveHotkey,
    CancelHotkey,
    RetryUi,
    CancelUiDraft,
    PickModel,
    PickEngine,
    PickCue(utterlane_controller::service::capture_preferences::CueKind),
    UseBundledEngine,
    PickSpeakerModel,
    ActivateCatalogModel(String),
    ConfirmModelDownload(String),
    ModelStorage(crate::models::Storage),
    CancelModelImport,
    PickNotebook,
    PickFolder,
    Mode(String),
    Routes(RouteMessage),
    Retention(RetentionMessage),
    RefreshInputs,
    Microphone(Option<String>),
    Prefix(String),
    Separator(String),
    SaveFormat,
    Heard(String),
    Written(String),
    Sample(String),
    EditCorrection((String, String)),
    CancelCorrection,
    SaveCorrection,
    RemoveCorrection(String),
}

impl Message {
    pub(crate) fn picker_invoker(&self) -> Option<&'static str> {
        use utterlane_controller::service::capture_preferences::CueKind;
        Some(match self {
            Self::PickModel => "settings-pick-model",
            Self::PickSpeakerModel => "settings-pick-speaker-model",
            Self::PickEngine => "settings-pick-engine",
            Self::PickNotebook => "settings-pick-notebook",
            Self::PickFolder => "settings-pick-folder",
            Self::PickCue(CueKind::Started) => "settings-pick-start-cue",
            Self::PickCue(CueKind::Completed) => "settings-pick-ready-cue",
            Self::CancelModelImport => view::MODEL_CANCEL_ID,
            Self::ReviewDiagnostics => view::DIAGNOSTICS_OPEN_ID,
            _ => return None,
        })
    }
}

pub enum Effect {
    None,
    OpenAboutLink(AboutLink),
    OpenGuide,
    FocusCorrection,
    FocusSection,
    FocusDiagnosticsInvoker,
    Notify(u64, platform_actions::reminders::Command),
    ClearDesktopReminder,
    ClearTestReminder,
    Close,
    SetSystemStartup(bool),
    CopyDiagnostics(String),
    ExportDiagnostics(String),
    Request(Request),
    PickModel,
    PickEngine,
    PickCue(utterlane_controller::service::capture_preferences::CueKind),
    PickSpeakerModel,
    ActivateCatalogModel(String),
    DownloadModel(String),
    ImportLocal(crate::models::LocalModel, crate::models::Storage),
    Rebind(Shortcut, Chord),
    PickNotebook,
    PickFolder,
}

/// Display metadata and a stable ID from the host's pinned local model catalog. The transfer layer resolves the ID; a view never supplies its own URL or destination.
#[derive(Debug, Clone)]
pub struct CatalogEntry {
    pub id: String,
    pub label: String,
    pub filename: String,
    pub bytes: u64,
    pub source: String,
    pub speaker: bool,
}

struct CorrectionSubmission {
    id: u64,
    saved_rule: (String, String),
    changed: bool,
}

#[derive(Default)]
pub struct Preferences {
    section: Section,
    return_to_guide: bool,
    reminders: reminders::Reminders,
    diagnostics: diagnostics::SessionLog,
    reviewed_log: Option<text_editor::Content>,
    diagnostic_feedback: Option<&'static str>,
    routes: routes::RouteEditor,
    retention: retention::RetentionEditor,
    saved: Option<UiSettings>,
    ui_draft: Option<UiSettings>,
    writable: Option<bool>,
    service_sync_warning: bool,
    system_startup: Option<bool>,
    engine: Option<PathBuf>,
    bundled_engine: bool,
    bundled_resident: bool,
    model: Option<PathBuf>,
    speech_pair_checked: bool,
    microphone: Option<String>,
    job_store: bool,
    inputs: Option<BTreeMap<String, usize>>,
    mode: String,
    editable_capture: bool,
    capture_open: bool,
    capture_status: String,
    live_status: String,
    notes: Option<NotesPreferences>,
    prefix: String,
    separator: String,
    format_dirty: bool,
    words: Vec<(String, String)>,
    dictionary: Option<Vocabulary>,
    heard: String,
    written: String,
    correction_original: Option<(String, String)>,
    correction_serial: u64,
    correction_pending: Option<CorrectionSubmission>,
    correction_error: Option<String>,
    correction_focus: Option<&'static str>,
    sample: String,
    corrected: String,
    shortcut_status: String,
    rebinding_available: bool,
    hotkey: Option<hotkeys::Edit>,
    catalog: Vec<CatalogEntry>,
    catalog_directory: Option<PathBuf>,
    pending_model: Option<crate::models::LocalModel>,
    pending_download: Option<String>,
    model_stage: Option<TransferStage>,
    model_bytes: Option<(u64, u64)>,
    speaker: Option<PathBuf>,
    notice: String,
    error: Option<String>,
}

impl Preferences {
    pub fn load(root: &Path) -> io::Result<Self> {
        Ok(Self {
            saved: UiSettings::read(root)?,
            bundled_engine: local_asr::bundled_executable().is_some(),
            bundled_resident: local_asr::resident::available(),
            ..Self::default()
        })
    }

    pub fn appearance(&self) -> Option<bool> {
        match self.saved.unwrap_or_default().appearance {
            ThemeChoice::System => None,
            ThemeChoice::Dark => Some(true),
            ThemeChoice::Light => Some(false),
        }
    }

    pub fn hud_scale(&self) -> f32 {
        f32::from(self.saved.unwrap_or_default().hud_percent) / 100.0
    }

    pub fn next_hud_scale(&self, increase: bool) -> Option<u16> {
        let current = self.saved.unwrap_or_default().hud_percent;
        if increase {
            storage::SCALES.into_iter().find(|&scale| scale > current)
        } else {
            storage::SCALES.into_iter().rev().find(|&scale| scale < current)
        }
    }

    pub fn collapse_hud(&self) -> bool {
        self.ui_choice().collapse_hud
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn mac_hud_bar_size(&self, mode: &str) -> [f64; 2] {
        self.saved.unwrap_or_default().mac_hud_bars.slot(mode)
            .and_then(|size| *size).filter(|&size| storage::MacHudBars::valid(size))
            .unwrap_or([if mode == "Lecture" { 540. } else { 400. }, 40.])
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn save_mac_hud_bar(&mut self, mode: &str, size: [f64; 2], root: &Path) -> io::Result<()> {
        let mut next = self.saved.unwrap_or_default();
        let slot = next.mac_hud_bars.slot(mode).filter(|_| storage::MacHudBars::valid(size))
            .ok_or_else(|| invalid("Invalid floating control dimensions or mode."))?;
        if *slot == Some(size) { return Ok(()); }
        *slot = Some(size);
        let warning = next.save(root, self.saved)?;
        self.saved = Some(next);
        // A failed save of another Settings field must not get published as part of this geometry write.
        if let Some(draft) = &mut self.ui_draft { draft.mac_hud_bars = next.mac_hud_bars; }
        self.report_sync_warning(warning);
        Ok(())
    }

    pub fn open_hud_at_launch(&self) -> bool {
        self.saved.unwrap_or_default().open_hud_at_launch
    }

    pub fn set_system_startup(&mut self, result: io::Result<bool>) {
        match result {
            Ok(enabled) => self.system_startup = Some(enabled),
            Err(error) => self.error = Some(format!("Could not change Windows startup: {error}")),
        }
    }

    pub fn hourly_reminders(&self) -> bool {
        self.saved.unwrap_or_default().hourly_reminders
    }

    pub fn set_model_catalog(&mut self, catalog: Vec<CatalogEntry>) {
        self.catalog = catalog;
    }

    pub(crate) fn set_catalog_directory(&mut self, directory: Option<PathBuf>) {
        self.catalog_directory = directory;
    }

    fn catalog_selected(&self, entry: &CatalogEntry) -> bool {
        let selected = if entry.speaker { &self.speaker } else { &self.model };
        selected.as_ref().zip(self.catalog_directory.as_ref())
            .is_some_and(|(path, dir)| path.parent() == Some(dir.as_path()) && path.file_name() == Some(entry.filename.as_ref()))
    }

    pub(crate) fn offer_model_download(&mut self, id: String) {
        if self.section == Section::Models && self.require_catalog_entry(&id).is_ok() {
            self.pending_download = Some(id);
        }
    }

    pub(crate) fn offer_model_storage(&mut self, model: crate::models::LocalModel) {
        self.show(Section::Models);
        self.pending_model = Some(model);
    }

    pub(crate) fn cancel_model_import(&mut self) -> bool {
        let had_download = self.pending_download.take().is_some();
        if had_download {
            self.record_transfer(TransferStage::Canceled);
        }
        self.pending_model.take().is_some() || had_download
    }

    pub(crate) fn choosing_model_storage(&self) -> bool {
        self.pending_model.is_some() || self.pending_download.is_some()
    }

    pub fn has_speech_engine(&self) -> bool {
        self.engine.as_deref().map_or(self.bundled_engine, Path::is_file)
    }

    /// Pass only a speaker selection confirmed by the controller, never a picker result or an in-flight download.
    pub fn set_speaker_model(&mut self, selected: Option<PathBuf>) {
        self.speaker = selected;
    }

    pub fn show(&mut self, section: Section) {
        self.routes.clear_home_context();
        if self.section != section {
            self.cancel_model_import();
            self.cancel_hotkey();
            self.reviewed_log = None;
        }
        self.section = section;
        self.error = None;
    }

    pub(crate) fn set_return_to_guide(&mut self, enabled: bool) {
        self.return_to_guide = enabled;
    }

    pub(crate) fn end_visit(&mut self) {
        self.return_to_guide = false;
        if self.routes.clear_home_context() {
            self.show(Section::General);
        }
        self.reviewed_log = None;
    }

    pub(crate) fn take_correction_focus(&mut self) -> Option<&'static str> {
        self.correction_focus.take()
    }

    /// Optional status from the actual platform registration attempt; mere existence of a binding is never evidence of registration.
    pub fn set_shortcut_status(&mut self, status: String) {
        self.shortcut_status = status;
    }

    pub fn record_transfer(&mut self, stage: TransferStage) {
        self.model_stage = Some(stage);
        self.model_bytes = None;
        self.diagnostics.transfer(stage);
    }

    pub(crate) fn record_model_progress(&mut self, progress: crate::models::Progress) {
        use crate::models::Progress;
        if !matches!(self.model_stage, Some(TransferStage::Preparing | TransferStage::Transferring | TransferStage::Verifying)) {
            return;
        }
        match progress {
            Progress::Transferring { bytes, total } => {
                self.record_transfer(TransferStage::Transferring);
                self.model_bytes = Some((bytes, total));
            }
            Progress::Verifying => self.record_transfer(TransferStage::Verifying),
        }
    }

    pub(crate) fn model_selection_busy(&self) -> bool {
        self.model_stage.is_some_and(TransferStage::busy)
    }

    pub(crate) fn service_stopped(&mut self) {
        if self.model_stage == Some(TransferStage::CheckingCompatibility) {
            self.record_transfer(TransferStage::Failed);
        }
        if let Some(submission) = self.correction_pending.as_ref().map(|pending| pending.id) {
            self.observe(&Update::CorrectionSaved { submission, applied: false });
        }
    }

    pub fn record_failure(&mut self, failure: DiagnosticFailure) {
        self.diagnostics.failure(failure);
        if matches!(failure, DiagnosticFailure::ReportExport) {
            self.diagnostic_feedback = Some(
                "The report could not be copied or exported. The reviewed text is still available.",
            );
        }
    }

    pub fn observe(&mut self, update: &Update) {
        self.diagnostics.observe(update);
        match update {
            Update::SpeechModelSelectionFinished { applied } | Update::SpeechEngineSelectionFinished { applied }
                if self.model_stage == Some(TransferStage::CheckingCompatibility) =>
            {
                self.record_transfer(if *applied { TransferStage::Selected } else { TransferStage::Failed });
            }
            Update::ArchiveCapability(ready) => self.retention.can_compress = *ready,
            Update::SettingsSyncWarning(warning) => self.service_sync_warning = *warning,
            Update::SpeechPairChecked(checked) => self.speech_pair_checked = *checked,
            // An unreadable settings file makes the service publish fallback defaults. They do not establish the user's saved consent.
            Update::RetentionPolicy(policy) if self.writable == Some(true) => {
                self.retention.observe(*policy)
            }
            Update::CapturePreferences(value) => self.routes.observe(value),
            Update::Options {
                writable,
                engine,
                model,
                mic,
                job_store,
                vocabulary,
                ..
            } => {
                self.writable = Some(*writable);
                if (&self.engine, &self.model) != (engine, model) {
                    self.speech_pair_checked = false;
                }
                self.engine.clone_from(engine);
                self.model.clone_from(model);
                self.microphone.clone_from(mic);
                self.job_store = *job_store;
                if &self.words != vocabulary {
                    self.words.clone_from(vocabulary);
                    match Vocabulary::new(vocabulary) {
                        Ok(dictionary) => self.dictionary = Some(dictionary),
                        Err(e) => {
                            self.dictionary = None;
                            self.error = Some(format!("Cannot preview these corrections: {e}"));
                        }
                    }
                    self.preview();
                }
            }
            Update::Inputs(names) => {
                let mut counts = BTreeMap::new();
                for name in names {
                    *counts.entry(name.clone()).or_default() += 1;
                }
                self.inputs = Some(counts);
            }
            Update::Capture {
                mode,
                can_stop,
                can_edit_notes,
                status,
                ..
            } => {
                self.mode.clone_from(mode);
                self.capture_open = *can_stop;
                // Unlike `active`, this is already false before the first audio block, while the service is opening the input.
                self.editable_capture = *can_edit_notes;
                self.capture_status.clone_from(status);
            }
            Update::HudLive(_, status) => self.live_status.clone_from(status),
            Update::NotesSettings(notes) => {
                if !self.format_dirty {
                    self.prefix = notes
                        .as_ref()
                        .map(|n| escape_field(&n.prefix))
                        .unwrap_or_default();
                    self.separator = notes
                        .as_ref()
                        .map(|n| escape_field(&n.separator))
                        .unwrap_or_default();
                }
                self.notes.clone_from(notes);
            }
            Update::Notice(notice) => {
                self.notice.clone_from(notice);
                // Show the host's two known success acknowledgments below the reader. Never pass arbitrary notice contents into the log view or its report.
                match notice.as_str() {
                    "Diagnostic report copied." => {
                        self.diagnostic_feedback = Some("Copied to clipboard.")
                    }
                    "Diagnostic report exported." => {
                        self.diagnostic_feedback = Some("Report exported.")
                    }
                    _ => {}
                }
            }
            Update::CorrectionSaved { submission, applied }
                if self.correction_pending.as_ref().is_some_and(|pending| pending.id == *submission) =>
            {
                let pending = self.correction_pending.take().unwrap();
                if !applied {
                    self.correction_error = Some("The correction could not be saved. Your draft is still here.".into());
                } else if pending.changed {
                    // Further edits still refer to the rule just saved, even if its key was renamed in that save.
                    self.correction_original = Some(pending.saved_rule);
                } else {
                    self.clear_correction();
                }
            }
            _ => {}
        }
    }

    pub fn update(&mut self, msg: Message, root: &Path) -> io::Result<Effect> {
        let is_correction = matches!(&msg, Message::SaveCorrection | Message::EditCorrection(_));
        let result = self.apply(msg, root);
        let error = result.as_ref().err().map(ToString::to_string);
        if is_correction {
            self.correction_error = error;
        } else {
            self.error = error;
        }
        result
    }

    fn apply(&mut self, msg: Message, root: &Path) -> io::Result<Effect> {
        match msg {
            Message::Reminder(action) => return self.reminder_action(action, root),
            Message::ReviewDiagnostics => {
                if self.section == Section::Engine {
                    let opening = self.reviewed_log.is_none();
                    self.reviewed_log =
                        Some(text_editor::Content::with_text(&self.diagnostics.report()));
                    self.diagnostic_feedback = None;
                    if opening {
                        return Ok(Effect::FocusSection);
                    }
                }
            }
            Message::LeaveDiagnostics => {
                if self.reviewed_log.take().is_some() {
                    return Ok(Effect::FocusDiagnosticsInvoker);
                }
            }
            Message::ReadDiagnostics(action) => {
                if !action.is_edit()
                    && let Some(review) = &mut self.reviewed_log
                {
                    review.perform(action);
                }
            }
            Message::CopyDiagnosticSelection => {
                if let Some(selection) = self
                    .reviewed_log
                    .as_ref()
                    .and_then(text_editor::Content::selection)
                {
                    self.diagnostic_feedback = None;
                    return Ok(Effect::CopyDiagnostics(selection));
                }
            }
            Message::CopyDiagnostics | Message::ExportDiagnostics => {
                let report = self
                    .reviewed_log
                    .as_ref()
                    .ok_or_else(|| invalid("Open the session log to review it first."))?
                    .text();
                self.diagnostic_feedback = None;
                return Ok(if matches!(msg, Message::CopyDiagnostics) {
                    Effect::CopyDiagnostics(report)
                } else {
                    Effect::ExportDiagnostics(report)
                });
            }
            Message::Routes(msg) => return self.apply_routes(msg),
            Message::Retention(RetentionMessage::Revert) => self.retention.revert(),
            Message::Retention(RetentionMessage::Save) => {
                self.require_write()?;
                let policy = self.retention.submit()?;
                return Ok(Effect::Request(Request::RetentionPolicy(policy)));
            }
            Message::Retention(edit) => {
                self.require_write()?;
                if self.retention.confirmed.is_none() {
                    return Err(invalid("Waiting for the current retention policy."));
                }
                self.retention.edit(edit);
            }
            Message::Navigate(section) => {
                let changed = self.section != section || self.home_route_context() || self.reviewed_log.is_some();
                self.show(section);
                self.reviewed_log = None;
                if changed {
                    return Ok(Effect::FocusSection);
                }
            }
            Message::OpenAboutLink(link) => return Ok(Effect::OpenAboutLink(link)),
            Message::OpenGuide => return Ok(Effect::OpenGuide),
            Message::Close => {
                self.cancel_hotkey();
                self.reviewed_log = None;
                return Ok(Effect::Close);
            }
            Message::Theme(theme) => {
                let mut next = self.ui_choice();
                next.appearance = theme;
                return self.save_ui(next, root);
            }
            Message::CollapseHud(enabled) => {
                let mut next = self.ui_choice();
                next.collapse_hud = enabled;
                return self.save_ui(next, root);
            }
            Message::OpenHudAtLaunch(enabled) => {
                let mut next = self.ui_choice();
                next.open_hud_at_launch = enabled;
                return self.save_ui(next, root);
            }
            Message::StartAtSystemStartup(enabled) => {
                self.require_write()?;
                if self.system_startup.is_some() {
                    return Ok(Effect::SetSystemStartup(enabled));
                }
            }
            Message::HudScale(scale) => {
                if !storage::SCALES.contains(&scale) {
                    return Err(invalid("Choose one of the listed HUD sizes."));
                }
                let mut next = self.ui_choice();
                next.hud_percent = scale;
                return self.save_ui(next, root);
            }
            Message::HourlyReminders(enabled) => {
                let mut next = self.ui_choice();
                next.hourly_reminders = enabled;
                return self.save_ui(next, root);
            }
            Message::EditHotkey(s) => self.start_edit(s, false)?,
            Message::DefaultHotkey(s) => self.start_edit(s, true)?,
            Message::HotkeyPressed(key, modifiers) => self.capture_key(key, modifiers)?,
            Message::CapturedChord(chord) => self.capture_chord(chord)?,
            Message::CancelHotkey => {
                self.cancel_hotkey();
            }
            Message::SaveHotkey => {
                if let Some(hotkeys::Edit {
                    shortcut,
                    chord: Some(chord),
                }) = self.hotkey
                {
                    return Ok(Effect::Rebind(shortcut, chord));
                }
                return Err(invalid("Press the new shortcut first."));
            }
            Message::RetryUi => {
                if let Some(next) = self.ui_draft {
                    return self.save_ui(next, root);
                }
            }
            Message::CancelUiDraft => self.ui_draft = None,
            Message::PickModel => {
                self.require_write()?;
                if !self.model_selection_busy() {
                    return Ok(Effect::PickModel);
                }
            }
            Message::CancelModelImport => {
                self.cancel_model_import();
            }
            Message::ModelStorage(storage) => {
                self.require_write()?;
                if let Some(model) = self.pending_model.take() {
                    return Ok(Effect::ImportLocal(model, storage));
                }
            }
            Message::PickCue(kind) => {
                self.require_write()?;
                return Ok(Effect::PickCue(kind));
            }
            Message::PickEngine => {
                self.require_write()?;
                if !self.model_selection_busy() {
                    return Ok(Effect::PickEngine);
                }
            }
            Message::UseBundledEngine => {
                self.require_write()?;
                if !self.model_selection_busy() {
                    return Ok(Effect::Request(Request::SelectEngine(None)));
                }
            }
            Message::PickSpeakerModel => {
                self.require_write()?;
                if !self.model_selection_busy() {
                    return Ok(Effect::PickSpeakerModel);
                }
            }
            Message::ActivateCatalogModel(id) => {
                self.require_catalog_entry(&id)?;
                if !self.model_selection_busy() && !self.choosing_model_storage() {
                    return Ok(Effect::ActivateCatalogModel(id));
                }
            }
            Message::ConfirmModelDownload(id) => {
                if self.pending_download.as_ref() == Some(&id) && !self.model_selection_busy() {
                    self.require_catalog_entry(&id)?;
                    self.pending_download = None;
                    return Ok(Effect::DownloadModel(id));
                }
            }
            Message::PickNotebook | Message::PickFolder => {
                self.require_editable_capture()?;
                return Ok(if matches!(msg, Message::PickNotebook) {
                    Effect::PickNotebook
                } else {
                    Effect::PickFolder
                });
            }
            Message::Mode(mode) => {
                self.require_editable_capture()?;
                if !MODES.contains(&mode.as_str()) {
                    return Err(invalid("Choose a listed capture mode."));
                }
                return Ok(Effect::Request(Request::Mode(mode)));
            }
            Message::RefreshInputs => {
                if let Some(reason) = self.device_discovery_unavailable() {
                    return Err(invalid(reason));
                }
                // The service rechecks its current settings before enumerating either microphones or playback devices.
                return Ok(Effect::Request(Request::RefreshInputs));
            }
            Message::Microphone(name) => {
                self.require_editable_capture()?;
                let Some(inputs) = self.inputs.as_ref().filter(|i| !i.is_empty()) else {
                    return Err(invalid("Refresh microphones to find an available input."));
                };
                let id = match name {
                    Some(name) if inputs.get(&name) == Some(&1) => format!("device:{name}"),
                    Some(_) => {
                        return Err(invalid(
                            "This microphone is missing or has an ambiguous name.",
                        ));
                    }
                    None => "default".to_owned(),
                };
                return Ok(Effect::Request(Request::Microphone(id)));
            }
            Message::Prefix(value) => {
                self.prefix = value;
                self.format_dirty = true;
            }
            Message::Separator(value) => {
                self.separator = value;
                self.format_dirty = true;
            }
            Message::SaveFormat => {
                self.require_editable_capture()?;
                if self.notes.is_none() {
                    return Err(invalid("Choose a notebook or folder first."));
                }
                return Ok(Effect::Request(Request::NoteFormat(
                    unescape_field(&self.prefix)?,
                    unescape_field(&self.separator)?,
                )));
            }
            Message::Heard(value) => {
                self.heard = value;
                self.correction_changed();
            }
            Message::Written(value) => {
                self.written = value;
                self.correction_changed();
            }
            Message::Sample(value) => {
                self.sample = value;
                self.preview();
            }
            Message::EditCorrection(original) => {
                self.require_write()?;
                if self.correction_pending.is_some() || self.has_correction_draft() {
                    return Err(invalid("Save or clear the current draft before editing another correction."));
                }
                if !self.words.contains(&original) {
                    return Err(invalid("This correction is no longer in the vocabulary."));
                }
                self.heard.clone_from(&original.0);
                self.written.clone_from(&original.1);
                self.correction_original = Some(original);
                self.correction_focus = Some(view::CORRECTION_HEARD);
                return Ok(Effect::FocusCorrection);
            }
            Message::CancelCorrection => {
                if self.correction_pending.is_none() {
                    self.clear_correction();
                }
            }
            Message::SaveCorrection => {
                if self.correction_pending.is_some() {
                    return Ok(Effect::None);
                }
                self.correction_focus = Some(view::CORRECTION_HEARD);
                self.require_write()?;
                let (heard, written) = (self.heard.trim(), self.written.trim());
                if heard.is_empty() || written.is_empty() {
                    if !heard.is_empty() {
                        self.correction_focus = Some(view::CORRECTION_WRITTEN);
                    }
                    return Err(invalid(
                        "Enter both the recognized phrase and the spelling to use.",
                    ));
                }
                if self.correction_original.as_ref().is_some_and(|rule| !self.words.contains(rule)) {
                    return Err(invalid("The original correction changed. Your draft has not been saved."));
                }
                let normalized = heard.to_lowercase();
                if self.words.iter().any(|rule| {
                    Some(rule) != self.correction_original.as_ref() && rule.0.to_lowercase() == normalized
                }) {
                    return Err(invalid(
                        "This phrase already has a correction.",
                    ));
                }
                self.correction_focus = None;
                self.correction_serial += 1;
                self.correction_pending = Some(CorrectionSubmission {
                    id: self.correction_serial,
                    saved_rule: (heard.into(), written.into()),
                    changed: false,
                });
                return Ok(Effect::Request(Request::SaveCorrection {
                    submission: self.correction_serial,
                    original: self.correction_original.clone(),
                    heard: self.heard.clone(),
                    written: self.written.clone(),
                }));
            }
            Message::RemoveCorrection(heard) => {
                self.require_write()?;
                if !self.words.iter().any(|(h, _)| h == &heard) {
                    return Err(invalid("This correction is no longer in the vocabulary."));
                }
                return Ok(Effect::Request(Request::RemoveWord(heard)));
            }
        }
        Ok(Effect::None)
    }

    fn has_correction_draft(&self) -> bool {
        self.correction_original.is_some() || !self.heard.is_empty() || !self.written.is_empty()
    }

    fn clear_correction(&mut self) {
        self.correction_original = None;
        self.correction_error = None;
        self.heard.clear();
        self.written.clear();
    }

    fn correction_changed(&mut self) {
        self.correction_error = None;
        if let Some(pending) = &mut self.correction_pending {
            pending.changed = true;
        }
    }

    fn ui_choice(&self) -> UiSettings {
        self.ui_draft.or(self.saved).unwrap_or_default()
    }

    fn save_ui(&mut self, next: UiSettings, root: &Path) -> io::Result<Effect> {
        let update_reminders = next.hourly_reminders != self.hourly_reminders();
        self.ui_draft = Some(next);
        let warning = next.save(root, self.saved)?;
        self.saved = Some(next);
        self.report_sync_warning(warning);
        self.ui_draft = None;
        if update_reminders && !next.hourly_reminders {
            self.reset_reminder_feedback();
        }
        Ok(if update_reminders {
            Effect::Request(Request::HourlyReminders(next.hourly_reminders))
        } else {
            Effect::None
        })
    }

    fn preview(&mut self) {
        self.corrected = self
            .dictionary
            .as_ref()
            .map_or_else(|| self.sample.clone(), |dict| dict.apply(&self.sample));
    }

    fn report_sync_warning(&mut self, warning: Option<io::Error>) {
        if let Some(e) = warning {
            self.notice = format!(
                "UI preferences were updated. Their survival after a power failure could not be confirmed: {e}"
            );
        }
    }

    fn require_write(&self) -> io::Result<()> {
        if self.writable == Some(true) {
            Ok(())
        } else {
            Err(invalid(
                "Service preferences are not available for writing.",
            ))
        }
    }

    fn device_discovery_unavailable(&self) -> Option<&'static str> {
        match (self.writable, self.retention.confirmed) {
            (Some(false), _) => {
                Some("Audio devices are not checked because the saved settings could not be read.")
            }
            (Some(true), Some(policy))
                if self.mode != "Lecture" && policy.text.is_none() && policy.audio.is_none() =>
            {
                Some(
                    "Audio devices are not checked in this mode while retention is off. Select Lecture for live captions without saving, or enable text or audio in Storage & privacy.",
                )
            }
            (Some(true), Some(_)) => None,
            _ => Some("Waiting for the saved retention settings before checking audio devices."),
        }
    }

    fn require_catalog_entry(&self, id: &str) -> io::Result<()> {
        self.require_write()?;
        if self.catalog.iter().any(|entry| entry.id == id) {
            Ok(())
        } else {
            Err(invalid("This model is no longer listed in the catalog."))
        }
    }

    fn require_editable_capture(&self) -> io::Result<()> {
        self.require_write()?;
        if self.editable_capture {
            Ok(())
        } else {
            Err(invalid(
                "Wait for the recorder to be idle before changing this setting.",
            ))
        }
    }
}

const MODES: [&str; 5] = ["Dictation", "Notes", "Meeting", "Lecture", "Agentic"];

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

// These single-line fields can represent arbitrary existing notebook formats, including literal backslashes and CRLF separators.
fn escape_field(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

fn unescape_field(value: &str) -> io::Result<String> {
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        result.push(if c == '\\' {
            match chars.next() {
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('\\') => '\\',
                _ => return Err(invalid(r"Use \n for a line break, \r for carriage return, \t for a tab, or \\ for a backslash.")),
            }
        } else { c });
    }
    Ok(result)
}
