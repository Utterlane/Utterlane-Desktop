//! Route editing is independent of the active take and its mode. Show only the settings acknowledged by the service after its atomic save.

use super::{
    Effect, Message, Preferences, Request, Section, invalid,
    view::{action, card, heading, hint},
};
use crate::workspace::{keyboard_pick_list, keyboard_toggle, named_keyboard_radio};
use iced::{
    Center, Element,
    widget::{Column, column, container, row, text, tooltip},
};
use std::{collections::BTreeSet, fmt, io};
use utterlane_controller::service::capture_preferences::{
    AudioRoute, CapturePreference, CapturePreferences, CueKind, MODES, route_label,
};

#[derive(Clone, Debug)]
pub enum RouteMessage {
    EditMode(String),
    Change(CapturePreference),
}

#[derive(Default)]
pub(super) struct RouteEditor {
    confirmed: Option<CapturePreferences>,
    mode: Option<String>,
    home_mode: Option<String>,
}

impl RouteEditor {
    pub(super) fn observe(&mut self, value: &CapturePreferences) {
        self.confirmed = Some(value.clone());
    }

    pub(super) fn clear_home_context(&mut self) -> bool {
        self.home_mode.take().is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Language(&'static str, &'static str);

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.1)
    }
}

const LANGUAGES: [Language; 15] = [
    Language("", "Detect automatically"),
    Language("en", "English"),
    Language("fr", "French"),
    Language("de", "German"),
    Language("es", "Spanish"),
    Language("it", "Italian"),
    Language("pt", "Portuguese"),
    Language("nl", "Dutch"),
    Language("pl", "Polish"),
    Language("ja", "Japanese"),
    Language("ko", "Korean"),
    Language("zh", "Chinese"),
    Language("ar", "Arabic"),
    Language("hi", "Hindi"),
    Language("uk", "Ukrainian"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeetingLabels {
    Off,
    Automatic,
    One,
}

impl fmt::Display for MeetingLabels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "Speaker labels off",
            Self::Automatic => "Identify speakers automatically",
            Self::One => "One speaker (no speaker model)",
        })
    }
}

fn change(value: CapturePreference) -> Message {
    Message::Routes(RouteMessage::Change(value))
}

const LIVE_JOIN_BOUNDARY_SAFE_LABEL: &str = "Boundary-safe join (default)";
const LIVE_JOIN_MOBILE_TIMESTAMP_LABEL: &str = "Mobile-style fast join";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ResourceCount(u16);

impl fmt::Display for ResourceCount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 { formatter.write_str("Auto") } else { write!(formatter, "{}", self.0) }
    }
}

