use crate::{app::{App, Message, Recovery, Search}, workspace::{Action, Look, action_button, named_action_button, recovery_transcript, standard_button, standard_button_widget}};
use iced::{Element, Fill, widget::{column, container, row, text}};
use std::borrow::Cow;
use utterlane_controller::service::{HistoryFilter, RecordingSetup};

mod library;
mod dialog_events;
pub(crate) use dialog_events::ordered_dialog;
pub use library::{advance_recents, delete_confirmation, detail, imports, note_detail, reveal_recent, search, session_results};
pub(crate) use library::{DELETE_INVOKER, DELETE_KEEP, DELETE_SCOPE, HISTORY_RESULTS, IMPORT_JOBS, RECENTS_PANE};

#[cfg(test)]
mod keyboard_tests;
#[cfg(test)]
pub(crate) use keyboard_tests::{check_selectable_text, surface_words};

pub(crate) const RECOVERY_KEEP_ID: &str = "recovery-keep-take";
pub(crate) const RECOVERY_SETTINGS_ID: &str = "recovery-settings";

fn command<'a>(label: impl Into<Cow<'a, str>>, action: impl Into<Option<Message>>) -> Element<'a, Message> {
    standard_button(label, action.into(), Look::Command, false)
}

pub(crate) fn recording_setup_action(setup: RecordingSetup) -> (&'static str, crate::preferences::Section) {
    use crate::preferences::Section;
    match setup {
        RecordingSetup::AudioRoutes => ("Open Audio routes", Section::Audio),
        RecordingSetup::StorageUnavailable => ("Open Storage", Section::Storage),
        RecordingSetup::EngineUnavailable => ("Open Engine", Section::Engine),
        RecordingSetup::ChooseModel | RecordingSetup::ModelUnavailable => ("Open Models", Section::Models),
    }
}

pub fn main_body<'a>(app: &'a App, body: Element<'a,Message>) -> Element<'a,Message> {
    let mut top = column![].spacing(6);
    if !app.platform_notice.is_empty() {
        top = top.push(text(&app.platform_notice).size(12));
    }
    if !app.shortcut_notice.is_empty() {
        top = top.push(text(&app.shortcut_notice).size(12));
    }
    for (earlier,later) in &app.overlaps {
        top=top.push(overlap_choice(earlier,later));
    }
    if let Some(hour)=app.reminder {
        top=top.push(row![text(format!("Recording reminder · {hour} h elapsed")).width(Fill),
            command("Stop", Message::StopReminder),command("Dismiss", Message::DismissReminder)].spacing(6));
    } else if let Some(test) = app.test_reminder_banner() {
        top = top.push(row![text(test).width(Fill), command("Dismiss test", Message::Preferences(
            crate::preferences::Message::Reminder(crate::preferences::ReminderAction::DismissTest)
        ))].spacing(6));
    }
    if app.workspace.active && !app.caption_status.is_empty() && app.workspace.home_status != app.caption_status {
        top = top.push(text(&app.caption_status).size(13));
    }
    if app.workspace.active && let Some(speaker) = &app.speaker_caption {
        top = top.push(text(speaker).size(13));
    }
    if let Some(warning)=&app.warning {top=top.push(text(warning).size(13));}
    let r = &app.recovery;
    if !r.id.is_empty() {
        top = top.push(recovery_panel(r));
    }
    if r.deferred > 0 {
        top = top.push(command(format!("Review saved recordings ({})",r.deferred), Message::RecoveryReview));
    }
    let finishing = app.finishing_count();
    if finishing > 0 {
        let summary = if finishing == 1 { "1 recording is finishing".into() } else { format!("{finishing} recordings are finishing") };
        let mut status = row![text(summary).size(13)].spacing(8).align_y(iced::Center);
        if app.workspace.page != crate::workspace::Page::History || app.detail.is_some() || app.viewing_session {
            status = status.push(command("View History", Message::ShowHistory(HistoryFilter::All)));
        }
        top = top.push(status.wrap());
    }
    if (!app.session_results.is_empty() || !app.notes_results.is_empty()) && !app.viewing_session && app.detail.is_none() {
        let other = app.session_results.iter().filter(|(id, _)| !id.starts_with("take-notes-")).count();
        top = top.push(command(format!("Session results ({})", other + app.notes_results.len()), Message::SessionResults(true)));
    }
    // Keep the page's widget state when a transient banner appears or disappears before it.
    iced::widget::keyed_column([(0, top.into()), (1, body)]).spacing(6).into()
}

