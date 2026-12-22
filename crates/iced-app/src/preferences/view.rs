use super::*;
use crate::workspace::{keyboard_pick_list, keyboard_toggle, named_keyboard_pick_list};
use iced::{
    Alignment, Border, Color, Element, Fill, Font, Theme, color, font, gradient,
    widget::{
        Column, Text, button, column, container, keyed_column, responsive, row, scrollable, space,
        stack, svg, text, text_input,
    },
};
use std::fmt;
use utterlane_desktop::retention::{AudioFormat, RetentionWindow};

pub(super) const SECTIONS: [(Section, &str); 14] = [
    (Section::General, "General"),
    (Section::Appearance, "Appearance"),
    (Section::Hotkeys, "Hotkeys"),
    (Section::Floating, "Floating controls"),
    (Section::Reminders, "Recording reminders"),
    (Section::Capture, "Capture modes"),
    (Section::Models, "Models"),
    (Section::Vocabulary, "Vocabulary"),
    (Section::Audio, "Audio routes"),
    (Section::Engine, "Engine"),
    (Section::Storage, "Storage & privacy"),
    (Section::Updates, "Updates"),
    (Section::About, "About"),
    (Section::Advanced, "Advanced"),
];

pub(crate) type Pane<'a> = Element<'a, Message>;
pub(crate) const SETTINGS_FOCUS_SCOPE: &str = "settings-focus-scope";
pub(crate) const SETTINGS_CLOSE_ID: &str = "settings-close";
pub(crate) const SETTINGS_CONTENT_SCOPE: &str = "settings-content";
pub(crate) const THEME_PICKER_ID: &str = "settings-theme";
pub(crate) const PROGRESS_BAR_STYLE_PICKER_ID: &str = "settings-progress-bar-style";
pub(crate) const DIAGNOSTICS_OPEN_ID: &str = "settings-diagnostics-open";
pub(crate) const MODEL_CONFIRM_SCOPE: &str = "model-confirmation";
pub(crate) const MODEL_CANCEL_ID: &str = "model-confirmation-cancel";
pub(crate) const LIVE_JOIN_BOUNDARY_SAFE_ID: &str = "live-join-boundary-safe";
pub(crate) const LIVE_JOIN_MOBILE_TIMESTAMP_ID: &str = "live-join-mobile-timestamp";
pub(super) const CORRECTION_HEARD: &str = "correction-heard";
pub(super) const CORRECTION_WRITTEN: &str = "correction-written";

pub(crate) fn heading(label: &str, size: u16) -> Text<'_> {
    text(label).size(f32::from(size)).font(Font {
        weight: font::Weight::Semibold,
        ..Font::DEFAULT
    })
}

pub(crate) fn hint<'a>(value: impl Into<std::borrow::Cow<'a, str>>) -> Pane<'a> {
    text(value.into())
        .size(14)
        .style(|theme: &Theme| iced::widget::text::Style {
            color: Some(pair(theme, color!(0x617088), color!(0xADBAD0))),
        })
        .into()
}

fn model_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
    } else {
        format!("{:.0} MB", bytes as f64 / 1_000_000.0)
    }
}

fn local_model_path(path: &std::path::Path) -> Pane<'static> {
    text(format!("Selected file · {}", path.display()))
        .size(12)
        .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
        .style(|theme| iced::widget::text::Style {
            color: Some(pair(theme, color!(0x617088), color!(0xADBAD0))),
        })
        .into()
}

fn pair(theme: &Theme, light: Color, dark: Color) -> Color {
    if theme.extended_palette().is_dark {
        dark
    } else {
        light
    }
}

fn paper(theme: &Theme) -> container::Style {
    container::Style::default()
        .color(pair(theme, color!(0x15263F), color!(0xE9EFFC)))
        .background(pair(theme, Color::WHITE, color!(0x182438)))
}

pub(crate) fn card<'a>(title: &'a str, content: Column<'a, Message>) -> Pane<'a> {
    container(column![heading(title, 18), content.spacing(9)].spacing(10))
        .width(Fill)
        .padding(15)
        .style(|theme| {
            paper(theme).border(Border {
                color: pair(theme, color!(0xE5EAF3), color!(0x29374D)),
                width: 1.0,
                radius: 14.0.into(),
            })
        })
        .into()
}

pub(crate) fn action<'a>(label: &'a str, message: Message, enabled: bool) -> Pane<'a> {
    let id = message.picker_invoker();
    let button = crate::workspace::standard_button_widget(label, crate::workspace::Look::Command, false);
    let action = enabled.then_some(message);
    match id {
        Some(id) => crate::workspace::named_action_button(id, button, action),
        None => crate::workspace::action_button(button, action),
    }
}

pub(super) fn field<'a>(
    label: &'a str,
    value: &'a str,
    change: fn(String) -> Message,
    enabled: bool,
    placeholder: &'a str,
) -> Pane<'a> {
    column![
        heading(label, 14),
        text_input(placeholder, value)
            .size(14)
            .padding([8, 10])
            .on_input_maybe(enabled.then_some(change))
    ]
    .spacing(5)
    .into()
}

#[derive(Clone, Copy, PartialEq)]
struct Percent(u16);

impl fmt::Display for Percent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.0)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct WindowChoice(RetentionWindow);

impl WindowChoice {
    const ALL: [RetentionWindow; 7] = [
        RetentionWindow::OneHour,
        RetentionWindow::SixHours,
        RetentionWindow::OneDay,
        RetentionWindow::SevenDays,
        RetentionWindow::ThirtyDays,
        RetentionWindow::NinetyDays,
        RetentionWindow::Forever,
    ];
}

