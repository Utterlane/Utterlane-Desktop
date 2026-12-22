use super::artwork::{Glyph, illustration};
use super::controls::{activate, body, command, heading, line, panel};
use super::style::{Colors, Look, semibold, surface};
use super::{Action, Page, ViewState};
use crate::model_card::{CardData, CardMessage, VariantData};
use crate::preferences::{Message as PreferenceMessage, Preferences};
use iced::widget::{Column, button, column, container, row, text};
use iced::{Center, Element, Fill};

pub(crate) const GUIDE_HEADING_ID: &str = "guide-step-heading";

const STEPS: [(&str, &str, &str); 9] = [
    ("Discover", "Less typing. More freedom.", "Let’s begin"),
    ("Discover", "Your voice has a head start.", "Make it yours"),
    ("Make it yours", "Choose a local speech model", "Continue"),
    ("Make it yours", "Choose how you start speaking", "Continue"),
    ("Make it yours", "One file or a whole folder?", "Continue"),
    ("Make it yours", "Tell voices apart.", "Try it out"),
    ("Try it out", "Something to say?", "Continue to files"),
    ("Try it out", "Voice note in. Words out.", "Review setup"),
    (
        "Try it out",
        "Your setup at a glance",
        "Start using Utterlane",
    ),
];

#[derive(Debug, Default, Clone)]
pub struct Guide {
    step: usize,
    back: Vec<usize>,
    voice: VoiceExample,
    file_open: bool,
    speaker_labels: bool,
    folder_preview: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum VoiceExample {
    #[default]
    Idle,
    Running,
    Complete,
}

#[derive(Debug, Clone, Copy)]
pub enum PracticeAction {
    Voice,
    File,
    SpeakerLabels,
    FolderPreview,
}

impl Guide {
    pub fn step(&self) -> usize {
        self.step
    }

    pub fn go_to(&mut self, step: usize) {
        if step != self.step && step < STEPS.len() {
            self.leave_step();
            self.back.push(self.step);
            self.step = step;
        }
    }

    pub fn back(&mut self) {
        if let Some(previous) = self.back.pop() {
            self.leave_step();
            self.step = previous;
        }
    }

    pub(super) fn leave_step(&mut self) {
        if self.voice == VoiceExample::Running {
            self.voice = VoiceExample::Idle;
        }
    }

    pub(crate) fn practice(&mut self, action: PracticeAction) {
        match (self.step, action) {
            (4, PracticeAction::FolderPreview) => self.folder_preview = !self.folder_preview,
            (5, PracticeAction::SpeakerLabels) => self.speaker_labels = !self.speaker_labels,
            (6, PracticeAction::Voice) => {
                self.voice = if self.voice == VoiceExample::Running { VoiceExample::Complete } else { VoiceExample::Running };
            }
            (7, PracticeAction::File) => self.file_open = !self.file_open,
            _ => {}
        }
    }
}

#[cfg(test)]
#[test]
fn leaving_a_running_guide_example_does_not_complete_it() {
    let mut guide = Guide::default();
    guide.go_to(6);
    guide.practice(PracticeAction::Voice);
    assert_eq!(guide.voice, VoiceExample::Running);
    guide.go_to(7);
    guide.practice(PracticeAction::Voice);
    guide.back();
    assert_eq!(guide.voice, VoiceExample::Idle);
    guide.practice(PracticeAction::Voice);
    guide.practice(PracticeAction::Voice);
    assert_eq!(guide.voice, VoiceExample::Complete);
}

fn illustrated<'a>(
    glyph: Glyph,
    title: &'static str,
    description: &'static str,
    c: Colors,
) -> Element<'a, Action> {
    row![
        illustration(glyph, c.dark),
        column![heading(title, 16, c.ink), body(description, c.muted)]
            .width(Fill)
            .spacing(5)
    ]
    .align_y(Center)
    .spacing(16)
    .into()
}

fn model_card(card: &CardData, prefs: &Preferences) -> Element<'static, Action> {
    let key = card.key.clone();
    let confirmation: Option<&VariantData> = prefs
        .pending_download()
        .and_then(|id| card.variants.iter().find(|variant| variant.id == id));
    let map = std::sync::Arc::new(move |message: CardMessage| {
        Action::RecordingPreference(match message {
            CardMessage::Choose(id) => PreferenceMessage::ChooseQuant { family: key.clone(), id },
            CardMessage::Activate(id) => PreferenceMessage::ActivateCatalogModel(id),
            CardMessage::Confirm(id) => PreferenceMessage::ConfirmModelDownload(id),
            CardMessage::Cancel => PreferenceMessage::CancelModelImport,
            CardMessage::Remove => PreferenceMessage::CancelModelImport,
        })
    });
    crate::model_card::card(card, true, prefs.model_selection_busy(), confirmation, map)
}

