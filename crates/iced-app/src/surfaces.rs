use crate::progress;
use crate::{app::{App, Message, Recovery, Search}, workspace::{Action, Look, action_button, named_action_button, recovery_transcript, standard_button, standard_button_widget}};
use iced::{Element, Fill, widget::{column, container, row, text}};
use std::borrow::Cow;
use utterlane_controller::service::{HistoryFilter, RecordingSetup};

mod library;
mod dialog_events;
mod import_options;
pub(crate) use dialog_events::ordered_dialog;
pub use import_options::import_options;
pub(crate) use import_options::{
    IMPORT_OPTIONS_CANCEL, IMPORT_OPTIONS_SCOPE, IMPORT_OPTIONS_SPEAKERS,
};
pub use library::{advance_recents, delete_confirmation, detail, history, history_with_style, imports, note_detail, reveal_recent, search, session_results};
pub(crate) use library::{DELETE_INVOKER, DELETE_KEEP, DELETE_SCOPE, HISTORY_RESULTS, IMPORT_JOBS, RECENTS_PANE};

#[cfg(test)]
mod keyboard_tests;
#[cfg(test)]
pub(crate) use keyboard_tests::{
    check_selectable_text, surface_choose_next, surface_focusable_count, surface_words,
};

pub(crate) const RECOVERY_KEEP_ID: &str = "recovery-keep-take";
pub(crate) const RECOVERY_SETTINGS_ID: &str = "recovery-settings";
/// Stable names for Home messages that offer the right-click copy menu.
pub(crate) const PLATFORM_NOTICE_ID: &str = "home-platform-notice";
pub(crate) const SHORTCUT_NOTICE_ID: &str = "home-shortcut-notice";
pub(crate) const WARNING_ID: &str = "home-warning";
pub(crate) const RECOVERY_MESSAGE_ID: &str = "home-recovery";

fn command<'a>(label: impl Into<Cow<'a, str>>, action: impl Into<Option<Message>>) -> Element<'a, Message> {
    standard_button(label, action.into(), Look::Command, false)
}

/// Wrap one presented message in the shared right-click and Menu-key target.
fn copyable<'a>(
    id: &'static str,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    crate::message_menu::message_area(id, content, |id, pointer| {
        Message::OpenMessageMenu(id, pointer)
    })
}

/// Right-click only, for a card whose existing keyboard actions come first.
fn copyable_pointer_only<'a>(
    id: &'static str,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    crate::message_menu::message_area_pointer_only(id, content, |id, pointer| {
        Message::OpenMessageMenu(id, pointer)
    })
}

/// The complete saved-take message, including the failure diagnostic and the
/// exact export outcome line the card presents. Kept separate from the card so
/// the copy payload is resolved when the command runs, not when the menu opens.
pub(crate) fn recovery_message(r: &Recovery) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    if !r.title.trim().is_empty() {
        lines.push(r.title.clone());
    }
    if !r.info.trim().is_empty() {
        lines.push(r.info.clone());
    }
    if let Some(outcome) = &r.export_outcome {
        lines.push(recovery_outcome_text(outcome));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn recovery_outcome_text(outcome: &Result<String, String>) -> String {
    match outcome {
        Ok(message) => message.clone(),
        Err(message) => {
            format!("{message}. The take is still available; choose a different destination or retry.")
        }
    }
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
    if let Some(message) = app.capture_route_warning() {
        top = top.push(text(message).size(13));
    }
    if !app.platform_notice.is_empty() {
        top = top.push(copyable(PLATFORM_NOTICE_ID, text(&app.platform_notice).size(12)));
    }
    if !app.shortcut_notice.is_empty() {
        top = top.push(copyable(SHORTCUT_NOTICE_ID, text(&app.shortcut_notice).size(12)));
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
    let finishing_progress = app.finishing_progress();
    let shows_finishing_progress = finishing_progress.is_some();
    if let Some(display) = finishing_progress {
        top = top.push(finishing_progress_card(
            display,
            app.progress_bar_style(),
        ));
    }
    if let Some(warning)=&app.warning {top=top.push(copyable(WARNING_ID, text(warning).size(13)));}
    let r = &app.recovery;
    if !r.id.is_empty() {
        top = top.push(recovery_panel(r));
    }
    if r.deferred > 0 {
        top = top.push(command(format!("Review saved recordings ({})",r.deferred), Message::RecoveryReview));
    }
    let finishing = app.finishing_count();
    // The progress card already names the take it describes. Keep a separate count only for
    // additional takes that are waiting behind it.
    let finishing_without_card = finishing.saturating_sub(usize::from(shows_finishing_progress));
    if finishing_without_card > 0 {
        let summary = if finishing_without_card == 1 {
            "Another recording is finishing".into()
        } else {
            format!("{finishing_without_card} more recordings are finishing")
        };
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
    let interruption = capture_interruption(app, false);
    iced::widget::keyed_column([(0, column![interruption, top].into()), (1, body)]).spacing(6).into()
}

pub(crate) fn capture_interruption(app: &App, from_hud: bool) -> Element<'_, Message> {
    let Some(alert) = app.capture_interruption() else {
        return iced::widget::space().height(0).into();
    };
    let message = app.capture_interruption_text().unwrap_or_default();
    let generation = alert.generation;
    let mut actions = row![].spacing(8);
    if alert.preservation.recovery_id().is_some() {
        actions = actions.push(command("Review recording", Message::ReviewCaptureInterruption { generation, from_hud }));
    }
    actions = actions.push(command("Dismiss", Message::DismissCaptureInterruption(generation)));
    container(
        column![
            text(message).size(14).color(crate::workspace::theme(app.dark()).palette().warning),
            actions.wrap(),
        ].spacing(4),
    )
    .padding([6, 8])
    .width(Fill)
    .style(container::rounded_box)
    .into()
}

/// The workspace mirror of the HUD finalization track. It shows the same measured percentage
/// as the HUD without an ETA or replay projection.
fn finishing_progress_card(
    display: crate::app::hud::FinishingDisplay,
    style: progress::ProgressBarStyle,
) -> Element<'static, Message> {
    let mut labels = row![text(display.title).size(13)].spacing(8).align_y(iced::Center);
    if let Some(fraction) = display.fraction {
        let percent = text(format!("{}%", crate::app::hud::percentage(fraction))).size(13);
        labels = labels.push(percent);
    }
    labels = labels.push(text(display.measurement).size(13).width(Fill).align_x(iced::alignment::Horizontal::Right));
    let mut card = column![labels.wrap()].spacing(7);
    if let Some(reason) = display.reason {
        card = card.push(text(reason).size(13));
    }
    if let Some(fraction) = display.fraction {
        card = card.push(crate::progress::bar::<Message>(
            style,
            Some(fraction),
            8.,
            display.replay,
            !display.estimate_unavailable,
        ));
    }
    container(card)
    .padding(12)
    .width(Fill)
    .style(container::rounded_box)
    .into()
}

fn recovery_header(r: &Recovery) -> Element<'_, Message> {
    let mut lines = column![].spacing(2);
    if !r.title.is_empty() {
        lines = lines.push(text(&r.title).size(18));
    }
    if !r.info.is_empty() {
        lines = lines.push(text(&r.info).size(14));
    }
    if let Some(outcome) = &r.export_outcome {
        lines = lines.push(text(recovery_outcome_text(outcome)).size(14));
    }
    copyable_pointer_only(RECOVERY_MESSAGE_ID, lines)
}

