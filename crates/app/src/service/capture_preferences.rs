//! Preferences are edited on the controller thread. A start consumes an owned route/model snapshot; edits made during a recording affect future starts only.

use super::{Service, Update};
use std::{collections::BTreeMap, io};
pub use utterlane_desktop::settings::AudioRoute;
use utterlane_desktop::{
    live::{LiveMonitor, StoppedLiveCoverage},
    recording::{
        CaptureSource, RunningTake,
        tracks::{MAX_LABEL, MAX_ROUTES, TrackOutcome},
    },
    retention::RetentionPolicy,
    settings::Settings,
    transcription::EngineSelection,
};
#[cfg(any(test, feature = "workspace-ui"))]
use utterlane_desktop::settings::{DecodeResources, DiscardKey};

pub const MODES: [&str; 5] = ["Dictation", "Notes", "Meeting", "Lecture", "Agentic"];
/// Shared copy for the live mode switch refusal. The workspace and HUD
/// surfaces use the same reason before sending a blocked target.
pub const LECTURE_SWITCH_REASON: &str =
    "Stop recording first to switch to Lecture. Lecture uses computer playback audio and cannot switch live without cutting capture.";
pub const LECTURE_CAPTURE_SWITCH_REASON: &str =
    "Stop this Lecture recording before changing capture mode.";

#[cfg(any(test, feature = "workspace-ui"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CueKind {
    Started,
    Completed,
}