fn recovery_panel(r: &Recovery) -> Element<'_, Message> {
    let mut panel = column![text(&r.title).size(18),text(&r.info).size(14)].spacing(6);
    let copy = || command("Copy committed text", Message::CopyText(r.text.clone()));
    let confirming = r.confirming.as_ref() == Some(&r.id);
    let actionable = r.actionable(&r.id);
    if r.busy {
        panel = panel.push(text("Recovery work in progress…").size(14));
    }
    if let Some(outcome) = &r.export_outcome {
        panel = panel.push(text(match outcome {
            Ok(message) => message.clone(),
            Err(message) => format!("{message}. The take is still available; choose a different destination or retry."),
        }).size(14));
    }
    if !r.text.is_empty() {
        panel = panel.push(recovery_transcript(&r.text));
        if !confirming { panel = panel.push(copy()); }
    } else {
        panel = panel.push(text("No committed text available.").size(14));
    }
    if confirming {
        panel = panel.push(text(&r.loss)).push(row![
            named_action_button(RECOVERY_KEEP_ID, standard_button_widget("Keep take", Look::Primary, false), Some(Message::RecoveryKeep)),
            standard_button("Discard this take", actionable.then(|| Message::RecoveryDiscard(r.id.clone())), Look::Danger, false)
        ].spacing(8).wrap());
        if !r.text.is_empty() { panel = panel.push(copy()); }
    } else {
        let mut actions = row![].spacing(6);
        if r.can_transcribe || r.speech_setup.is_some() {
            actions = actions.push(command(
                if r.session_retry { "Transcribe for this session" } else { "Transcribe saved audio" },
                (r.can_transcribe && actionable).then(|| if r.session_retry {
                    Message::RecoverSession(r.id.clone())
                } else {
                    Message::RecoveryTranscribe(r.id.clone())
                }),
            )).push(match r.speech_setup {
                Some(RecordingSetup::EngineUnavailable) =>
                    recovery_settings("Open Engine", "Engine"),
                _ => recovery_settings("Choose model…", "Models"),
            });
        }
        if r.can_export {
            let label = if r.export_outcome.as_ref().is_some_and(Result::is_err) { "Retry audio export…" } else { "Save audio as…" };
            actions = actions.push(command(label, r.can_choose_export().then(|| Message::ExportAudio(r.id.clone()))));
        }
        panel = panel.push(actions
            .push(command("Keep for later", actionable.then(|| Message::RecoveryDefer(r.id.clone()))))
            .push(command("Discard…", actionable.then(|| Message::RecoveryConfirm(r.id.clone()))))
            .wrap());
    }
    container(panel).padding(12).width(Fill).style(container::rounded_box).into()
}

fn recovery_settings(label: &'static str, section: &'static str) -> Element<'static, Message> {
    named_action_button(
        RECOVERY_SETTINGS_ID,
        standard_button_widget(label, Look::Command, false),
        Some(Message::Workspace(Action::SettingsSection(section, RECOVERY_SETTINGS_ID))),
    )
}
pub(crate) fn overlap_choice(earlier:&str,later:&str)->Element<'static,Message> {
    let choose = |append| Message::ChooseOverlap {
        earlier: earlier.to_owned(),
        later: later.to_owned(),
        append,
    };
    column![
        text(format!("Take {later} is ready")).size(14),
        row![
            command(format!("Append to take {earlier}"), choose(true)),
            command("Keep separate", choose(false)),
        ].spacing(6).wrap(),
    ].spacing(6).into()
}

pub fn hud(app:&App) -> Element<'_,Message> {
    crate::app::hud::view(app)
}

#[cfg(test)]
mod button_tests {
    use super::*;
    use iced::advanced::{Layout, Shell, layout, mouse, renderer, renderer::Headless, widget::Tree};
    use iced::{Color, Event, Font, Pixels, Rectangle, Renderer, Size, window};

    /// The overlap prompt once fell back to Iced's default button because it was built without a
    /// workspace style. Paint it over black and read the first button's fill.
    #[test]
    fn overlap_prompt_buttons_use_the_standard_command_style() {
        for dark in [false, true] {
            let theme = crate::workspace::theme(dark);
            let size = Size::new(640., 96.);
            let mut element = overlap_choice("2", "3");
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let mut tree = Tree::new(element.as_widget());
            let node = element.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &layout::Limits::new(Size::ZERO, size),
            );
            // Iced records a button's active status on the redraw event, not on draw.
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &Event::Window(window::Event::RedrawRequested(std::time::Instant::now())),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::with_size(size),
            );
            element.as_widget().draw(
                &tree,
                &mut renderer,
                &theme,
                &renderer::Style { text_color: theme.palette().text },
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &Rectangle::with_size(size),
            );
            // Scale 2 over black. Logical (8, 42) clears the label padding and sits inside the
            // first button, whose paper fill distinguishes it from Iced's default highlight.
            let pixels = renderer.screenshot(Size::new(1280, 192), 2., Color::BLACK);
            let at = |x: u32, y: u32| {
                let index = ((y * 1280 + x) * 4) as usize;
                &pixels[index..index + 3]
            };
            let paper = theme.extended_palette().secondary.base.color;
            let expected = [paper.r, paper.g, paper.b].map(|value| (value * 255.).round() as u8);
            assert_eq!(at(16, 84), &expected, "dark = {dark}");
        }
    }
}