fn recovery_panel(r: &Recovery) -> Element<'_, Message> {
    let mut panel = column![recovery_header(r)].spacing(6);
    let copy = || command("Copy committed text", Message::CopyText(r.text.clone()));
    let confirming = r.confirming.as_ref() == Some(&r.id);
    let actionable = r.actionable(&r.id);
    if r.busy {
        panel = panel.push(text("Recovery work in progress…").size(14));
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
    fn overlap_prompt_buttons_use_the_standard_command_style() {        for dark in [false, true] {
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

    #[test]
    fn finishing_card_shows_measured_percentage_without_an_eta() {
        for (fraction, percentage) in [(0.47, "47%"), (1.0, "100%")] {
            let card = finishing_progress_card(
                crate::app::hud::FinishingDisplay {
                    fraction: Some(fraction),
                    title: "Labeling speakers",
                    reason: None,
                    replay: false,
                    measurement: percentage.into(),
                    estimate_unavailable: false,
                },
                crate::progress::ProgressBarStyle::BarberPole,
            );
            let words = surface_words(card);
            assert!(words.iter().any(|word| word == "Labeling speakers"), "{words:?}");
            assert!(words.iter().any(|word| word == percentage), "{words:?}");
            assert!(
                words.iter().all(|word| word != "Estimate unavailable"
                    && word != "No ETA"
                    && !word.starts_with('≈')
                    && !word.contains("left")
                    && word != "Finishing…"),
                "{words:?}"
            );
            assert!(
                words.iter().all(|word| word != "Reprocessing audio"
                    && !word.contains("live segments")),
                "{words:?}"
            );
        }
    }

    /// The workspace progress card must paint the measured fill and readable labels in both
    /// schemes and both bar styles. A half-full track has ink in the left half and track surface on the right.
    #[test]
    fn finishing_card_paints_a_measured_track_in_both_themes_and_styles() {
        use crate::progress::ProgressBarStyle;
        for dark in [false, true] {
            for style in ProgressBarStyle::ALL {
                let theme = crate::workspace::theme(dark);
                let size = Size::new(420., 120.);
                let render = |fraction: f64| {
                    let mut element = finishing_progress_card(crate::app::hud::FinishingDisplay {
                        fraction: Some(fraction), title: "Labeling speakers", reason: None,
                        replay: false, measurement: format!("{}%", crate::app::hud::percentage(fraction)), estimate_unavailable: false,
                    }, style);
                    let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
                    let mut tree = Tree::new(element.as_widget());
                    let node = element.as_widget_mut().layout(
                        &mut tree,
                        &renderer,
                        &layout::Limits::new(Size::ZERO, size),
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
                    renderer.screenshot(Size::new(420, 120), 1., Color::WHITE)
                };
                let empty = render(0.0);
                let half = render(0.5);
                // The label row is readable at the top, and the measured fill reaches the middle.
                let ink = (0..40).any(|y| {
                    (4..416).any(|x| half[(y * 420 + x) * 4] != 255)
                });
                assert!(ink, "label ink in dark = {dark}, style = {style:?}");
                let filled = (45..118).any(|y| {
                    (40..180).any(|x| half[(y * 420 + x) * 4] != empty[(y * 420 + x) * 4])
                });
                assert!(filled, "measured fill in dark = {dark}, style = {style:?}");
            }
        }
    }
}