#[derive(Clone, Debug)]
pub enum CapturePreference {
    Route {
        mode: String,
        source: AudioRoute,
        enabled: bool,
    },
    Language(Option<String>),
    #[cfg(any(test, feature = "workspace-ui"))]
    FinalDecode(bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    PreNormalizeLiveAudio(bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    LiveJoinMode(utterlane_desktop::settings::LiveJoinMode),
    #[cfg(any(test, feature = "workspace-ui"))]
    ModelIdle(Option<u32>),
    #[cfg(any(test, feature = "workspace-ui"))]
    AutoPaste(bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    StreamTyping(bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    AutoCopy(bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    BackgroundJobs(u8),
    #[cfg(any(test, feature = "workspace-ui"))]
    SpeechThreads(u16),
    #[cfg(any(test, feature = "workspace-ui"))]
    SpeechProcessors(u16),
    #[cfg(any(test, feature = "workspace-ui"))]
    DiscardKey(DiscardKey),
    #[cfg(any(test, feature = "workspace-ui"))]
    CueEnabled(CueKind, bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    CueFile(CueKind, Option<std::path::PathBuf>),
    /// Retained for standalone clients; requests are redirected to the shared retention settings.
    LectureTranscript(bool),
    LectureAudioTracks(bool),
    MeetingSpeakerLabels(bool),
    #[cfg(any(test, feature = "workspace-ui"))]
    MeetingOneSpeaker,
}

#[derive(Clone, Debug, Default)]
pub struct CapturePreferences {
    pub routes: BTreeMap<String, Vec<AudioRoute>>,
    pub devices: RouteDevices,
    pub language: Option<String>,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub final_decode: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub pre_normalize_live_audio: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub live_join_mode: utterlane_desktop::settings::LiveJoinMode,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub model_idle: Option<u32>,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub auto_paste: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub stream_typing: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub auto_copy: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub background_jobs: u8,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub decoder_resources: DecodeResources,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub discard_key: DiscardKey,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub start_cue: (bool, Option<std::path::PathBuf>),
    #[cfg(any(test, feature = "workspace-ui"))]
    pub completion_cue: (bool, Option<std::path::PathBuf>),
    /// Legacy readbacks mirror the corresponding global setting.
    pub lecture_keep_transcript: bool,
    pub lecture_keep_audio_tracks: bool,
    pub meeting_speaker_labels: bool,
    #[cfg(any(test, feature = "workspace-ui"))]
    pub meeting_one_speaker: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RouteDevices {
    // Friendly names can collide within either native endpoint namespace. Collisions must not select an arbitrary endpoint.
    pub inputs: BTreeMap<String, usize>,
    pub playback: BTreeMap<String, usize>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

pub(super) fn list_playback() -> io::Result<Vec<String>> {
    utterlane_audio_input::list_playback_devices().map_err(io::Error::other)
}

fn selected(settings: &Settings, mode: &str) -> Vec<AudioRoute> {
    settings
        .capture_routes
        .get(mode)
        .cloned()
        .unwrap_or_else(|| {
            vec![if mode == "Lecture" {
                AudioRoute::Playback(None)
            } else {
                AudioRoute::Input(settings.microphone.clone())
            }]
        })
}

pub fn route_label(route: &AudioRoute) -> &str {
    match route {
        AudioRoute::Input(None) => "System default microphone",
        AudioRoute::Playback(None) => "Computer playback",
        AudioRoute::Input(Some(name)) | AudioRoute::Playback(Some(name)) => name,
    }
}

impl RouteDevices {
    fn from_names(inputs: &[String], playback: &[String]) -> Self {
        fn counts(names: &[String]) -> BTreeMap<String, usize> {
            let mut counts = BTreeMap::new();
            for name in names.iter().filter(|n| !n.trim().is_empty()) {
                *counts.entry(name.clone()).or_default() += 1;
            }
            counts
        }
        let playback = counts(playback);
        let mut inputs = counts(inputs);
        if cfg!(target_os = "linux") {
            // Linux loopback endpoints are monitor *inputs*. Do not offer one as a microphone to bypass Lecture's playback-only permission.
            inputs.retain(|name, _| !playback.contains_key(name));
        }
        Self { inputs, playback }
    }

    /// Resolve the desired route against the last inventory; opening the stream still rechecks the actual endpoint and format.
    fn resolve(&self, route: &AudioRoute) -> io::Result<AudioRoute> {
        let (name, inventory) = match route {
            AudioRoute::Input(name) => (name, &self.inputs),
            AudioRoute::Playback(name) => (name, &self.playback),
        };
        match name {
            Some(name) => match inventory.get(name).copied().unwrap_or(0) {
                1 => Ok(route.clone()),
                0 => Err(invalid(format!(
                    "{name} is unavailable. Refresh audio routes or select a replacement."
                ))),
                _ => Err(invalid(format!(
                    "Multiple endpoints are named {name}. Choose a uniquely named device or the system default."
                ))),
            },
            None if inventory.is_empty() => Err(invalid(format!(
                "{} is unavailable. Refresh audio routes or select a replacement.",
                route_label(route)
            ))),
            // CPAL/WASAPI accepts the default render endpoint. Linux only accepts an explicitly named monitor; infer it only if there is exactly one.
            None if cfg!(target_os = "linux") && matches!(route, AudioRoute::Playback(None)) => {
                match inventory.first_key_value() {
                    Some((name, 1)) if inventory.len() == 1 => {
                        Ok(AudioRoute::Playback(Some(name.clone())))
                    }
                    _ => Err(invalid("Choose a playback monitor in Audio routes.")),
                }
            }
            None => Ok(route.clone()),
        }
    }

    pub fn available(&self, route: &AudioRoute) -> bool {
        self.resolve(route).is_ok()
    }
}

fn allowed(mode: &str, route: &AudioRoute) -> io::Result<()> {
    if !MODES.contains(&mode) {
        Err(invalid("Choose a listed capture mode."))
    } else if mode != "Lecture" && matches!(route, AudioRoute::Playback(_)) {
        Err(invalid("Computer playback is available only in Lecture."))
    } else if matches!(route, AudioRoute::Input(Some(name)) | AudioRoute::Playback(Some(name)) if name.trim().is_empty() || name.len() > MAX_LABEL)
    {
        Err(invalid(
            "This device name cannot be stored in the recording receipt.",
        ))
    } else {
        Ok(())
    }
}

fn overlaps_default(left: &AudioRoute, right: &AudioRoute) -> bool {
    match (left, right) {
        (AudioRoute::Input(a), AudioRoute::Input(b))
        | (AudioRoute::Playback(a), AudioRoute::Playback(b)) => a.is_none() || b.is_none(),
        _ => false,
    }
}

fn toggle(
    settings: &mut Settings,
    devices: &RouteDevices,
    mode: &str,
    source: AudioRoute,
    enabled: bool,
) -> io::Result<()> {
    if !MODES.contains(&mode) {
        return Err(invalid("Choose a listed capture mode."));
    }
    let mut routes = selected(settings, mode);
    if enabled {
        allowed(mode, &source)?;
        devices.resolve(&source)?;
        if !routes.contains(&source) {
            // The default is an alias for a real device, not another independent track. Choosing a named input replaces its default placeholder and vice versa.
            routes.retain(|route| !overlaps_default(route, &source));
            if routes.len() >= MAX_ROUTES {
                return Err(invalid(format!(
                    "Select at most {MAX_ROUTES} capture sources."
                )));
            }
            routes.push(source);
        }
    } else {
        // Allow users to remove disconnected devices even though native discovery can no longer resolve them.
        routes.retain(|route| route != &source);
        if routes.is_empty() {
            return Err(invalid(
                "Keep at least one source selected. Select the replacement first.",
            ));
        }
    }
    settings.capture_routes.insert(mode.to_owned(), routes);
    Ok(())
}

fn language_code(value: Option<String>) -> io::Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(code) if code.eq_ignore_ascii_case("auto") => Ok(None),
        Some(code)
            if (2..=3).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphabetic()) =>
        {
            Ok(Some(code.to_ascii_lowercase()))
        }
        _ => Err(invalid(
            "Choose automatic detection or a two- or three-letter language code.",
        )),
    }
}

#[derive(Clone, Debug)]
pub struct TakePreferences {
    pub mode: String,
    /// Resolved in user selection order. Named outputs and inputs keep distinct namespaces even when their display names match.
    pub routes: Vec<AudioRoute>,
    pub selection: Option<EngineSelection>,
    pub language: Option<String>,
    pub retention: RetentionPolicy,
    pub keep_transcript: bool,
    pub keep_audio_tracks: bool,
    pub speaker_labels: bool,
}

/// Internal Start snapshot. Keep final decoding frozen without changing the public take-preference struct.
#[derive(Clone, Debug)]
pub(super) struct TakeSnapshot {
    preferences: TakePreferences,
    pub(super) final_decode: bool,
    pub(super) pre_normalize_live_audio: bool,
    pub(super) live_join_mode: utterlane_desktop::settings::LiveJoinMode,
    pub(super) one_speaker: bool,
    /// Meeting labeling policy frozen at Start, even for a take that starts in another mode.
    pub(super) meeting_speaker_labels: bool,
    pub(super) meeting_one_speaker: bool,
    /// Verified speaker model frozen at Start for live mode switches.
    pub(super) speaker_model: Option<std::path::PathBuf>,
}

impl std::ops::Deref for TakeSnapshot {
    type Target = TakePreferences;
    fn deref(&self) -> &Self::Target {
        &self.preferences
    }
}

impl TakeSnapshot {
    pub(super) fn captions_only(&self) -> bool {
        self.mode == "Lecture" && !self.keep_transcript && !self.keep_audio_tracks
    }

    pub(super) fn disable_transcription(&mut self) {
        self.preferences.selection = None;
    }

    fn from_settings(settings: &Settings, mode: &str, devices: &RouteDevices) -> io::Result<Self> {
        let wanted = selected(settings, mode);
        if wanted.is_empty() {
            return Err(invalid(
                "Select at least one capture source in Audio routes.",
            ));
        }
        if wanted.len() > MAX_ROUTES {
            return Err(invalid(format!(
                "Select at most {MAX_ROUTES} capture sources."
            )));
        }
        let mut routes = Vec::with_capacity(wanted.len());
        let mut available = false;
        let mut unavailable = None;
        for requested in &wanted {
            allowed(mode, requested)?;
            if cfg!(target_os = "linux")
                && let AudioRoute::Input(Some(name)) = requested
                && devices.playback.contains_key(name)
            {
                return Err(invalid(
                    "Select a playback monitor as a Lecture output, not as a microphone.",
                ));
            }
            let resolved = match devices.resolve(requested) {
                Ok(source) => {
                    available = true;
                    source
                }
                Err(error) => {
                    // Preserve unavailable tracks at their original ordinal. The native opener checks them independently; losing one device need not lose every healthy track.
                    unavailable.get_or_insert(error);
                    requested.clone()
                }
            };
            if routes
                .iter()
                .any(|other| other == &resolved || overlaps_default(other, &resolved))
            {
                return Err(invalid(
                    "A capture source was selected more than once. Check Audio routes.",
                ));
            }
            routes.push(resolved);
        }
        if !available && let Some(error) = unavailable {
            return Err(error);
        }
        let language = settings.recognition_language.clone();
        // Paths are inert metadata here. Only the recognition worker may probe a model, and only after independent capture has been requested.
        let selection =
            settings
                .speech_engine()
                .zip(settings.model.as_ref())
                .map(|(engine, model)| EngineSelection {
                    executable: engine,
                    model: model.clone(),
                    language: language.clone(),
                    resources: settings.decode_resources(),
                });
        let retention = settings.retention_policy();
        let one_speaker = mode == "Meeting" && settings.meeting_one_speaker;
        Ok(Self {
            final_decode: settings.final_decode,
            pre_normalize_live_audio: settings.pre_normalize_live_audio,
            live_join_mode: settings.live_join_mode,
            one_speaker,
            meeting_speaker_labels: settings.meeting_speaker_labels && !settings.meeting_one_speaker,
            meeting_one_speaker: settings.meeting_one_speaker,
            speaker_model: None,
            preferences: TakePreferences {
                mode: mode.into(),
                routes,
                selection,
                language,
                retention,
                keep_transcript: retention.text.is_some(),
                keep_audio_tracks: retention.audio.is_some(),
                speaker_labels: mode == "Meeting" && settings.meeting_speaker_labels && !one_speaker,
            },
        })
    }

    /// Recognition uses only route zero. Auxiliary recordings are archived independently and do not invalidate proof for the primary.
    pub(super) fn may_reuse_live(&self) -> bool {
        !self.final_decode
    }

    pub(super) fn live_coverage(
        &self,
        root: &std::path::Path,
        id: &str,
        monitor: Option<&LiveMonitor>,
        stopped: &[TrackOutcome],
    ) -> Option<StoppedLiveCoverage> {
        let primary = stopped.first()?;
        if !self.may_reuse_live() || primary.metadata_error.is_some() {
            return None;
        }
        let take = primary.result.as_ref().ok()?;
        if take.id != primary.journal_id || take.id != id {
            return None;
        }
        StoppedLiveCoverage::from_stop(root, id, self.selection.as_ref()?, monitor?, take.summary?)
    }

}

impl TakePreferences {
    pub fn native_sources(&self) -> Vec<CaptureSource> {
        self.routes
            .iter()
            .map(|route| match route {
                AudioRoute::Input(name) => CaptureSource::Input(name.clone()),
                AudioRoute::Playback(name) => CaptureSource::Playback(name.clone()),
            })
            .collect()
    }

    pub fn start_single(&self, root: &std::path::Path, id: &str) -> io::Result<RunningTake> {
        let sources = self.native_sources();
        let [source] = sources.as_slice() else {
            return Err(invalid(
                "This recorder opens one source at a time. Select one source in Audio routes before starting.",
            ));
        };
        RunningTake::start_source(root, id, source.clone(), self.selection.clone())
    }
}

impl Service {
    fn route_devices(&self) -> RouteDevices {
        RouteDevices::from_names(&self.inputs, &self.playback)
    }

    pub(super) fn publish_capture_preferences(&self) {
        self.send(Update::CapturePreferences(CapturePreferences {
            routes: MODES
                .into_iter()
                .map(|mode| (mode.into(), selected(&self.settings, mode)))
                .collect(),
            devices: self.route_devices(),
            language: self.settings.recognition_language.clone(),
            #[cfg(any(test, feature = "workspace-ui"))]
            final_decode: self.settings.final_decode,
            #[cfg(any(test, feature = "workspace-ui"))]
            pre_normalize_live_audio: self.settings.pre_normalize_live_audio,
            #[cfg(any(test, feature = "workspace-ui"))]
            live_join_mode: self.settings.live_join_mode,
            #[cfg(any(test, feature = "workspace-ui"))]
            model_idle: self.settings.speech_model_idle(),
            #[cfg(any(test, feature = "workspace-ui"))]
            auto_paste: self.settings.auto_paste,
            #[cfg(any(test, feature = "workspace-ui"))]
            stream_typing: self.settings.stream_typing,
            #[cfg(any(test, feature = "workspace-ui"))]
            auto_copy: self.settings.auto_copy,
            #[cfg(any(test, feature = "workspace-ui"))]
            background_jobs: self.settings.background_jobs(),
            #[cfg(any(test, feature = "workspace-ui"))]
            decoder_resources: self.settings.decode_resources(),
            #[cfg(any(test, feature = "workspace-ui"))]
            discard_key: self.settings.discard_key,
            #[cfg(any(test, feature = "workspace-ui"))]
            start_cue: (self.settings.start_cue, self.settings.start_cue_file.clone()),
            #[cfg(any(test, feature = "workspace-ui"))]
            completion_cue: (self.settings.completion_cue, self.settings.completion_cue_file.clone()),
            lecture_keep_transcript: self.settings.keep_history,
            lecture_keep_audio_tracks: self.settings.keep_audio,
            meeting_speaker_labels: self.settings.meeting_speaker_labels,
            #[cfg(any(test, feature = "workspace-ui"))]
            meeting_one_speaker: self.settings.meeting_one_speaker,
        }));
    }

    pub(super) fn set_capture_preference(&mut self, change: CapturePreference) -> io::Result<()> {
        let mut next = self.settings.clone();
        match change {
            CapturePreference::Route {
                mode,
                source,
                enabled,
            } => toggle(&mut next, &self.route_devices(), &mode, source, enabled)?,
            CapturePreference::Language(code) => next.recognition_language = language_code(code)?,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::FinalDecode(enabled) => next.final_decode = enabled,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::PreNormalizeLiveAudio(enabled) => next.pre_normalize_live_audio = enabled,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::LiveJoinMode(mode) => next.live_join_mode = mode,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::ModelIdle(limit) => {
                if !utterlane_desktop::settings::SPEECH_MODEL_IDLE_CHOICES.contains(&limit) {
                    return Err(invalid("Choose one of the listed model idle durations."));
                }
                next.idle_unload_minutes = limit;
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::AutoPaste(enabled) => next.auto_paste = enabled,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::StreamTyping(enabled) => next.stream_typing = enabled,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::AutoCopy(enabled) => next.auto_copy = enabled,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::BackgroundJobs(limit) => {
                if !Settings::BACKGROUND_JOB_CHOICES.contains(&limit) {
                    return Err(invalid("Choose one of the available background job limits."));
                }
                next.background_jobs = limit;
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::SpeechThreads(value) => {
                if !DecodeResources::THREAD_COUNTS.contains(&value) {
                    return Err(invalid("Choose one of the listed CrispASR thread counts."));
                }
                next.decoder_resources.threads = (value > 0).then_some(value);
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::SpeechProcessors(value) => {
                if !DecodeResources::PROCESSOR_COUNTS.contains(&value) {
                    return Err(invalid("Choose one of the listed CrispASR processor counts."));
                }
                next.decoder_resources.processors = (value > 0).then_some(value);
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::DiscardKey(key) => next.discard_key = key,
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::CueEnabled(kind, enabled) => match kind {
                CueKind::Started => next.start_cue = enabled,
                CueKind::Completed => next.completion_cue = enabled,
            },
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::CueFile(kind, path) => {
                if let Some(path) = &path {
                    utterlane_audio_input::cue::validate_custom(path)?;
                }
                let enable = path.is_some();
                match kind {
                    CueKind::Started => {
                        next.start_cue |= enable;
                        next.start_cue_file = path;
                    }
                    CueKind::Completed => {
                        next.completion_cue |= enable;
                        next.completion_cue_file = path;
                    }
                }
            }
            CapturePreference::LectureTranscript(_) | CapturePreference::LectureAudioTracks(_) => {
                return Err(invalid("Lecture follows the shared retention settings in Storage & privacy."));
            }
            CapturePreference::MeetingSpeakerLabels(enabled) => {
                next.meeting_speaker_labels = enabled;
                next.meeting_one_speaker = false;
            }
            #[cfg(any(test, feature = "workspace-ui"))]
            CapturePreference::MeetingOneSpeaker => {
                next.meeting_speaker_labels = false;
                next.meeting_one_speaker = true;
            }
        }
        self.save(next)
    }

    pub(super) fn take_preferences(&self) -> io::Result<TakeSnapshot> {
        let mut snapshot = TakeSnapshot::from_settings(&self.settings, &self.mode, &self.route_devices())?;
        snapshot.speaker_model = self.speaker_model.clone();
        Ok(snapshot)
    }

    pub(super) fn route_status(&self) -> (String, bool) {
        if self.capture.is_some() && !self.capture_ready {
            return ("Opening sources; awaiting first saved audio block".into(), false);
        }
        let idle;
        let snapshot = if let Some(snapshot) = &self.active_preferences {
            snapshot
        } else {
            idle = match self.take_preferences() {
                Ok(snapshot) => snapshot,
                Err(error) => return (error.to_string(), false),
            };
            if idle.captions_only()
                && let Some(setup) = self.recording_setup(idle.selection.as_ref().map(|s| s.executable.as_path()))
            {
                return (setup.message().into(), false);
            }
            &idle
        };
        let labels = snapshot
            .routes
            .iter()
            .map(route_label)
            .collect::<Vec<_>>()
            .join(", ");
        if self.capture_ready {
            (format!("Recording · selected sources: {labels}"), false)
        } else {
            (format!("Ready to start · {labels}"), true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn named(input: &str) -> AudioRoute {
        AudioRoute::Input(Some(input.to_owned()))
    }

    fn devices() -> RouteDevices {
        RouteDevices::from_names(
            &["Desk".into(), "Room".into(), "Twin".into(), "Twin".into()],
            &["Headphones".into(), "Speakers".into()],
        )
    }

    #[test]
    fn normalization_choice_is_frozen_at_start() {
        let mut settings = Settings::default();
        let first = TakeSnapshot::from_settings(&settings, "Dictation", &devices()).unwrap();
        settings.pre_normalize_live_audio = true;
        let second = TakeSnapshot::from_settings(&settings, "Dictation", &devices()).unwrap();
        assert!(!first.pre_normalize_live_audio);
        assert!(second.pre_normalize_live_audio);
    }

    #[test]
    fn live_join_mode_is_frozen_at_start_and_defaults_to_boundary_safe() {
        let mut settings = Settings::default();
        let first = TakeSnapshot::from_settings(&settings, "Dictation", &devices()).unwrap();
        settings.live_join_mode = utterlane_desktop::settings::LiveJoinMode::MobileTimestamp;
        let second = TakeSnapshot::from_settings(&settings, "Dictation", &devices()).unwrap();
        assert_eq!(
            first.live_join_mode,
            utterlane_desktop::settings::LiveJoinMode::DesktopBoundarySafe
        );
        assert_eq!(
            second.live_join_mode,
            utterlane_desktop::settings::LiveJoinMode::MobileTimestamp
        );
    }

    #[test]
    fn legacy_microphone_survives_without_becoming_lecture_playback() {
        let settings: Settings = serde_json::from_str(r#"{"microphone":"Desk"}"#).unwrap();
        for mode in ["Notes", "Dictation", "Agentic", "Meeting"] {
            assert_eq!(selected(&settings, mode), [named("Desk")]);
        }
        assert_eq!(selected(&settings, "Lecture"), [AudioRoute::Playback(None)]);
    }

    #[test]
    fn changes_are_per_mode_durable_and_cannot_drop_the_last_source() {
        let root = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        let devices = devices();
        for mode in MODES {
            let first = named("Desk");
            let second = named("Room");
            toggle(&mut settings, &devices, mode, first.clone(), true).unwrap();
            toggle(&mut settings, &devices, mode, second.clone(), true).unwrap();
            if mode == "Lecture" {
                toggle(
                    &mut settings,
                    &devices,
                    mode,
                    AudioRoute::Playback(None),
                    false,
                )
                .unwrap();
            }
            assert_eq!(selected(&settings, mode), [first.clone(), second.clone()]);
            toggle(&mut settings, &devices, mode, first, false).unwrap();
            assert!(toggle(&mut settings, &devices, mode, second.clone(), false).is_err());
            assert_eq!(selected(&settings, mode), [second]);
        }
        toggle(&mut settings, &devices, "Meeting", named("Desk"), true).unwrap();
        settings.save(root.path()).unwrap();
        let reloaded = Settings::load(root.path()).unwrap();
        assert_eq!(
            selected(&reloaded, "Meeting"),
            [named("Room"), named("Desk")]
        );
        assert_eq!(selected(&reloaded, "Notes"), [named("Room")]);
    }

    #[test]
    fn reject_ambiguous_absent_and_nonlecture_playback_and_allow_removing_a_missing_device() {
        let devices = devices();
        let mut settings = Settings::default();
        for route in [
            named("Twin"),
            named("Unplugged"),
            AudioRoute::Playback(Some("Desk".into())),
        ] {
            assert!(toggle(&mut settings, &devices, "Lecture", route, true).is_err());
        }
        for mode in ["Notes", "Dictation", "Agentic", "Meeting"] {
            assert!(
                toggle(
                    &mut settings,
                    &devices,
                    mode,
                    AudioRoute::Playback(Some("Speakers".into())),
                    true
                )
                .is_err()
            );
        }
        settings
            .capture_routes
            .insert("Notes".into(), vec![named("Unplugged"), named("Desk")]);
        let degraded = TakeSnapshot::from_settings(&settings, "Notes", &devices).unwrap();
        // A disconnected first input must remain the failed primary, not relabel the surviving second input as its substitute.
        assert_eq!(degraded.routes, [named("Unplugged"), named("Desk")]);
        assert!(
            TakeSnapshot::from_settings(&settings, "Notes", &RouteDevices::default()).is_err()
        );
        toggle(&mut settings, &devices, "Notes", named("Unplugged"), false).unwrap();
        assert!(TakeSnapshot::from_settings(&settings, "Notes", &devices).is_ok());
    }

    #[test]
    fn explicit_one_speaker_prevents_automatic_labeling_even_with_a_legacy_opt_in() {
        let settings: Settings = serde_json::from_str(
            r#"{"meeting_speaker_labels":true,"meeting_one_speaker":true}"#,
        ).unwrap();
        let meeting = TakeSnapshot::from_settings(&settings, "Meeting", &devices()).unwrap();
        assert!(!meeting.speaker_labels, "fixed attribution must not request the model");
        assert!(meeting.one_speaker);
        assert!(!TakeSnapshot::from_settings(&settings, "Notes", &devices()).unwrap().one_speaker);
    }

    #[test]
    fn take_freezes_routes_model_language_and_retention_without_probing_the_model() {
        let devices = devices();
        let mut settings = Settings {
            engine: Some("nonexistent-crispasr".into()),
            model: Some("not-installed.gguf".into()),
            recognition_language: Some("fr".into()),
            meeting_speaker_labels: true,
            keep_audio: true,
            keep_history: false,
            ..Default::default()
        };
        for output in ["Speakers", "Headphones"] {
            toggle(
                &mut settings,
                &devices,
                "Lecture",
                AudioRoute::Playback(Some(output.into())),
                true,
            )
            .unwrap();
        }
        let take = TakeSnapshot::from_settings(&settings, "Lecture", &devices).unwrap();
        settings.final_decode = true;
        settings.recognition_language = Some("en".into());
        settings.model = None;
        settings.keep_audio = false;
        settings.capture_routes.clear();
        let cfg = take.selection.as_ref().unwrap();
        assert_eq!(cfg.model, PathBuf::from("not-installed.gguf"));
        assert_eq!(cfg.language.as_deref(), Some("fr"));
        assert_eq!(
            take.native_sources(),
            [
                CaptureSource::Playback(Some("Speakers".into())),
                CaptureSource::Playback(Some("Headphones".into())),
            ]
        );
        assert!(take.retention.text.is_none() && take.retention.audio.is_some());
        assert!(!take.speaker_labels);
        assert!(
            take.meeting_speaker_labels && !take.meeting_one_speaker,
            "a non-Meeting start must still freeze the future-take Meeting policy for live mode switches"
        );
        let meeting = TakeSnapshot::from_settings(&settings, "Meeting", &devices).unwrap();
        assert!(!take.final_decode && meeting.final_decode);
        assert!(meeting.selection.is_none() && meeting.speaker_labels);
        assert_eq!(meeting.language.as_deref(), Some("en"));
    }

    #[test]
    #[ignore = "run from a private stage with the qualified CrispASR bundle beside this test binary"]
    fn a_take_freezes_the_bundled_engine_until_the_next_start() {
        let installed = local_asr::bundled_executable().expect("stage the bundled CrispASR first");
        let custom = PathBuf::from("custom.gguf");
        let mut settings = Settings { model: Some(custom.clone()), ..Default::default() };
        let devices = devices();
        let take = TakeSnapshot::from_settings(&settings, "Dictation", &devices).unwrap();
        settings.engine = Some("explicit-crispasr".into());
        settings.model = Some("catalog.gguf".into());
        let next = TakeSnapshot::from_settings(&settings, "Dictation", &devices).unwrap();

        let first = take.selection.as_ref().unwrap();
        assert_eq!(first.executable, installed);
        assert_eq!(first.model, custom);
        let second = next.selection.as_ref().unwrap();
        assert_eq!(second.executable, PathBuf::from("explicit-crispasr"));
        assert_eq!(second.model, PathBuf::from("catalog.gguf"));
    }

    #[test]
    fn controller_saves_only_valid_changes_and_offers_lecture_after_microphone_discovery_fails() {
        use super::super::{Request, run_with_platform};
        use std::sync::mpsc;
        use utterlane_desktop::app_data::AppData;

        let root = tempfile::tempdir().unwrap();
        let workspace = AppData::open(root.path()).unwrap();
        let (tx, rx) = mpsc::channel();
        let (ui, events) = mpsc::channel();
        let output = AudioRoute::Playback(Some("Headphones".into()));
        let changes = [
            CapturePreference::Language(Some("FR".into())),
            CapturePreference::Language(Some("--bad".into())),
            CapturePreference::LectureTranscript(true),
            CapturePreference::LectureAudioTracks(false),
            CapturePreference::MeetingSpeakerLabels(true),
            CapturePreference::FinalDecode(true),
            CapturePreference::LiveJoinMode(utterlane_desktop::settings::LiveJoinMode::MobileTimestamp),
            CapturePreference::Route {
                mode: "Lecture".into(),
                source: output.clone(),
                enabled: true,
            },
            CapturePreference::Route {
                mode: "Meeting".into(),
                source: output.clone(),
                enabled: true,
            },
        ];
        for change in changes {
            tx.send(Request::CapturePreference(change)).unwrap();
        }
        tx.send(Request::Mode("Lecture".into())).unwrap();
        tx.send(Request::Quit).unwrap();
        run_with_platform(
            workspace,
            rx,
            tx,
            ui,
            || Err(io::Error::other("synthetic microphone discovery failure")),
            || Ok(vec!["Headphones".into()]),
            |_| panic!("no clipboard action requested"),
        );
        let saved = Settings::load(root.path()).unwrap();
        assert!(saved.final_decode);
        assert_eq!(
            saved.live_join_mode,
            utterlane_desktop::settings::LiveJoinMode::MobileTimestamp
        );
        assert_eq!(selected(&saved, "Lecture"), [output]);
        assert_eq!(selected(&saved, "Meeting"), [AudioRoute::Input(None)]);
        assert_eq!(saved.recognition_language.as_deref(), Some("fr"));
        let updates: Vec<_> = events.try_iter().collect();
        assert!(
            saved.keep_history && saved.keep_audio && saved.meeting_speaker_labels,
            "saved history/audio/labels = {:?}; notices: {:?}",
            (saved.keep_history, saved.keep_audio, saved.meeting_speaker_labels),
            updates.iter().filter_map(|event| match event { Update::Notice(notice) => Some(notice), _ => None }).collect::<Vec<_>>(),
        );
        assert!(updates.iter().any(|update| matches!(update, Update::Capture { mode, can_start: true, .. } if mode == "Lecture")));
        assert!(updates.iter().any(|update| matches!(update, Update::Notice(text) if text.contains("shared retention settings"))));
    }

    #[test]
    fn meeting_speaker_switch_persists_explicit_off_automatic_and_one_speaker_choices() {
        use super::super::{Request, run_with_platform};
        use std::sync::mpsc;
        use utterlane_desktop::app_data::AppData;

        for (steps, expected) in [
            (vec![CapturePreference::MeetingSpeakerLabels(true)], (true, false)),
            (
                vec![
                    CapturePreference::MeetingSpeakerLabels(true),
                    CapturePreference::MeetingSpeakerLabels(false),
                ],
                (false, false),
            ),
            (
                vec![
                    CapturePreference::MeetingOneSpeaker,
                ],
                (false, true),
            ),
            (
                vec![
                    CapturePreference::MeetingOneSpeaker,
                    CapturePreference::MeetingSpeakerLabels(false),
                ],
                (false, false),
            ),
            (
                vec![
                    CapturePreference::MeetingOneSpeaker,
                    CapturePreference::MeetingSpeakerLabels(true),
                ],
                (true, false),
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let workspace = AppData::open(root.path()).unwrap();
            let (tx, rx) = mpsc::channel();
            let (ui, _events) = mpsc::channel();
            for change in steps {
                tx.send(Request::CapturePreference(change)).unwrap();
            }
            tx.send(Request::Quit).unwrap();
            run_with_platform(
                workspace,
                rx,
                tx,
                ui,
                || Ok(vec![]),
                || Ok(vec![]),
                |_| panic!("no clipboard action requested"),
            );
            let saved = Settings::load(root.path()).unwrap();
            assert_eq!(
                (saved.meeting_speaker_labels, saved.meeting_one_speaker),
                expected
            );
        }
    }

    #[test]
    fn preferences_refuse_more_tracks_or_longer_names_than_the_native_receipt_can_open() {
        let mut names: Vec<_> = (0..=MAX_ROUTES).map(|i| format!("Input {i}")).collect();
        let too_long = "x".repeat(MAX_LABEL + 1);
        names.push(too_long.clone());
        let devices = RouteDevices::from_names(&names, &[]);
        let mut settings = Settings::default();
        assert!(toggle(&mut settings, &devices, "Meeting", named(&too_long), true).is_err());
        for name in &names[..MAX_ROUTES] {
            toggle(&mut settings, &devices, "Meeting", named(name), true).unwrap();
        }
        assert!(
            toggle(
                &mut settings,
                &devices,
                "Meeting",
                named(&names[MAX_ROUTES]),
                true
            )
            .is_err()
        );
        assert_eq!(selected(&settings, "Meeting").len(), MAX_ROUTES);
    }
}