impl Preferences {
    pub(super) fn advanced(&self) -> Element<'_, Message> {
        let enabled = self.routes.confirmed.as_ref().is_some_and(|prefs| prefs.pre_normalize_live_audio);
        let writable = self.writable == Some(true) && self.routes.confirmed.is_some();
        let message = change(CapturePreference::PreNormalizeLiveAudio(!enabled));
        let toggle = crate::workspace::animated_switch(
            enabled,
            writable,
            message.clone(),
        );
        let choice = row![toggle, text("Pre-normalize to 16 kHz").size(14)]
            .spacing(10)
            .align_y(Center);
        let control = crate::workspace::keyboard_choice(choice.into(), writable.then_some(message));
        let info = tooltip(
            container(text("ⓘ").size(17)).padding([2, 4]),
            text("Experimental. For new recordings with compatible live recognition, converts the input to 16 kHz mono when that reduces the data sent. This setting does not change how audio is saved.\n\nFor 48 kHz stereo, this sends about one-sixth as much audio through the pipe.\n\nConversion adds a processing step and has not been shown to speed up decoding.")
                .size(13)
                .width(280),
            tooltip::Position::Bottom,
        )
        .gap(5)
        .padding(9)
        .snap_within_viewport(true)
        .style(container::rounded_box);
        let info = crate::workspace::focusable_tooltip(info);
        card("Live recognition audio", column![
            row![control, info].spacing(6).align_y(Center),
        ])
    }

    pub(crate) fn discard_key(&self) -> utterlane_desktop::settings::DiscardKey {
        let key = self.configured_discard_key();
        if self.discard_key_conflicts(key) {
            utterlane_desktop::settings::DiscardKey::Off
        } else {
            key
        }
    }

    pub(super) fn configured_discard_key(&self) -> utterlane_desktop::settings::DiscardKey {
        self.routes.confirmed.as_ref().map_or_else(Default::default, |prefs| prefs.discard_key)
    }

    fn discard_key_conflicts(&self, key: utterlane_desktop::settings::DiscardKey) -> bool {
        let Ok(chord) = key.to_string().parse::<platform_actions::Chord>() else { return false };
        platform_actions::Shortcut::ALL.into_iter().any(|shortcut| self.bindings().get(shortcut) == Some(chord))
    }

    pub(super) fn live_join_mode_control(&self) -> Element<'_, Message> {
        use utterlane_desktop::settings::LiveJoinMode;
        let selected = self.routes.confirmed.as_ref().map(|prefs| prefs.live_join_mode);
        let enabled = self.writable == Some(true) && selected.is_some();
        column![
            named_keyboard_radio(
                super::view::LIVE_JOIN_BOUNDARY_SAFE_ID,
                LIVE_JOIN_BOUNDARY_SAFE_LABEL,
                LiveJoinMode::DesktopBoundarySafe,
                selected,
                enabled,
                |mode| change(CapturePreference::LiveJoinMode(mode)),
            ),
            named_keyboard_radio(
                super::view::LIVE_JOIN_MOBILE_TIMESTAMP_ID,
                LIVE_JOIN_MOBILE_TIMESTAMP_LABEL,
                LiveJoinMode::MobileTimestamp,
                selected,
                enabled,
                |mode| change(CapturePreference::LiveJoinMode(mode)),
            ),
        ]
        .spacing(8)
        .into()
    }

    pub(super) fn discard_key_control(&self) -> Element<'_, Message> {
        use utterlane_desktop::settings::DiscardKey;
        let options = if self.writable == Some(true) && self.routes.confirmed.is_some() {
            DiscardKey::OPTIONS.as_slice()
        } else {
            &[]
        };
        keyboard_pick_list(options, Some(self.configured_discard_key()), "", |key| change(CapturePreference::DiscardKey(key)))
    }

    pub(super) fn speech_resource_control(&self, threads: bool) -> Element<'_, Message> {
        use utterlane_desktop::settings::DecodeResources;

        let (counts, selected, update): (&[u16], _, fn(u16) -> CapturePreference) = if threads {
            (
                &DecodeResources::THREAD_COUNTS,
                self.routes.confirmed.as_ref().and_then(|settings| settings.decoder_resources.threads),
                CapturePreference::SpeechThreads,
            )
        } else {
            (
                &DecodeResources::PROCESSOR_COUNTS,
                self.routes.confirmed.as_ref().and_then(|settings| settings.decoder_resources.processors),
                CapturePreference::SpeechProcessors,
            )
        };
        let choices: Vec<_> = if self.writable == Some(true) && self.routes.confirmed.is_some() {
            counts.iter().copied().map(ResourceCount).collect()
        } else {
            Vec::new()
        };
        keyboard_pick_list(choices, Some(ResourceCount(selected.unwrap_or(0))), "", move |count| change(update(count.0)))
    }

    pub(super) fn cue_control(&self, kind: CueKind) -> Element<'_, Message> {
        let current = self.routes.confirmed.as_ref().map(|prefs| match kind {
            CueKind::Started => &prefs.start_cue,
            CueKind::Completed => &prefs.completion_cue,
        });
        let custom = current.and_then(|(_, path)| path.as_ref());
        let writable = self.writable == Some(true) && current.is_some();
        let label = match kind {
            CueKind::Started => "Play a cue when recording starts",
            CueKind::Completed => "Play transcript-ready and recording-error cues",
        };
        let sound = custom.and_then(|path| path.file_name()).map_or_else(
            || "Built-in cue".into(), |name| name.to_string_lossy().into_owned(),
        );
        let sound = if kind == CueKind::Completed {
            format!("{sound} · Recording errors always use a separate built-in cue.")
        } else {
            sound
        };
        column![
            keyboard_toggle(
                current.is_none_or(|(enabled, _)| *enabled), label, writable,
                move |enabled| change(CapturePreference::CueEnabled(kind, enabled)),
            ),
            hint(sound),
            iced::widget::row![
                action("Choose WAV…", Message::PickCue(kind), writable),
                action("Use built-in", change(CapturePreference::CueFile(kind, None)), writable && custom.is_some()),
            ].spacing(8).wrap(),
        ].spacing(5).into()
    }

    pub(super) fn background_jobs_control(&self) -> Element<'_, Message> {
        let selected = self.routes.confirmed.as_ref().map(|prefs| prefs.background_jobs);
        let choices = if self.writable == Some(true) && selected.is_some() {
            utterlane_desktop::settings::Settings::BACKGROUND_JOB_CHOICES.as_slice()
        } else {
            &[]
        };
        keyboard_pick_list(choices, selected, "", |limit| {
            change(CapturePreference::BackgroundJobs(limit))
        })
    }

    pub(super) fn auto_copy_control(&self) -> Element<'_, Message> {
        keyboard_toggle(
            self.routes.confirmed.as_ref().is_none_or(|prefs| prefs.auto_copy),
            "Copy final dictation to clipboard",
            self.writable == Some(true) && self.routes.confirmed.is_some(),
            |enabled| change(CapturePreference::AutoCopy(enabled)),
        )
    }

    pub(super) fn auto_paste_control(&self) -> Element<'_, Message> {
        keyboard_toggle(
            self.routes.confirmed.as_ref().is_none_or(|prefs| prefs.auto_paste),
            "Paste after shortcut dictation",
            self.writable == Some(true) && self.routes.confirmed.is_some(),
            |enabled| change(CapturePreference::AutoPaste(enabled)),
        )
    }

    pub(super) fn stream_typing_control(&self) -> Element<'_, Message> {
        let enabled = self.routes.confirmed.as_ref().is_some_and(|prefs| prefs.stream_typing);
        let supported = platform_actions::supports_direct_text_input();
        let label = match (supported, enabled) {
            (true, true) => "Type while recording: On",
            (true, false) => "Type while recording: Off",
            (false, true) => "Turn off unavailable typing",
            (false, false) => "Type while recording: Unavailable",
        };
        super::view::action(
            label,
            change(CapturePreference::StreamTyping(!enabled)),
            self.writable == Some(true) && self.routes.confirmed.is_some() && (supported || enabled),
        )
    }

    pub fn selected_route_label(&self, mode: &str) -> Option<String> {
        let routes = self.routes.confirmed.as_ref()?.routes.get(mode)?;
        Some(
            routes
                .iter()
                .map(route_label)
                .collect::<Vec<_>>()
                .join(", "),
        )
    }

    fn route_mode(&self) -> &str {
        self.routes.home_mode.as_deref().or(self.routes.mode.as_deref()).unwrap_or_else(|| {
            if self.mode.is_empty() {
                "Dictation"
            } else {
                &self.mode
            }
        })
    }

    pub(crate) fn show_home_routes(&mut self, mode: String) {
        self.show(Section::Audio);
        if MODES.contains(&mode.as_str()) {
            self.routes.home_mode = Some(mode);
        }
    }

    pub(super) fn home_route_context(&self) -> bool {
        self.routes.home_mode.is_some()
    }

    /// Confirmed Meeting speaker-label choice: (switch on for automatic
    /// detection or One speaker, one-speaker fixed attribution active).
    pub(crate) fn meeting_speaker_choice(&self) -> Option<(bool, bool)> {
        let prefs = self.routes.confirmed.as_ref()?;
        Some((
            prefs.meeting_speaker_labels || prefs.meeting_one_speaker,
            prefs.meeting_one_speaker,
        ))
    }

    pub(crate) fn capture_preferences_writable(&self) -> bool {
        self.writable == Some(true) && self.routes.confirmed.is_some()
    }

    pub(super) fn apply_routes(&mut self, msg: RouteMessage) -> io::Result<Effect> {
        match msg {
            RouteMessage::EditMode(mode) => {
                if self.home_route_context() || !MODES.contains(&mode.as_str()) {
                    return Err(invalid("Choose a listed capture mode."));
                }
                self.routes.mode = Some(mode);
                Ok(Effect::None)
            }
            RouteMessage::Change(change) => {
                if let CapturePreference::DiscardKey(key) = &change && self.discard_key_conflicts(*key) {
                    return Err(invalid("This key is already assigned to an app shortcut."));
                }
                self.require_write()?;
                if self.routes.confirmed.is_none() {
                    return Err(invalid("Waiting for capture preferences."));
                }
                if let CapturePreference::Route { mode, .. } = &change
                    && mode != self.route_mode()
                {
                    return Err(invalid(
                        "The selected route editor has changed. Review the current mode.",
                    ));
                }
                Ok(Effect::Request(Request::CapturePreference(change)))
            }
        }
    }

    pub(super) fn routes_view(&self) -> Element<'_, Message> {
        let mode = self.route_mode();
        let discovery_unavailable = self.device_discovery_unavailable();
        let mut body = if self.home_route_context() {
            column![
                hint(format!("Audio routes for {mode}. Changes apply to new takes. A recording in progress keeps its original sources.")),
                action("All settings", Message::Navigate(Section::Audio), true),
            ]
        } else {
            column![
                hint("Choose sources for each mode. Changes apply to its next recording."),
                heading("Configure routes for", 14),
                keyboard_pick_list(
                    MODES,
                    MODES.iter().copied().find(|name| *name == mode),
                    "",
                    |name| Message::Routes(RouteMessage::EditMode(name.into()))
                ),
            ]
        };
        body = body.push(action("Refresh audio devices", Message::RefreshInputs, discovery_unavailable.is_none()));
        if let Some(reason) = discovery_unavailable {
            body = body.push(hint(reason));
        }
        let Some(confirmed) = &self.routes.confirmed else {
            return card(
                "Capture sources",
                body.push(hint("Waiting for capture preferences…")),
            );
        };
        let selected = confirmed
            .routes
            .get(mode)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if let Some(primary) = selected.first() {
            body = body.push(hint(format!(
                "Speech recognition uses {}. Additional sources are separate audio tracks.",
                route_label(primary)
            )));
        }
        let groups = if mode == "Lecture" { 2 } else { 1 };
        for group in 0..groups {
            let playback = group == 1;
            let (title, devices, default) = if playback {
                (
                    "Audio outputs · loopback",
                    &confirmed.devices.playback,
                    AudioRoute::Playback(None),
                )
            } else {
                (
                    "Audio inputs",
                    &confirmed.devices.inputs,
                    AudioRoute::Input(None),
                )
            };
            body = body.push(heading(title, 15));
            let mut options = BTreeSet::from([default]);
            options.extend(devices.keys().cloned().map(|name| {
                if playback {
                    AudioRoute::Playback(Some(name))
                } else {
                    AudioRoute::Input(Some(name))
                }
            }));
            // Keep selected, disconnected endpoints visible and removable. Never quietly substitute another microphone.
            options.extend(
                selected
                    .iter()
                    .filter(|route| matches!(route, AudioRoute::Playback(_)) == playback)
                    .cloned(),
            );
            for source in options {
                let checked = selected.contains(&source);
                let available = confirmed.devices.available(&source);
                let enabled = self.writable == Some(true) && (available || checked);
                let label = if available {
                    route_label(&source).to_owned()
                } else {
                    format!("{} · unavailable or ambiguous", route_label(&source))
                };
                let mode = mode.to_owned();
                body = body.push(keyboard_toggle(checked, label, enabled, move |enabled| {
                    change(CapturePreference::Route {
                        mode: mode.clone(),
                        source: source.clone(),
                        enabled,
                    })
                }));
            }
            if devices.is_empty() {
                body = body.push(hint(if playback {
                    "No native playback capture endpoints reported."
                } else {
                    "No microphone inputs reported."
                }));
            }
        }
        if mode != "Lecture" {
            body = body.push(hint("Computer playback is available in Lecture."));
        }
        card("Capture sources", body.push(hint("Keep at least one source selected. Select named devices to use multiple sources. A system default replaces named devices of the same kind.")))
    }

    pub(crate) fn language_view(&self) -> Element<'_, Message> {
        let mut body = column![heading("Recognition language", 14)].spacing(5);
        let Some(state) = &self.routes.confirmed else {
            return body.push(hint("Waiting for language settings…")).into();
        };
        let code = state.language.as_deref().unwrap_or("");
        let current = LANGUAGES.into_iter().find(|language| language.0 == code);
        if self.writable == Some(true) {
            body = body.push(
                keyboard_pick_list(LANGUAGES, current, code, |language| {
                    change(CapturePreference::Language(
                        (!language.0.is_empty()).then(|| language.0.to_owned()),
                    ))
                }),
            );
        } else {
            body = body.push(hint(current.map_or(code, |language| language.1)));
        }
        body.push(hint(
            "Applies to future recordings. Language support depends on the selected speech model.",
        ))
        .into()
    }

    pub(super) fn final_decode_view(&self) -> Element<'_, Message> {
        let Some(state) = &self.routes.confirmed else {
            return hint("Waiting for final decoding settings…");
        };
        keyboard_toggle(
            state.final_decode, "Run a full final decode after Stop", self.writable == Some(true),
            |on| change(CapturePreference::FinalDecode(on)),
        )
    }

    pub(super) fn model_idle_view(&self) -> Element<'_, Message> {
        #[derive(Clone, Copy, PartialEq)]
        struct Idle(Option<u32>);
        impl std::fmt::Display for Idle {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self.0 {
                    Some(0) => f.write_str("Immediate"),
                    Some(minutes @ 1..=59) => write!(f, "{minutes} min"),
                    Some(minutes) => write!(f, "{} h", minutes / 60),
                    None => f.write_str("Never"),
                }
            }
        }
        let available = self.bundled_resident && self.engine.is_none();
        let Some(state) = &self.routes.confirmed else {
            return hint("Waiting for speech model settings…");
        };
        // The stored choice survives an engine that cannot apply it. Never present the
        // stored value as effective there: only a compatible bundled resident worker
        // honours the idle timer, while an external command-line engine releases its
        // model after each call. A read-only settings file keeps the same honest value.
        let choices = if available && self.writable == Some(true) {
            keyboard_pick_list(
                utterlane_desktop::settings::SPEECH_MODEL_IDLE_CHOICES.map(Idle),
                Some(Idle(state.model_idle)),
                "",
                |limit| change(CapturePreference::ModelIdle(limit.0)),
            )
        } else if available {
            hint(Idle(state.model_idle).to_string())
        } else {
            hint("N/A")
        };
        column![
            choices,
            hint(if available {
                "For Parakeet with the bundled engine. The timer starts after recognition finishes."
            } else if self.engine.is_some() {
                "The timer is unavailable with this command-line engine: it releases its model after each call. Your saved preference will apply when a compatible bundled session worker runs."
            } else {
                "The timer is unavailable because no compatible bundled session worker is installed. Your saved preference will apply when one becomes available."
            })
        ].spacing(6).into()
    }

    pub(super) fn mode_options_view(&self) -> Element<'_, Message> {
        let Some(state) = &self.routes.confirmed else {
            return hint("Waiting for mode preferences…");
        };
        match self.mode.as_str() {
            "Lecture" => card(
                "Lecture",
                column![
                    hint("Lecture uses the same transcript and audio retention as other modes."),
                    action(
                        "Storage & privacy",
                        Message::Navigate(Section::Storage),
                        true
                    ),
                ],
            ),
            "Meeting" => {
                let selected = if state.meeting_one_speaker {
                    MeetingLabels::One
                } else if state.meeting_speaker_labels {
                    MeetingLabels::Automatic
                } else {
                    MeetingLabels::Off
                };
                let choice = if self.writable == Some(true) {
                    keyboard_pick_list(
                        [MeetingLabels::Off, MeetingLabels::Automatic, MeetingLabels::One],
                        Some(selected),
                        "",
                        |mode| change(match mode {
                            MeetingLabels::Off => CapturePreference::MeetingSpeakerLabels(false),
                            MeetingLabels::Automatic => CapturePreference::MeetingSpeakerLabels(true),
                            MeetingLabels::One => CapturePreference::MeetingOneSpeaker,
                        }),
                    )
                } else {
                    hint(selected.to_string())
                };
                let mut options = column![
                    choice,
                    hint(if selected == MeetingLabels::One {
                        "All words in a new meeting are attributed to Speaker 1."
                    } else {
                        "Speaker labeling is optional. Plain transcription and capture continue if labeling is unavailable."
                    }),
                ];
                if selected != MeetingLabels::One {
                    options = options.push(action(
                        "Choose a speaker model…",
                        Message::Navigate(Section::Models),
                        true
                    ));
                }
                card("Meeting", options)
            }
            _ => Column::new().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn live_join_mode_radio_shows_and_requests_mobile_style_join() {
        use utterlane_desktop::settings::LiveJoinMode;
        let mut prefs = Preferences {
            writable: Some(true),
            section: Section::General,
            ..Default::default()
        };
        let change = || RouteMessage::Change(CapturePreference::LiveJoinMode(LiveJoinMode::MobileTimestamp));
        assert!(prefs.apply_routes(change()).is_err());
        prefs.routes.observe(&CapturePreferences::default());
        let words = crate::surfaces::surface_words(prefs.view().map(crate::app::Message::Preferences));
        for expected in ["Live transcription", "Window boundary join"] {
            assert!(words.iter().any(|word| word == expected), "{expected}: {words:?}");
        }
        assert!(words.iter().any(|word| word.contains("Mobile-style fast join assigns each word by start timestamp")));
        assert!(words.iter().any(|word| word.contains("A recording in progress keeps the join mode chosen when it started")));
        assert_eq!(LIVE_JOIN_BOUNDARY_SAFE_LABEL, "Boundary-safe join (default)");
        assert_eq!(LIVE_JOIN_MOBILE_TIMESTAMP_LABEL, "Mobile-style fast join");
        assert!(matches!(
            prefs.apply_routes(change()).unwrap(),
            Effect::Request(Request::CapturePreference(CapturePreference::LiveJoinMode(
                LiveJoinMode::MobileTimestamp
            )))
        ));
        assert_eq!(
            prefs.routes.confirmed.as_ref().unwrap().live_join_mode,
            LiveJoinMode::DesktopBoundarySafe,
            "the radio waits for the controller acknowledgement"
        );
        prefs.routes.observe(&CapturePreferences {
            live_join_mode: LiveJoinMode::MobileTimestamp,
            ..Default::default()
        });
        assert_eq!(
            prefs.routes.confirmed.as_ref().unwrap().live_join_mode,
            LiveJoinMode::MobileTimestamp
        );
        prefs.writable = Some(false);
        assert!(prefs.apply_routes(change()).is_err());
    }

    #[test]
    fn home_meeting_switch_maps_off_automatic_and_one_speaker_without_silent_retargeting() {
        let mut prefs = Preferences {
            writable: Some(true),
            ..Default::default()
        };
        let state = |prefs: &Preferences| prefs.meeting_speaker_choice();
        assert_eq!(state(&prefs), None);
        prefs.routes.observe(&CapturePreferences {
            meeting_speaker_labels: false,
            meeting_one_speaker: false,
            ..Default::default()
        });
        assert_eq!(state(&prefs), Some((false, false)));
        prefs.routes.observe(&CapturePreferences {
            meeting_speaker_labels: true,
            meeting_one_speaker: false,
            ..Default::default()
        });
        assert_eq!(state(&prefs), Some((true, false)));
        prefs.routes.observe(&CapturePreferences {
            meeting_speaker_labels: false,
            meeting_one_speaker: true,
            ..Default::default()
        });
        assert_eq!(state(&prefs), Some((true, true)));
        assert!(prefs.capture_preferences_writable());
        for flag in [true, false] {
            let change = CapturePreference::MeetingSpeakerLabels(flag);
            let effect = prefs
                .apply_routes(RouteMessage::Change(change))
                .unwrap();
            assert!(matches!(
                effect,
                Effect::Request(Request::CapturePreference(
                    CapturePreference::MeetingSpeakerLabels(enabled)
                )) if enabled == flag
            ));
        }
        // Turning the two-state switch Off explicitly clears One speaker; turning it
        // On selects Automatic rather than preserving a hidden three-way state.
        prefs.writable = Some(false);
        assert!(!prefs.capture_preferences_writable());
    }

    #[test]
    fn home_meeting_speaker_controls_show_off_ready_missing_model_and_one_speaker_states() {
        let mut view = crate::workspace::ViewState {
            page: crate::workspace::Page::Home,
            mode: "Meeting".into(),
            ..Default::default()
        };
        let mut prefs = Preferences {
            writable: Some(true),
            ..Default::default()
        };
        let words = |prefs: &Preferences, model_ready: bool, view: &crate::workspace::ViewState| {
            crate::surfaces::surface_words(
                crate::workspace::home_page(view, prefs, model_ready, false)
                    .map(crate::app::Message::Workspace),
            )
        };
        prefs.routes.observe(&CapturePreferences {
            meeting_speaker_labels: false,
            meeting_one_speaker: false,
            ..Default::default()
        });
        let off = words(&prefs, false, &view);
        for expected in ["Speaker labels", "Off", "Plain transcription only"] {
            assert!(off.iter().any(|word| word == expected), "{expected}: {off:?}");
        }
        prefs.routes.observe(&CapturePreferences {
            meeting_speaker_labels: true,
            meeting_one_speaker: false,
            ..Default::default()
        });
        let ready = words(&prefs, true, &view);
        for expected in ["Speaker labels", "On", "Speaker model ready"] {
            assert!(ready.iter().any(|word| word == expected), "{expected}: {ready:?}");
        }
        let missing = words(&prefs, false, &view);
        for expected in [
            "Speaker labels",
            "On",
            "Speaker model unavailable",
            "Set up speaker model",
        ] {
            assert!(
                missing.iter().any(|word| word == expected),
                "{expected}: {missing:?}"
            );
        }
        prefs.routes.observe(&CapturePreferences {
            meeting_speaker_labels: false,
            meeting_one_speaker: true,
            ..Default::default()
        });
        let one = words(&prefs, false, &view);
        for expected in ["Speaker labels", "On", "One speaker (no speaker model)"] {
            assert!(one.iter().any(|word| word == expected), "{expected}: {one:?}");
        }
        // The switch stays available during recording while the Meeting mode is shown.
        view.can_stop = true;
        view.active = true;
        let active = words(&prefs, false, &view);
        assert!(active.iter().any(|word| word == "Speaker labels"));
        assert!(active.iter().any(|word| word == "One speaker (no speaker model)"));
        assert!(
            active
                .iter()
                .any(|word| word.contains("Stop recording first to switch to Lecture")),
            "{active:?}"
        );
    }

    #[test]
    fn home_speaker_setup_button_exposes_its_settings_invoker_focus_target() {
        use iced::advanced::{
            Layout, layout::Limits,
            widget::{Id, Operation, Tree, operation},
        };
        use iced::{Font, Pixels, Renderer, Size};

        let view = crate::workspace::ViewState {
            page: crate::workspace::Page::Home,
            mode: "Meeting".into(),
            ..Default::default()
        };
        let mut prefs = Preferences {
            writable: Some(true),
            ..Default::default()
        };
        prefs.routes.observe(&CapturePreferences {
            meeting_speaker_labels: true,
            meeting_one_speaker: false,
            ..Default::default()
        });
        let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut ui = crate::workspace::home_page(&view, &prefs, false, false);
        let mut tree = Tree::new(ui.as_widget());
        let node = ui.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &Limits::new(Size::ZERO, Size::new(1200., 720.)),
        );
        let target = Id::from("home-meeting-speaker-setup");
        let mut focus = operation::focusable::focus(target.clone());
        ui.as_widget_mut().operate(
            &mut tree,
            Layout::new(&node),
            &renderer,
            &mut focus,
        );
        let mut query = operation::focusable::is_focused(target);
        ui.as_widget_mut().operate(
            &mut tree,
            Layout::new(&node),
            &renderer,
            &mut operation::black_box(&mut query),
        );
        assert!(
            matches!(query.finish(), operation::Outcome::Some(true)),
            "Settings must be able to restore focus to Set up speaker model"
        );
    }

    #[test]
    fn home_routes_are_pinned_to_the_opening_mode_without_overwriting_general_routes() {
        let mut prefs = Preferences::default();
        prefs.apply_routes(RouteMessage::EditMode("Lecture".into())).unwrap();
        prefs.show_home_routes("Meeting".into());
        prefs.mode = "Dictation".into();
        assert_eq!(prefs.route_mode(), "Meeting");
        prefs.show(Section::Audio);
        assert_eq!(prefs.route_mode(), "Lecture");
    }

    #[test]
    fn lecture_points_to_global_storage_without_separate_retention_controls() {
        let mut prefs = Preferences {
            writable: Some(true),
            mode: "Lecture".into(),
            ..Default::default()
        };
        prefs.routes.observe(&CapturePreferences::default());
        let words = crate::surfaces::surface_words(prefs.mode_options_view().map(crate::app::Message::Preferences));
        assert!(words.iter().any(|word| word == "Storage & privacy"));
        assert!(words.iter().any(|word| word == "Lecture uses the same transcript and audio retention as other modes."));
        assert!(!words.iter().any(|word| word == "Keep transcript" || word == "Keep separate audio tracks"));
    }

    #[test]
    fn changing_edited_mode_does_not_change_recording_mode_or_forward_a_stale_toggle() {
        let mut prefs = Preferences {
            writable: Some(true),
            mode: "Meeting".into(),
            ..Default::default()
        };
        prefs.routes.observe(&CapturePreferences {
            routes: BTreeMap::from([
                ("Meeting".into(), vec![AudioRoute::Input(None)]),
                ("Lecture".into(), vec![AudioRoute::Playback(None)]),
            ]),
            ..Default::default()
        });
        assert!(matches!(
            prefs
                .apply_routes(RouteMessage::EditMode("Lecture".into()))
                .unwrap(),
            Effect::None
        ));
        assert_eq!(prefs.mode, "Meeting");
        assert_eq!(prefs.route_mode(), "Lecture");
        assert!(
            prefs
                .apply_routes(RouteMessage::Change(CapturePreference::Route {
                    mode: "Meeting".into(),
                    source: AudioRoute::Input(None),
                    enabled: false,
                }))
                .is_err()
        );
    }

    #[test]
    fn changing_future_language_does_not_depend_on_idle_recorder_or_model() {
        let mut prefs = Preferences {
            writable: Some(true),
            editable_capture: false,
            ..Default::default()
        };
        prefs.routes.observe(&CapturePreferences::default());
        assert!(matches!(
            prefs.apply_routes(RouteMessage::Change(CapturePreference::Language(Some("fr".into())))).unwrap(),
            Effect::Request(Request::CapturePreference(CapturePreference::Language(Some(lang)))) if lang == "fr"
        ));
        assert!(prefs.routes.confirmed.as_ref().unwrap().language.is_none());
    }

    #[test]
    fn an_unavailable_engine_shows_na_instead_of_a_value_it_cannot_apply() {
        // A command-line engine releases its model after each call, and a missing
        // bundled worker cannot honour a timer. Neither may present the stored limit
        // as effective, including the ordinary 20-minute default.
        for (engine, resident, stored) in [
            (Some(PathBuf::from("external-crispasr.exe")), true, Some(20)),
            (Some(PathBuf::from("external-crispasr.exe")), true, Some(180)),
            (None, false, Some(60)),
        ] {
            let mut prefs = Preferences {
                writable: Some(true),
                engine,
                bundled_resident: resident,
                ..Default::default()
            };
            prefs
                .routes
                .observe(&CapturePreferences { model_idle: stored, ..Default::default() });
            let words = crate::surfaces::surface_words(
                prefs
                    .model_idle_view()
                    .map(crate::app::Message::Preferences),
            );
            assert!(
                words.iter().any(|word| word == "N/A"),
                "unavailable engine must show N/A: {words:?}"
            );
            assert!(
                !words
                    .iter()
                    .any(|word| matches!(word.as_str(), "20 min" | "1 h" | "3 h")),
                "unavailable engine must not display a stored limit: {words:?}"
            );
            assert_eq!(
                crate::surfaces::surface_focusable_count(
                    prefs
                        .model_idle_view()
                        .map(crate::app::Message::Preferences)
                ),
                0,
                "an unavailable engine must keep the idle value uneditable"
            );
        }
    }

    #[test]
    fn the_unavailable_idle_hint_names_the_engine_limitation() {
        for (engine, resident, limitation) in [
            (
                Some(PathBuf::from("external-crispasr.exe")),
                true,
                "releases its model after each call",
            ),
            (
                None,
                false,
                "no compatible bundled session worker is installed",
            ),
        ] {
            let mut prefs = Preferences {
                writable: Some(true),
                engine,
                bundled_resident: resident,
                ..Default::default()
            };
            prefs.routes.observe(&CapturePreferences {
                model_idle: Some(180),
                ..Default::default()
            });
            let words = crate::surfaces::surface_words(
                prefs
                    .model_idle_view()
                    .map(crate::app::Message::Preferences),
            );
            assert!(
                words.iter().any(|word| word.contains("timer is unavailable")),
                "missing unavailable hint: {words:?}"
            );
            assert!(
                words.iter().any(|word| word.contains(limitation)),
                "missing engine limitation: {words:?}"
            );
            assert!(words.iter().any(|word| word.contains("saved preference")));
        }
    }

    #[test]
    fn the_bundled_resident_engine_shows_the_idle_picker_and_forwards_a_choice() {
        let mut prefs = Preferences {
            writable: Some(true),
            engine: None,
            bundled_resident: true,
            ..Default::default()
        };
        prefs
            .routes
            .observe(&CapturePreferences { model_idle: Some(20), ..Default::default() });
        let view = || {
            prefs
                .model_idle_view()
                .map(crate::app::Message::Preferences)
        };
        let words = crate::surfaces::surface_words(view());
        assert!(!words.iter().any(|word| word == "N/A"));
        assert!(
            crate::surfaces::surface_focusable_count(view()) > 0,
            "the bundled resident engine must expose an editable idle picker"
        );
        // The picker starts at the stored 20 minutes; one arrow step submits 60.
        assert!(matches!(
            crate::surfaces::surface_choose_next(view()).as_slice(),
            [crate::app::Message::Preferences(Message::Routes(RouteMessage::Change(
                CapturePreference::ModelIdle(Some(60))
            )))]
        ));
        assert!(matches!(
            prefs
                .apply_routes(RouteMessage::Change(CapturePreference::ModelIdle(Some(180))))
                .unwrap(),
            Effect::Request(Request::CapturePreference(CapturePreference::ModelIdle(Some(180))))
        ));
    }

    #[test]
    fn final_decode_changes_wait_for_a_confirmed_service_save() {
        let mut prefs = Preferences {
            writable: Some(true),
            ..Default::default()
        };
        let change = || RouteMessage::Change(CapturePreference::FinalDecode(true));
        assert!(prefs.apply_routes(change()).is_err());
        prefs.routes.observe(&CapturePreferences::default());
        assert!(matches!(
            prefs.apply_routes(change()).unwrap(),
            Effect::Request(Request::CapturePreference(CapturePreference::FinalDecode(
                true
            )))
        ));
        assert!(!prefs.routes.confirmed.as_ref().unwrap().final_decode);
        prefs.routes.observe(&CapturePreferences {
            final_decode: true,
            ..Default::default()
        });
        assert!(prefs.routes.confirmed.as_ref().unwrap().final_decode);
    }
}
