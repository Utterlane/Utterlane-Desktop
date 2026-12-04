use super::artwork::{Glyph, illustration};
use super::controls::{activate, body, command, heading, line, panel};
use super::style::{Colors, Look, semibold, surface};
use super::{Action, Page, ViewState};
use iced::widget::{Column, button, column, container, row, text};
use iced::{Center, Element, Fill};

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
}

impl Guide {
    pub fn step(&self) -> usize {
        self.step
    }

    pub fn go_to(&mut self, step: usize) {
        if step != self.step && step < STEPS.len() {
            self.back.push(self.step);
            self.step = step;
        }
    }

    pub fn back(&mut self) {
        if let Some(previous) = self.back.pop() {
            self.step = previous;
        }
    }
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

fn step_body(s: &ViewState, c: Colors) -> Column<'_, Action> {
    let detail = |label| body(label, c.muted);
    let settings =
        |label, glyph, section| command(label, glyph, Some(Action::SettingsSection(section, label)), c);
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
        2 => column![
            detail(
                "CrispASR uses a local speech model to turn audio into words. Select the model and check language options in Models."
            ),
            settings("Model and language settings", Glyph::Layers, "Models"),
        ],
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
            command(
                "Open imports",
                Glyph::Folder,
                Some(Action::Navigate(Page::Imports)),
                c
            ),
        ],
        5 => column![
            illustrated(
                Glyph::Meeting,
                "Meeting speaker labels",
                "Labels distinguish voices; they do not identify people. Plain transcription does not need a speaker model.",
                c
            ),
            settings("View model settings", Glyph::Layers, "Models"),
        ],
        6 => column![
            detail(
                "Open Home, choose Dictation and start recording when you are ready. Stop the take to finish. You can skip recording and try a file instead."
            ),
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
                "Choose a local audio file.",
                "Import a recording without configuring a microphone. Completed retained results are available in History.",
                c
            ),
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
                detail("Revisit this guide from the sidebar at any time."),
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

pub(super) fn page(s: &ViewState, c: Colors) -> Element<'_, Action> {
    let step = s.guide.step;
    let (phase, title, next) = STEPS[step];
    let badge = container(
        text(format!("{phase} · {}/{}", step + 1, STEPS.len()))
            .size(12)
            .font(semibold()),
    )
    .padding([3, 8])
    .style(surface(c.tint, c.on_tint, c.tint, 6., 0.));
    let header = row![heading(title, 18, c.ink).width(Fill), badge]
        .align_y(Center)
        .spacing(10);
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
        column![header, step_body(s, c), buttons.wrap()].spacing(16),
        s.layout().panel_padding,
        c,
    )
}