fn step_body<'a>(s: &'a ViewState, prefs: Option<&'a Preferences>, c: Colors) -> Column<'a, Action> {
    let detail = |label| body(label, c.muted);
    let settings =
        |label, glyph, section| command(label, glyph, Some(Action::SettingsSection(section, label)), c);
    let example = |label, glyph, action| command(label, glyph, Some(Action::GuidePractice(action)), c);
    let content = match s.guide.step {
        0 => column![
            illustrated(
                Glyph::Mic,
                "Turn a spoken thought into a message or a note.",
                "Start from Home or use floating controls where you work.",
                c
            ),
            detail(
                "Speech recognition runs on this device after model setup. No account or subscription is needed."
            ),
        ],
        1 => column![
            illustrated(
                Glyph::Mic,
                "Say it instead of typing.",
                "Use Dictation when you want to write with your voice.",
                c
            ),
            illustrated(
                Glyph::Note,
                "Read a voice note.",
                "Import a recording and read the words when you cannot listen.",
                c
            ),
            illustrated(
                Glyph::Meeting,
                "Follow the conversation.",
                "Capture a meeting; speaker labels depend on the configured capabilities.",
                c
            ),
        ],
        2 => {
            let mut body = column![
                detail(
                    "CrispASR uses a local speech model to turn audio into words. Every published quant is listed in one card; choose one and Utterlane downloads, verifies and enables it."
                ),
                settings("More model and language settings", Glyph::Layers, "Models"),
            ];
            if let Some(prefs) = prefs {
                let cards = prefs.model_cards();
                let speech: Vec<_> = cards
                    .iter()
                    .filter(|card| !card.speaker && !card.user_added)
                    .collect();
                if let Some(card) = speech
                    .iter()
                    .find(|card| card.enabled.is_some())
                    .or_else(|| speech.first())
                {
                    body = body.push(model_card(card, prefs));
                    if let Some((bytes, total)) = prefs.transfer_progress() {
                        body = body.push(crate::progress::bar::<Action>(
                            prefs.progress_bar_style(),
                            Some(bytes as f64 / total as f64),
                            6.,
                            false,
                            bytes < total,
                        ));
                    }
                }
                body = body.push(detail(
                    "All speech model families, every quant and the recognition language are available in Models.",
                ));
            }
            body
        }
        3 => column![
            detail(
                "Start a recording from Home or open the floating controls. File transcription needs neither a microphone nor a recording shortcut."
            ),
            settings("Configure audio routes", Glyph::Mic, "Audio routes"),
            settings("Recording shortcuts", Glyph::Book, "Hotkeys"),
        ],
        4 => column![
            illustrated(
                Glyph::Note,
                "Transcribe existing audio.",
                "Add a recording or select a folder from Imports. You can return to the workspace while the queue runs.",
                c
            ),
            example(
                if s.guide.folder_preview { "Hide folder example" } else { "Show folder example" },
                Glyph::Folder, PracticeAction::FolderPreview,
            ),
            detail(if s.guide.folder_preview {
                "Example: a recording arrives in Voice notes and appears in the queue. No folder is watched."
            } else {
                "Use Imports to select individual recordings or a folder."
            }),
            command("Open imports", Glyph::Folder, Some(Action::Navigate(Page::Imports)), c),
        ],
        5 => {
            let mut body = column![
                illustrated(
                    Glyph::Meeting,
                    "Meeting speaker labels",
                    "Labels distinguish voices; they do not identify people. Plain transcription does not need a speaker model.",
                    c
                ),
                example(
                    if s.guide.speaker_labels { "Hide example speaker labels" } else { "Show example speaker labels" },
                    Glyph::Meeting, PracticeAction::SpeakerLabels,
                ),
                detail(if s.guide.speaker_labels {
                    "Speaker 1: Shall we meet tomorrow?\nSpeaker 2: Yes, that works for me."
                } else {
                    "Shall we meet tomorrow?\nYes, that works for me."
                }),
                settings("More speaker-model settings", Glyph::Layers, "Models"),
            ];
            if let Some(prefs) = prefs {
                let cards = prefs.model_cards();
                if let Some(card) = cards
                    .iter()
                    .find(|card| card.speaker && !card.user_added)
                {
                    body = body.push(model_card(card, prefs));
                    if let Some((bytes, total)) = prefs.transfer_progress() {
                        body = body.push(crate::progress::bar::<Action>(
                            prefs.progress_bar_style(),
                            Some(bytes as f64 / total as f64),
                            6.,
                            false,
                            bytes < total,
                        ));
                    }
                }
            }
            body
        }
        6 => column![
            detail("Try a prepared sentence. The microphone stays closed and no History entry is created."),
            example(
                if s.guide.voice == VoiceExample::Running { "Stop sample" } else { "Start sample" },
                Glyph::Mic, PracticeAction::Voice,
            ),
            detail(match s.guide.voice {
                VoiceExample::Idle => "Sample ready.",
                VoiceExample::Running => "Sample take in progress.",
                VoiceExample::Complete => "Prepared transcript: Meet you at the usual place.",
            }),
            command(
                "Go to Home",
                Glyph::Home,
                Some(Action::Navigate(Page::Home)),
                c
            ),
        ],
        7 => column![
            illustrated(
                Glyph::Note,
                "Station message.wav",
                "Example recording. No file is read or transcribed.",
                c
            ),
            example(
                if s.guide.file_open { "Close sample recording" } else { "Open sample recording" },
                Glyph::Folder, PracticeAction::File,
            ),
            detail(if s.guide.file_open {
                "Illustrative transcript: The train arrives at six. I will call when I am nearby."
            } else {
                "Import a real recording without setting up a microphone. Retained results appear in History."
            }),
            command(
                "Choose audio files…",
                Glyph::Upload,
                Some(Action::ImportFiles),
                c
            ),
            command(
                "View import queue",
                Glyph::Folder,
                Some(Action::Navigate(Page::Imports)),
                c
            ),
        ],
        _ => {
            let summary = |label: &'static str, value: &str| {
                column![
                    text(label).size(11).color(c.muted),
                    heading(
                        if value.is_empty() {
                            "Not reported".into()
                        } else {
                            value.to_owned()
                        },
                        14,
                        c.ink
                    )
                ]
                .spacing(3)
            };
            column![
                detail("Revisit this guide from Settings → General or the sidebar at any time."),
                line(c),
                summary("Speech model", &s.model_name),
                line(c),
                summary("Capture mode", &s.mode),
                line(c),
                summary("Audio routes", &s.route_name),
                line(c),
                summary("Recording shortcut", &s.shortcut),
            ]
        }
    };
    content.width(Fill).spacing(14)
}