impl fmt::Display for WindowChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            RetentionWindow::OneHour => "1 hour",
            RetentionWindow::SixHours => "6 hours",
            RetentionWindow::OneDay => "1 day",
            RetentionWindow::SevenDays => "7 days",
            RetentionWindow::ThirtyDays => "30 days",
            RetentionWindow::NinetyDays => "90 days",
            RetentionWindow::Forever => "Forever",
        })
    }
}

fn history_asset(
    name: &'static str,
    on: bool,
    window: RetentionWindow,
    writable: bool,
    toggle: fn(bool) -> RetentionMessage,
    change: fn(RetentionWindow) -> RetentionMessage,
) -> Pane<'static> {
    let mut controls = column![
        keyboard_toggle(on, name, writable, move |on| Message::Retention(toggle(on)))
    ]
    .spacing(6);
    if on {
        controls = controls.push(heading("Keep for", 14));
        if writable {
            controls = controls.push(keyboard_pick_list(
                WindowChoice::ALL.map(WindowChoice),
                Some(WindowChoice(window)),
                "",
                move |selected| Message::Retention(change(selected.0)),
            ));
        } else {
            controls = controls.push(hint(WindowChoice(window).to_string()));
        }
    }
    controls.into()
}

impl Preferences {
    /// This is the dialog's contents. The host supplies the actual dialog/window, Escape and focus restoration.
    pub fn view(&self) -> Element<'_, Message> {
        let header = container(
            row![
                heading(if self.home_route_context() { "Recording settings" } else { "Settings" }, 21),
                space().width(Fill),
                 crate::workspace::named_action_button(
                     SETTINGS_CLOSE_ID,
                      crate::workspace::standard_button_widget(
                          if self.return_to_guide { "Back to guide" } else { "Close" },
                          crate::workspace::Look::Command,
                          false,
                      ),
                     Some(Message::Close),
                )
            ]
            .align_y(Alignment::Center)
            .spacing(12),
        )
        .padding([8, 16])
        .width(Fill)
        .style(|theme| {
            let gradient = gradient::Linear::new(std::f32::consts::FRAC_PI_2)
                .add_stop(0.0, pair(theme, color!(0xEDE9FC), color!(0x292043)))
                .add_stop(0.5, pair(theme, color!(0xE4EFFF), color!(0x1C3051)))
                .add_stop(1.0, pair(theme, color!(0xE3F6FF), color!(0x153349)));
            paper(theme).background(gradient)
        });
        let settings = container(column![header, responsive(|size| self.columns(size.width))])
            .id(SETTINGS_FOCUS_SCOPE)
            .width(Fill)
            .height(Fill);
        if let Some(confirmation) = self.model_confirmation() {
            stack![
                crate::workspace::covered(settings.into()),
                container(
                    container(scrollable(confirmation).id("model-confirmation-scroll"))
                        .max_width(580).max_height(240).width(Fill)
                ).padding(15).center(Fill).style(|_| container::Style::default()
                    .background(Color::from_rgba(0., 0., 0., 0.38)))
                    .id(MODEL_CONFIRM_SCOPE),
            ].into()
        } else {
            stack![settings].into()
        }
    }

    pub(crate) fn focus_scope(&self) -> &'static str {
        if self.choosing_model_storage() { MODEL_CONFIRM_SCOPE } else { SETTINGS_FOCUS_SCOPE }
    }

    fn columns(&self, width: f32) -> Pane<'_> {
        let compact = width <= 560.0;
        let mut navigation = Column::new().spacing(3);
        let mut title = "";
        for (section, label) in SECTIONS {
            let selected = self.section == section;
            if selected {
                title = label;
            }
            let mut content = row![].align_y(Alignment::Center).spacing(8);
            if !compact {
                content = content.push(glyph(section));
            }
            let title = if selected { format!("✓ {label}") } else { label.to_owned() };
            content = content.push(text(title)
                .size(if compact { 13 } else { 14 })
                .wrapping(text::Wrapping::WordOrGlyph));
            navigation = navigation.push(crate::workspace::action_button(
                button(content)
                    .width(Fill)
                    .padding(if compact { 7 } else { 10 })
                    .style(move |theme, status| {
                        if selected {
                            button::Style {
                                background: Some(
                                    pair(theme, color!(0xEAF1FF), color!(0x233954)).into(),
                                ),
                                text_color: pair(theme, color!(0x155ECC), color!(0xA4C7FF)),
                                border: Border {
                                    color: pair(theme, color!(0x748198), color!(0x8393AA)),
                                    radius: 8.0.into(),
                                    width: 1.0,
                                },
                                ..button::Style::default()
                            }
                        } else {
                            button::subtle(theme, status)
                        }
                    }),
                Some(Message::Navigate(section)),
            ));
        }
        let nav = container(scrollable(navigation.padding(if compact { 5 } else { 8 }))
            .id("settings-navigation-scroll"))
            .width((width * 0.24).clamp(106.0, 200.0))
            .height(Fill)
            .style(paper);
        let mut feedback = Column::new().spacing(7);
        if !self.notice.is_empty() {
            feedback = feedback.push(hint(self.notice.as_str()));
        }
        if let Some(error) = &self.error {
            feedback = feedback.push(hint(format!("Not saved: {error}")));
        }
        if self.section == Section::Updates
            && let Some(notice) = self.update_notice.as_deref()
        {
            feedback = feedback.push(hint(notice.to_owned()));
        }
        if self.service_sync_warning {
            feedback = feedback.push(hint("Preferences are published. Their survival after a power failure could not be confirmed."));
        }
        if self.ui_draft.is_some() {
            feedback = feedback.push(card(
                "Unsaved local preference",
                column![
                    hint("Your selection is still here. The previous settings are in use."),
                    row![
                        action("Retry save", Message::RetryUi, true),
                        action("Revert", Message::CancelUiDraft, true)
                    ]
                    .spacing(7)
                    .wrap()
                ],
            ));
        }
        if self.writable == Some(false) {
            feedback = feedback.push(hint("Service preferences could not be read. Changes to recording settings are disabled."));
        }
        if self.section == Section::Audio
            && let Some(reason) = self.device_discovery_unavailable()
        {
            feedback = feedback.push(hint(reason));
        }
        // Keep the content at a stable tree index as progress, notices, or validation errors arrive during editing.
        // Do not surface raw service notices or shift the reader in response to background activity inside the reviewed diagnostics page.
        let mut body = if self.reviewed_log.is_some() {
            column![heading(title, 23)]
        } else {
            column![column![heading(title, 23), feedback].spacing(4)]
        }
        .spacing(12);
        body = body.push(match self.section {
            Section::General => self.general(),
            Section::Appearance => self.appearance_page(),
            Section::Hotkeys => self.hotkeys(),
            Section::Floating => self.floating(),
            Section::Reminders => self.reminders_view(),
            Section::Capture => self.capture(),
            Section::Models => self.models(),
            Section::Vocabulary => self.vocabulary(),
            Section::Audio => self.routes_view(),
            Section::Engine => self.engine(),
            Section::Advanced => self.advanced(),
            Section::Storage => self.storage(),
            Section::Updates => self.updates(),
            Section::About => self.about(),
        });
        let content = scrollable(body.padding(if compact { 10 } else { 20 }))
            .id("settings-content-scroll");
        // Navigation starts a new viewport. Background updates and explicit refreshes keep the same reader position.
        let content = keyed_column([((self.section, self.home_route_context(), self.reviewed_log.is_some()), content.into())])
            .width(Fill).height(Fill);
        let pane = container(content)
            .id(SETTINGS_CONTENT_SCOPE)
            .width(Fill)
            .height(Fill)
            .style(|theme| {
                paper(theme).background(pair(theme, color!(0xF1F5FB), color!(0x0E1727)))
            });
        if self.home_route_context() {
            pane.into()
        } else {
            row![nav, pane].height(Fill).into()
        }
    }

    fn updates(&self) -> Pane<'_> {
        crate::update_center_view::updates_section(self.update_view())
    }

    fn about(&self) -> Pane<'_> {
        let link = |label, link| action(label, Message::OpenAboutLink(link), true);
        column![
            card("Utterlane Desktop", column![
                hint(format!("Version {}", utterlane_desktop::PRODUCT_VERSION)),
                hint("Created by Stephen Karl Larroque and Utterlane contributors."),
                row![
                    link("GitHub repository", AboutLink::Repository),
                    link("Official website", AboutLink::Website),
                ].spacing(8).wrap(),
            ]),
            card("License", column![
                hint("The desktop application is distributed under GPL-3.0-only. Original source code outside the platform adapter is licensed under Apache-2.0."),
                link("Read the application license", AboutLink::License),
            ]),
            card("Technology", column![
                hint("Built with Rust and Iced. CrispASR runs speech recognition locally."),
                link("CrispASR speech engine", AboutLink::Engine),
            ]),
        ].spacing(12).into()
    }

    fn appearance_page(&self) -> Pane<'_> {
        let style = self.progress_bar_style();
        let selected_style = self.progress_bar_style_choice();
        column![
            card(
                "Appearance",
                column![
                    heading("Theme", 14),
                    named_keyboard_pick_list(
                        THEME_PICKER_ID,
                        [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark],
                        Some(self.ui_choice().appearance),
                        "",
                        Message::Theme
                    ),
                    hint("System follows your device’s light or dark appearance.")
                ]
            ),
            card(
                "Progress bars",
                column![
                    heading("Progress bar style", 14),
                    named_keyboard_pick_list(
                        PROGRESS_BAR_STYLE_PICKER_ID,
                        ProgressBarStyle::ALL,
                        Some(selected_style),
                        "",
                        Message::ProgressBarStyle
                    ),
                    hint("Barber pole uses animated stripes and a gradient fill. Simplified uses one plain solid fill and no moving stripes."),
                    hint(crate::progress::style_hint(style)),
                    hint("Applies to floating controls (including native HUDs), the workspace, imports, Statistics and model downloads. Changes apply immediately.")
                ]
            ),
        ]
        .spacing(12)
        .into()
    }

    fn general(&self) -> Pane<'_> {
        let startup = keyboard_toggle(
            self.system_startup.unwrap_or_default(),
            "Start at system startup",
            self.system_startup.is_some(),
            Message::StartAtSystemStartup,
        );
        column![
            card(
                "Startup",
                column![
                    startup,
                    hint(if self.system_startup.is_some() {
                        "At sign-in, the main window stays in the system tray. Floating controls follow your HUD launch preference."
                    } else {
                        "System startup registration is unavailable in this launch."
                    })
                ]
            ),
            card(
                "Voice input",
                column![
                    self.stream_typing_control(),
                    hint("Instead of auto-paste, type completed parts of shortcut Dictation and Agentic takes at the current cursor. Switching fields redirects later text. Discard cannot undo text already typed. The full result remains available if typing is blocked."),
                    self.auto_copy_control(),
                    self.auto_paste_control(),
                    hint("Auto-paste sends the final shortcut dictation to the field focused when transcription finishes."),
                    action("Keyboard shortcuts", Message::Navigate(Section::Hotkeys), true),
                    action("Microphone and audio routes", Message::Navigate(Section::Audio), true)
                ]
            ),
            card(
                "Live transcription",
                column![
                    heading("Window boundary join", 14),
                    self.live_join_mode_control(),
                    hint("Boundary-safe join requires neighboring live windows to agree on shared boundary words, so each word is committed once. Mobile-style fast join assigns each word by start timestamp as Utterlane Mobile does; it is faster but can duplicate or omit a boundary word on continuous speech."),
                    hint("Changes apply to new recordings. A recording in progress keeps the join mode chosen when it started.")
                ]
            ),
            card(
                "Background transcription",
                column![
                    heading("Parallel file jobs", 14),
                    self.background_jobs_control(),
                    hint("The default is one file at a time. Live speech takes priority; background files yield between recognition windows.")
                ]
            ),
            card(
                "Recording sounds",
                column![
                    self.cue_control(utterlane_controller::service::capture_preferences::CueKind::Started),
                    self.cue_control(utterlane_controller::service::capture_preferences::CueKind::Completed),
                    hint("Use short PCM WAV files under 0.2 seconds. Cues are skipped while recording computer playback.")
                ].spacing(10)
            ),
            card("Getting started", column![
                hint("Return to the setup guide for recording, model setup or file transcription."),
                action("Open getting started guide", Message::OpenGuide, true),
            ]),
        ]
        .spacing(12)
        .into()
    }

    fn floating(&self) -> Pane<'_> {
        let controls = column![
            keyboard_toggle(self.ui_choice().open_hud_at_launch, "Open HUD at app launch", true, Message::OpenHudAtLaunch),
            keyboard_toggle(self.collapse_hud(), "Collapse idle HUD to a green dot", true, Message::CollapseHud),
        ];
        card(
            "HUD appearance",
            controls
                .push(heading("HUD scale", 14))
                .push(keyboard_pick_list(
                    storage::SCALES.map(Percent),
                    Some(Percent(self.ui_choice().hud_percent)),
                    "",
                    |scale| Message::HudScale(scale.0)
                ))
                .push(hint(
                    "Adjust the size of the floating recording controls independently of the main window."
                )),
        )
    }

    fn hotkeys(&self) -> Pane<'_> {
        let status = if self.shortcut_status.is_empty() {
            "Registration status has not been reported for this session."
        } else {
            self.shortcut_status.as_str()
        };
        let mut controls = column![hint(status)];
        for shortcut in Shortcut::ALL {
            controls = controls
                .push(heading(shortcut.label(), 15))
                .push(text(self.bindings().get(shortcut).map_or_else(|| "Unassigned".into(), |chord| chord.to_string())).size(14))
                .push(
                    row![
                        action(
                            "Edit shortcut",
                            Message::EditHotkey(shortcut),
                            self.rebinding_available
                        ),
                        action(
                            "Restore default",
                            Message::DefaultHotkey(shortcut),
                            self.rebinding_available
                        )
                    ]
                    .spacing(7)
                    .wrap(),
                );
            if let Some(edit) = self.hotkey.filter(|edit| edit.shortcut == shortcut) {
                controls = controls
                    .push(hint(edit.chord.map_or_else(
                        || "Press a key combination on your keyboard. Escape cancels.".to_owned(),
                        |chord| format!("New binding: {chord} · Save to register this shortcut."),
                    )))
                    .push(
                        row![
                            action("Save shortcut", Message::SaveHotkey, edit.chord.is_some()),
                            action("Cancel", Message::CancelHotkey, true)
                        ]
                        .spacing(7),
                    );
            }
        }
        card("App shortcuts", controls
            .push(heading("Double-press to discard a recording", 15))
            .push(self.discard_key_control())
            .push(hint("Press once to show the warning, then press again within two seconds to stop and discard only the active recording."))
            .push(hint(if cfg!(windows) {
                "With global shortcuts enabled and the HUD open, this also works outside Utterlane."
            } else {
                "This shortcut works while Utterlane has keyboard focus."
            })))
    }

    fn model_confirmation(&self) -> Option<Pane<'_>> {
        if let Some(entry) = self.pending_download.as_ref()
            .and_then(|id| self.catalog.iter().find(|entry| &entry.id == id))
        {
            return Some(card(
                "Download model?",
                column![
                    heading(&entry.label, 15),
                    hint(format!(
                        "{} · Download and verify before selecting.",
                        entry.bytes.map_or_else(|| "Size not declared".to_owned(), model_size)
                    )),
                    text(&entry.source).size(12).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
                    row![
                        action("Download and select", Message::ConfirmModelDownload(entry.id.clone()), self.model_controls_enabled()),
                        action("Cancel", Message::CancelModelImport, true),
                    ].spacing(8).wrap(),
                ],
            ));
        }
        if let Some(model) = &self.pending_model {
            return Some(card(
                "Where should Utterlane keep this model?",
                column![
                    text(model.path.display().to_string()).size(14),
                    hint("Use in place saves no extra copy. If you move the file, select it again. Copy into Utterlane keeps a private copy and leaves the original untouched."),
                    row![
                        action("Use in place", Message::ModelStorage(crate::models::Storage::Reference), true),
                        action("Copy into Utterlane", Message::ModelStorage(crate::models::Storage::Copy), true),
                        action("Cancel", Message::CancelModelImport, true),
                    ].spacing(8).wrap(),
                ],
            ));
        }
        None
    }

    fn models(&self) -> Pane<'_> {
        let speech_path = self.model.as_deref().filter(|_| {
            !self
                .catalog
                .iter()
                .any(|entry| !entry.speaker() && self.catalog_selected(entry))
        });
        let current = match (self.writable, self.model.as_deref()) {
            (None, _) => Some("Waiting for model settings…"),
            (Some(false), _) => Some("Model selection could not be read."),
            (_, None) => Some("No speech model selected."),
            _ => None,
        };
        let controls = self.model_controls_enabled();
        let busy = self.model_selection_busy();
        let cards = self.model_cards();
        let mut speech = column![hint(
            "Choose the speech model for new recordings. One card lists every available quant."
        )];
        if let Some(current) = current {
            speech = speech.push(hint(current));
        }
        for card in cards
            .iter()
            .filter(|card| !card.speaker && !card.user_added)
        {
            speech = speech.push(self.card_view(card, controls, busy, None));
        }
        speech = speech.push(action(
            "Choose custom speech model…",
            Message::PickModel,
            controls,
        ));
        speech = if let Some(path) = speech_path {
            speech.push(local_model_path(path))
        } else {
            speech
        };

        let mut speaker = column![hint(
            "Optional. Adds speaker labels without changing your speech model."
        )];
        if let Some(path) = self.speaker.as_deref()
            && !self
                .catalog
                .iter()
                .any(|entry| entry.speaker() && self.catalog_selected(entry))
        {
            speaker = speaker.push(local_model_path(path));
        }
        for card in cards.iter().filter(|card| card.speaker && !card.user_added) {
            speaker = speaker.push(self.card_view(card, controls, busy, None));
        }
        speaker = speaker.push(action(
            "Choose local speaker model…",
            Message::PickSpeakerModel,
            controls,
        ));

        let added: Vec<_> = cards.iter().filter(|card| card.user_added).collect();
        let mut added_body = column![hint(
            "Models added from Hugging Face keep their complete offline catalog, including sizes, hashes and the selected quant."
        )];
        if let Some(repo_id) = self.pending_custom_removal.as_deref() {
            let name = added
                .iter()
                .find(|card| card.remove_repo.as_deref() == Some(repo_id))
                .map(|card| card.title.as_str())
                .unwrap_or(repo_id);
            added_body = added_body.push(card(
                "Remove this added model?",
                column![
                    hint(format!("{name} · Its downloaded weights and offline catalog will be removed. Native models are never touched. If it is currently selected, choose another model after removal.")),
                    row![
                        action("Remove model and files", Message::ConfirmRemoveCustom, true),
                        action("Cancel", Message::CancelRemoveCustom, true),
                    ]
                    .spacing(8)
                    .wrap(),
                ],
            ));
        }
        for card in added {
            added_body = added_body.push(self.card_view(card, controls, busy, None));
        }
        added_body = added_body.push(self.hf_add_form(controls));
        column![
            self.model_setup_status(),
            card("Speech models", speech),
            card("Multi-speaker diarization", speaker),
            card("Added from Hugging Face", added_body),
            card(
                "Speech recognition",
                column![
                    self.language_view(),
                    heading("Unload the model after it is idle for", 14),
                    self.model_idle_view(),
                    self.final_decode_view(),
                    hint("A full pass can revise live text. With this off, a single-source recording can reuse saved captions if every frame is accounted for. Missing coverage still triggers a full pass. A captions-only Lecture has no saved audio to decode."),
                    row![
                        action("Engine status", Message::Navigate(Section::Engine), true),
                        action(
                            "Edit vocabulary",
                            Message::Navigate(Section::Vocabulary),
                            true
                        )
                    ]
                    .spacing(8)
                    .wrap()
                ]
            )
        ]
        .spacing(12)
        .into()
    }

    fn card_view(
        &self,
        card: &crate::model_card::CardData,
        controls: bool,
        busy: bool,
        confirmation: Option<&crate::model_card::VariantData>,
    ) -> Pane<'static> {
        let key = card.key.clone();
        let remove = card.remove_repo.clone();
        let map = std::sync::Arc::new(
            move |message: crate::model_card::CardMessage| match message {
                crate::model_card::CardMessage::Choose(id) => Message::ChooseQuant {
                    family: key.clone(),
                    id,
                },
                crate::model_card::CardMessage::Activate(id) => Message::ActivateCatalogModel(id),
                crate::model_card::CardMessage::Confirm(id) => Message::ConfirmModelDownload(id),
                crate::model_card::CardMessage::Cancel => Message::CancelModelImport,
                crate::model_card::CardMessage::Remove => {
                    Message::RequestRemoveCustom(remove.clone().unwrap_or_default())
                }
            },
        );
        crate::model_card::card(card, controls, busy, confirmation, map)
    }

    fn hf_add_form(&self, enabled: bool) -> Pane<'_> {
        let mut content = column![
            hint(
                "Paste a public repository URL. Utterlane resolves it once through the official Hugging Face client, then keeps the complete catalog offline."
            ),
            field(
                "Repository URL",
                &self.hf_url,
                Message::AddHfUrl,
                enabled && !self.hf_busy,
                "https://huggingface.co/owner/repo",
            ),
            row![
                action(
                    if self.hf_busy {
                        "Resolving…"
                    } else {
                        "Resolve repository"
                    },
                    Message::ResolveHfRepo,
                    enabled && !self.hf_busy,
                ),
                action(
                    "Clear",
                    Message::CancelHf,
                    !self.hf_busy && (!self.hf_url.is_empty() || self.hf_preview.is_some())
                ),
            ]
            .spacing(8)
            .wrap(),
        ];
        if let Some(error) = &self.hf_error {
            content = content.push(hint(format!("Not added: {error}")));
        }
        if let Some(preview) = &self.hf_preview {
            let license = preview.license.as_deref().unwrap_or("License not stated");
            let mut body = column![
                heading(&preview.name, 15),
                hint(format!(
                    "{license} · revision {}",
                    &preview.revision[..preview.revision.len().min(12)]
                )),
                hint(
                    "Choose the quant to save with this offline card. The file is downloaded and verified only after you press Download and enable on the card."
                ),
            ];
            let quants: Vec<String> = preview
                .variants
                .iter()
                .map(|variant| variant.quant.clone())
                .collect();
            body = body.push(keyboard_pick_list(
                quants,
                Some(preview.selected.clone()),
                "",
                Message::HfQuant,
            ));
            for variant in &preview.variants {
                let size = variant
                    .bytes
                    .map_or_else(|| "size not declared".to_owned(), model_size);
                let hash = if variant.sha256.is_some() {
                    "SHA-256 declared"
                } else {
                    "SHA-256 missing"
                };
                body = body.push(text(format!("{} · {size} · {hash}", variant.quant)).size(12));
            }
            if !preview.warnings.is_empty() {
                body = body.push(hint(preview.warnings.join(" ")));
            }
            body = body.push(
                row![
                    action(
                        "Add model",
                        Message::ConfirmAddHf,
                        enabled && !preview.variants.is_empty()
                    ),
                    action("Cancel", Message::CancelHf, true),
                ]
                .spacing(8)
                .wrap(),
            );
            content = content.push(card("Preview", body));
        }
        card("Add model from Hugging Face", content)
    }

    fn model_controls_enabled(&self) -> bool {
        self.writable == Some(true) && !self.model_selection_busy()
    }

    fn model_setup_status(&self) -> Pane<'_> {
        let label = match self.model_stage {
            None => return space().height(0).into(),
            Some(TransferStage::Preparing) => "Preparing local model setup…",
            Some(TransferStage::Transferring) => {
                if let Some((bytes, total)) = self.model_bytes {
                    let mut status = column![hint(format!(
                        "Transferring model · {} of {}",
                        model_size(bytes),
                        model_size(total)
                    ))]
                    .spacing(4);
                    if total > 0 {
                        status = status.push(crate::progress::bar::<Message>(
                            self.progress_bar_style(),
                            Some(bytes as f64 / total as f64),
                            6.,
                            false,
                            bytes < total,
                        ));
                    }
                    return status.into();
                }
                "Transferring model…"
            }
            Some(TransferStage::Verifying) => "Verifying the model file…",
            Some(TransferStage::CheckingCompatibility) => "Checking the selection with the local CrispASR configuration…",
            Some(TransferStage::AwaitingDownload) => "No verified local copy. Download confirmation is required.",
            Some(TransferStage::Selected) => "Selection saved for future work.",
            Some(TransferStage::Canceled) => "Model setup canceled before transfer.",
            Some(TransferStage::Failed) => "Setup failed. The previous selection is unchanged.",
        };
        hint(label)
    }

    fn engine(&self) -> Pane<'_> {
        if let Some(content) = &self.reviewed_log {
            let editor = crate::workspace::diagnostic_log(
                content,
                Message::ReadDiagnostics,
                || Message::CopyDiagnosticSelection,
            );
            return card("Session debug log", column![
                hint("UTC timestamps · Oldest first · Latest 256 events. This view stays still as new events arrive. Refresh to review them."),
                editor,
                row![
                    action("Refresh log", Message::ReviewDiagnostics, true),
                    action("Copy report", Message::CopyDiagnostics, true),
                    action("Export report…", Message::ExportDiagnostics, true),
                    action("Back to engine", Message::LeaveDiagnostics, true),
                ].spacing(8).wrap(),
                hint(self.diagnostic_feedback.unwrap_or("Session only. Nothing is sent or saved automatically. Select text to copy individual lines."))
            ]);
        }
        let selection = match self.writable {
            None => "Waiting for service options…",
            Some(false) => "Service preferences are unreadable.",
            Some(true) if !self.job_store => "The transcription job store is unavailable.",
            Some(true) if self.engine.is_some() && !self.has_speech_engine() => {
                "The external executable is missing. Choose another executable or return to the bundled engine."
            }
            Some(true) if !self.has_speech_engine() => {
                "This build has no bundled CrispASR. Choose a trusted external executable to enable recognition."
            }
            Some(true) if self.model.is_none() => "Choose a speech model in Models.",
            Some(true) if self.speech_pair_checked => {
                "Compatibility checked for the saved engine and model. The decoder loads when needed."
            }
            Some(true) => "An engine and speech model are selected. The decoder loads when needed.",
        };
        let path = if let Some(path) = &self.engine {
            format!("External · {}", path.display())
        } else {
            match self.engine_summary.as_ref().map(EngineSummary::source) {
                Some(local_asr::engine::EngineSource::Managed { .. }) => {
                    let version = self
                        .engine_summary
                        .as_ref()
                        .and_then(EngineSummary::version)
                        .unwrap_or("Version unavailable");
                    match self
                        .engine_summary
                        .as_ref()
                        .and_then(|summary| summary.status.root.as_ref())
                    {
                        Some(root) => format!("Installed separately · {version} · {}", root.display()),
                        None => format!("Installed separately · {version}"),
                    }
                }
                Some(local_asr::engine::EngineSource::External) => self
                    .engine_summary
                    .as_ref()
                    .and_then(|summary| summary.status.executable.as_deref())
                    .map(|path| format!("External · {}", path.display()))
                    .unwrap_or_else(|| "External engine".into()),
                Some(local_asr::engine::EngineSource::Bundled) if self.bundled_engine => {
                    "Utterlane’s bundled CrispASR".into()
                }
                _ if self.bundled_engine => "Utterlane’s bundled CrispASR".into(),
                _ => "No engine available".into(),
            }
        };
        let managed_active = matches!(
            self.engine_summary.as_ref().map(EngineSummary::source),
            Some(local_asr::engine::EngineSource::Managed { .. })
        );
        let bundled_action_enabled = self.model_controls_enabled()
            && self.bundled_engine
            && (self.engine.is_some()
                || managed_active
                || self.managed_engine_present);
        card(
            "Local CrispASR engine",
            column![
                hint(selection),
                self.model_setup_status(),
                hint("The bundled resident decoder can reuse one loaded model for live speech. Parallel imports use separate workers."),
                heading("Executable", 14),
                text(path).size(14),
                row![
                    action("Choose external CrispASR…", Message::PickEngine, self.model_controls_enabled()),
                    action("Use Utterlane’s CrispASR", Message::UseBundledEngine,
                         bundled_action_enabled
                    ),
                ].spacing(8).wrap(),
                hint("Changing engines keeps the selected speech model. Only choose an executable you trust."),
                heading("CrispASR CPU threads per decoder", 14),
                self.speech_resource_control(true),
                heading("CrispASR processors per decode", 14),
                self.speech_resource_control(false),
                hint("Auto uses CrispASR’s defaults. More than one processor uses CrispASR’s CLI and may load additional model copies; this is separate from parallel file jobs."),
                heading("Active take decoder", 14),
                hint(match (self.capture_open, self.live_status.is_empty()) {
                    (false, _) => "No active take. A saved selection does not indicate a loaded decoder.",
                    (true, true) => "Waiting for the active take’s decoder status.",
                    (true, false) => &self.live_status,
                }),
                action(
                    "Open model selection",
                    Message::Navigate(Section::Models),
                    true
                ),
                action("View debug logs", Message::ReviewDiagnostics, true)
            ],
        )
    }

    fn capture(&self) -> Pane<'_> {
        let editable = self.editable_capture && self.writable == Some(true);
        let mut modes = column![heading("Current capture mode", 14)];
        if editable {
            modes = modes.push(keyboard_pick_list(
                MODES,
                MODES.iter().copied().find(|m| *m == self.mode),
                "",
                |value| Message::Mode(value.into()),
            ));
        } else {
            modes = modes.push(hint(if self.mode.is_empty() {
                "Waiting for recorder status…"
            } else {
                &self.mode
            }));
        }
        let description = match self.mode.as_str() {
            "Notes" => "Deliver the final transcript to a Markdown destination chosen below.",
            "Lecture" => {
                "Lecture uses the sources you select. When transcript and audio retention are both off in Storage & privacy, live captions stay in memory and disappear when you stop."
            }
            "Agentic" => "Uses plain dictation. No agent is contacted.",
            _ => "Review the audio sources for this mode in Audio routes.",
        };
        modes = modes.push(hint(description)).push(action(
            "Audio routes",
            Message::Navigate(Section::Audio),
            true,
        ));
        let destination = match self.notes.as_ref().map(|n| &n.destination) {
            Some(Destination::Notebook(p)) => format!("Append to notebook: {}", p.display()),
            Some(Destination::Folder(p)) => format!("One note per take in: {}", p.display()),
            None if self.writable != Some(true) => {
                "Notes destination has not been verified.".into()
            }
            None => {
                "No destination selected. Completed Notes transcripts can be exported from History."
                    .into()
            }
        };
        let can_format = editable && self.notes.is_some();
        column![
            card("Recording mode", modes),
            self.mode_options_view(),
            card("Notes · Markdown destination", column![
                hint(destination),
                row![action("Choose notebook…", Message::PickNotebook, editable), action("Choose folder…", Message::PickFolder, editable)].spacing(8).wrap(),
                hint("The destination and format are captured at Start. Changing them affects future Notes takes.")
            ]),
            card("Note format", column![
                field("Prefix", &self.prefix, Message::Prefix, can_format, "Example: {date} {time}"),
                field("Separator between entries", &self.separator, Message::Separator, can_format, r"Example: \n\n"),
                hint(r"Use {date} or {time} in the prefix. Use \n for a new line, \t for a tab, or \\ for a backslash."),
                action("Save note format", Message::SaveFormat, can_format)
            ])
        ].spacing(12).into()
    }

    fn vocabulary(&self) -> Pane<'_> {
        let writable = self.writable == Some(true);
        let pending = self.correction_pending.is_some();
        let has_draft = self.has_correction_draft();
        let mut rules = column![hint(
            "Use corrections for names or phrases in future transcriptions. Existing History entries are unchanged."
        )];
        if self.words.is_empty() && writable {
            rules = rules.push(hint("No saved corrections."));
        }
        for rule @ (heard, written) in &self.words {
            rules = rules.push(
                column![
                    text(format!("{heard} → {written}")).size(14).width(Fill)
                        .wrapping(text::Wrapping::WordOrGlyph),
                    row![
                        action("Edit", Message::EditCorrection(rule.clone()), writable && !pending && !has_draft),
                        action("Remove", Message::RemoveCorrection(heard.clone()), writable && !pending
                            && self.correction_original.as_ref() != Some(rule)),
                    ].spacing(8).wrap(),
                ].spacing(4),
            );
        }
        let correction_field = |label, id, value, message: fn(String) -> Message, placeholder| column![
            heading(label, 14),
            text_input(placeholder, value)
                .id(id)
                .size(14)
                .padding([8, 10])
                .on_input_maybe(writable.then_some(message))
                .on_submit_maybe((writable && !pending).then_some(Message::SaveCorrection)),
        ].spacing(5);
        let mut editor = column![
            correction_field("When a transcript says", CORRECTION_HEARD, &self.heard, Message::Heard, "Example: utter lane"),
            correction_field("Write it as", CORRECTION_WRITTEN, &self.written, Message::Written, "Example: Utterlane"),
            row![
                // Keep the focused Save control mounted and operable for traversal. The state machine ignores duplicate submits while a save is pending.
                action(if pending { "Saving…" } else { "Save correction" }, Message::SaveCorrection, writable),
                action("Clear draft", Message::CancelCorrection, has_draft && !pending),
            ].spacing(8).wrap(),
        ];
        if let Some(error) = &self.correction_error {
            editor = editor.push(hint(error.as_str()));
        }
        column![
            card("Personal corrections", rules),
            card(
                if self.correction_original.is_some() { "Edit correction" } else { "Add correction" },
                editor,
            ),
            card(
                "Try a sample phrase",
                column![
                    field(
                        "Before correction",
                        &self.sample,
                        Message::Sample,
                        true,
                        "Type a phrase to preview"
                    ),
                    heading("After correction", 14),
                    text(&self.corrected).size(14)
                ]
            )
        ]
        .spacing(12)
        .into()
    }

    fn storage(&self) -> Pane<'_> {
        let editor = &self.retention;
        let Some(saved) = editor.confirmed else {
            return card(
                "History retention",
                column![hint(if self.writable == Some(false) {
                    "The retention settings could not be verified."
                } else {
                    "Waiting for the current retention policy…"
                })],
            );
        };
        let writable = self.writable == Some(true);
        let summarize = |window: Option<RetentionWindow>| {
            window.map_or_else(|| "Off".into(), |w| WindowChoice(w).to_string())
        };
        let effective_audio_format = if saved.audio_format == AudioFormat::M4aAacLc
            && !editor.can_compress
        {
            AudioFormat::Wav
        } else {
            saved.audio_format
        };
        let audio_description = saved.audio.map_or_else(
            || "Off".into(),
            |window| {
                format!(
                    "{} · {}",
                    WindowChoice(window),
                    effective_audio_format.extension().to_ascii_uppercase()
                )
            },
        );
        let compress_shown = editor.effective_compress();
        let edit_compression = editor.compression_editable(writable);
        column![
            card("History retention", column![
                hint(format!("Saved policy · Text: {} · Audio: {audio_description}", summarize(saved.text))),
                history_asset("Keep transcripts in History", editor.text, editor.text_window, writable, RetentionMessage::Text, RetentionMessage::TextWindow),
                history_asset("Keep audio from live recordings", editor.audio, editor.audio_window, writable, RetentionMessage::Audio, RetentionMessage::AudioWindow),
                keyboard_toggle(
                    compress_shown, "Compress retained live audio (M4A / AAC-LC)", edit_compression,
                    |on| Message::Retention(RetentionMessage::Compress(on)),
                ),
                hint(if editor.can_compress {
                    "New recordings only. The audio retention window starts at Stop. Capture uses lossless WAV, which History keeps if compression fails."
                } else if editor.compress {
                    "M4A unavailable in this installation. New recordings use WAV; your stored compression choice is kept."
                } else {
                    "M4A unavailable in this installation. New recordings use WAV."
                }),
                hint("Imported files stay in their original location. Only their transcripts can be added to History."),
                hint("Text and audio expire independently. Saving these choices does not delete existing History entries.")
            ]),
            row![
                action("Save retention settings", Message::Retention(RetentionMessage::Save), writable && editor.dirty),
                action("Revert to saved", Message::Retention(RetentionMessage::Revert), editor.dirty)
            ].spacing(8).wrap(),
            card("Offline processing", column![
                hint("Recognition uses a selected local executable and model. Notes go to an external Markdown file only when you choose a destination. A model download requires a separate explicit action.")
            ])
        ].spacing(12).into()
    }
}

