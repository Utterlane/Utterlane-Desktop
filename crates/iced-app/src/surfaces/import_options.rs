//! Native import options window. The option column is intentionally extensible so later import choices can be added without turning this into a message box.
use crate::app::Message;
use crate::workspace::{Look, animated_switch, named_action_button, named_keyboard_choice, standard_button_widget};
use iced::widget::{column, container, row, scrollable, space, text};
use iced::{Border, Center, Element, Fill, Font, Theme, color, font, window};
use std::path::PathBuf;

pub(crate) const IMPORT_OPTIONS_SCOPE: &str = "import-options-scope";
pub(crate) const IMPORT_OPTIONS_SPEAKERS: &str = "import-options-speakers";
pub(crate) const IMPORT_OPTIONS_CANCEL: &str = "import-options-cancel";
const IMPORT_OPTIONS_CONFIRM: &str = "import-options-confirm";

fn strong<'a>(value: impl Into<String>, size: f32) -> iced::widget::Text<'a> {
    text(value.into()).size(size).font(Font {
        weight: font::Weight::Semibold,
        ..Font::DEFAULT
    })
}

fn muted<'a>(value: impl Into<String>, size: f32) -> iced::widget::Text<'a> {
    text(value.into()).size(size).style(|theme: &Theme| iced::widget::text::Style {
        color: Some(if theme.extended_palette().is_dark { color!(0xadbad0) } else { color!(0x617088) }),
    })
}

fn card<'a>(body: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(body)
        .width(Fill)
        .padding(16)
        .style(|theme: &Theme| {
            let paper = theme.extended_palette().secondary.base;
            let line = if theme.extended_palette().is_dark { color!(0x29374d) } else { color!(0xe5eaf3) };
            container::Style {
                background: Some(paper.color.into()),
                text_color: Some(paper.text),
                border: Border::default().color(line).width(1).rounded(14),
                ..Default::default()
            }
        })
        .into()
}

fn selection_summary(paths: &[PathBuf]) -> (String, String) {
    match paths {
        [] => ("No files selected".into(), String::new()),
        [path] if path.is_dir() => (
            "Folder selected".into(),
            format!("{}. All supported recordings found in this folder use this choice.", path.file_name().map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy()).as_ref()),
        ),
        [path] => (
            "1 recording selected".into(),
            path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned()),
        ),
        many => {
            let shown = many.iter().take(4).map(|path| {
                path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |name| name.to_string_lossy().into_owned())
            }).collect::<Vec<_>>().join(", ");
            let more = many.len().saturating_sub(4);
            (
                format!("{} recordings selected", many.len()),
                if more == 0 {
                    format!("{shown}. The same choice applies to every selected file.")
                } else {
                    format!("{shown}, and {more} more. The same choice applies to every selected file.")
                },
            )
        }
    }
}

/// A real window rather than a confirmation box; its options column is the extension point for future import settings.
pub fn import_options<'a>(
    paths: &'a [PathBuf],
    speakers: bool,
    model_available: bool,
    id: window::Id,
) -> Element<'a, Message> {
    let toggle = animated_switch(
        speakers,
        model_available,
        Message::ImportOptionsSpeakers(!speakers),
    );
    let label = column![
        strong("Transcribe with multi-speaker labeling", 15.),
        muted(
            if speakers {
                "On · Meeting speaker labels are requested for this import."
            } else {
                "Off · Plain transcription only."
            },
            13.,
        ),
        muted(
            if model_available {
                "Uses the selected speaker model across the whole file. If labeling fails, the plain transcript stays available."
            } else {
                "No speaker model is selected. Choose one in Settings → Models to enable speaker labels."
            },
            12.,
        ),
    ]
    .width(Fill)
    .spacing(4);
    let speaker_choice = row![label, toggle].spacing(16).align_y(Center);
    let speaker_choice = named_keyboard_choice(
        IMPORT_OPTIONS_SPEAKERS,
        speaker_choice.into(),
        model_available.then(|| Message::ImportOptionsSpeakers(!speakers)),
    );
    // Future import options append to this column; each entry is one labelled control row.
    let options = column![speaker_choice].spacing(14).width(Fill);
    let (count, names) = selection_summary(paths);
    let cancel = named_action_button(
        IMPORT_OPTIONS_CANCEL,
        standard_button_widget("Cancel", Look::Command, false),
        Some(Message::ImportOptionsCancel(id)),
    );
    let confirm = named_action_button(
        IMPORT_OPTIONS_CONFIRM,
        standard_button_widget("Import", Look::Primary, false),
        Some(Message::ImportOptionsConfirm(id)),
    );
    let body = column![
        strong("Import options", 24.),
        muted("Choose how to transcribe the selected audio. Your original files stay in place.", 14.),
        card(column![
            muted("TRANSCRIPTION", 10.),
            options,
        ].spacing(12)),
        card(column![
            strong(count, 14.),
            muted(names, 12.).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
        ].spacing(4)),
        space(),
        row![cancel, confirm].spacing(8).align_y(Center).wrap(),
    ]
    .spacing(14)
    .height(Fill)
    .width(Fill);
    container(scrollable(body).height(Fill))
        .id(IMPORT_OPTIONS_SCOPE)
        .padding(22)
        .width(Fill)
        .height(Fill)
        .into()
}