pub(super) fn page<'a>(
    s: &'a ViewState,
    prefs: Option<&'a Preferences>,
    c: Colors,
) -> Element<'a, Action> {
    let step = s.guide.step;
    let (phase, title, next) = STEPS[step];
    let next = match step {
        6 if s.guide.voice != VoiceExample::Complete => "Skip voice example",
        7 if !s.guide.file_open => "Skip file example",
        _ => next,
    };
    let badge = container(
        text(format!("{phase} · {}/{}", step + 1, STEPS.len()))
            .size(12)
            .font(semibold()),
    )
    .padding([3, 8])
    .style(surface(c.tint, c.on_tint, c.tint, 6., 0.));
    let title = super::controls::focus_anchor(GUIDE_HEADING_ID, heading(title, 18, c.ink).width(Fill).into());
    let header: Element<_> = if s.width - s.layout().sidebar < 580. {
        column![title, badge].spacing(8).into()
    } else {
        row![title, badge].align_y(Center).spacing(10).into()
    };
    let finish = step + 1 == STEPS.len();
    let primary = activate(
        button(text(next).size(13).font(semibold()))
            .padding([9, 13])
            .style(Look::Primary.style()),
        Some(if finish {
            Action::GuideComplete
        } else {
            Action::GuideTo(step + 1)
        }),
        c.blue,
    );
    let mut buttons = row![primary].align_y(Center).spacing(8);
    if matches!(step, 0 | 3) {
        buttons = buttons.push(command(
            "Try a file only",
            Glyph::Folder,
            Some(Action::GuideTo(7)),
            c,
        ));
    }
    if !s.guide.back.is_empty() {
        buttons = buttons.push(activate(
            button(text("Back").size(13).font(semibold()))
                .padding([9, 13])
                .style(Look::Command.style()),
            Some(Action::GuideBack),
            c.blue,
        ));
    }
    if !finish {
        buttons = buttons.push(activate(
            button(text("Leave guide").size(13).font(semibold()))
                .padding([9, 13])
                .style(Look::Command.style()),
            Some(Action::Navigate(Page::Home)),
            c.blue,
        ));
    }
    panel(
        column![header, step_body(s, prefs, c), buttons.wrap()].spacing(16),
        s.layout().panel_padding,
        c,
    )
}