pub(crate) fn catalog_control_id(id: &str) -> iced::widget::Id {
    format!("settings-catalog-{id}").into()
}

// Reuse the approved workspace artwork and cache the handles. The narrow navigation keeps the labels and omits the decorative icons.
fn glyph(section: Section) -> iced::widget::Svg<'static> {
    macro_rules! source {
        ($name:literal) => {
            &include_bytes!(concat!("../workspace/assets/", $name, ".svg"))[..]
        };
    }
    macro_rules! paths {
        ($paths:literal) => {
            concat!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round">"#, $paths, "</svg>").as_bytes()
        };
    }
    static HANDLES: std::sync::LazyLock<[svg::Handle; SECTIONS.len()]> = std::sync::LazyLock::new(|| {
        SECTIONS.map(|(section, _)| svg::Handle::from_memory(match section {
            Section::General => source!("settings"),
            Section::Appearance => paths!(r#"<circle cx="12" cy="12" r="8"/><path d="M12 4a8 8 0 0 1 0 16m0-16v16"/>"#),
            Section::Hotkeys => paths!(r#"<rect x="2" y="6" width="20" height="13" rx="2"/><path d="M5 10h1m3 0h1m3 0h1m3 0h1M6 14h1m3 0h7"/>"#),
            Section::Floating => source!("overlay"),
            Section::Reminders => paths!(r#"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>"#),
            Section::Capture => source!("audio"),
            Section::Models => source!("layers"),
            Section::Vocabulary => source!("book"),
            Section::Audio => paths!(r#"<path d="M4 14v-3a8 8 0 0 1 16 0v3"/><rect x="3" y="12" width="4" height="8" rx="2"/><rect x="17" y="12" width="4" height="8" rx="2"/>"#),
            Section::Engine => source!("monitor"),
            Section::Advanced => paths!(r#"<path d="M4 6h16M4 12h16M4 18h16"/><circle cx="8" cy="6" r="2" fill="white"/><circle cx="16" cy="12" r="2" fill="white"/><circle cx="10" cy="18" r="2" fill="white"/>"#),
            Section::Storage => source!("shield"),
            Section::Updates => paths!(r#"<path d="M20 12a8 8 0 1 1-2.34-5.66"/><path d="M20 4v4h-4"/>"#),
            Section::About => paths!(r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-8h.01"/>"#),
        }))
    });
    svg(HANDLES[section as usize].clone())
        .width(17)
        .height(17)
        .style(|theme: &Theme, _| svg::Style {
            color: Some(pair(theme, color!(0x155ECC), color!(0xA4C7FF))),
        })
}
