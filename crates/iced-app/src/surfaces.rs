use crate::{app::{App, Message, Recovery, Search}, workspace::{Action, action_button, named_action_button}};
use iced::{Element, Fill, widget::{button, column, container, row, scrollable, text}};

mod library;
pub use library::{advance_recents, detail, focus_recents, imports, search, session_results};

#[cfg(test)]
mod keyboard_tests;
#[cfg(test)]
pub(crate) use keyboard_tests::{check_selectable_path, surface_words};

pub(crate) const RECOVERY_KEEP_ID: &str = "recovery-keep-take";

fn command<'a>(label: impl Into<Element<'a, Message>>, action: impl Into<Option<Message>>) -> Element<'a, Message> {
    action_button(button(label), action.into())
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
    } else if r.deferred > 0 {
        top = top.push(command(text(format!("Review saved recordings ({})",r.deferred)), Message::RecoveryReview));
    }
    if !app.session_results.is_empty() && !app.viewing_session && app.detail.is_none() {
        top = top.push(command(text(format!("Session results ({})", app.session_results.len())), Message::SessionResults(true)));
    }
    top.push(body).into()
}

fn recovery_panel(r: &Recovery) -> Element<'_, Message> {
    let mut panel = column![text(&r.title).size(18),text(&r.info).size(14)].spacing(6);
    let copy = || command("Copy committed text", Message::CopyText(r.text.clone()));
    let confirming = r.confirming.as_ref() == Some(&r.id);
    if !r.text.is_empty() {
        panel = panel.push(scrollable(text(&r.text)).height(58));
        if !confirming { panel = panel.push(copy()); }
    }
    if confirming {
        panel = panel.push(text(&r.loss)).push(row![
            named_action_button(RECOVERY_KEEP_ID, button("Keep take"), Some(Message::RecoveryKeep)),
            action_button(button("Discard this take").style(button::danger), (!r.busy).then(|| Message::RecoveryDiscard(r.id.clone())))
        ].spacing(8));
        if !r.text.is_empty() { panel = panel.push(copy()); }
    } else {
        panel = panel.push(row![
            command(if r.session_retry { "Transcribe for this session" } else { "Transcribe saved audio" },
                (r.can_transcribe && !r.busy).then(|| if r.session_retry { Message::RecoverSession(r.id.clone()) } else { Message::RecoveryTranscribe(r.id.clone()) })),
            command("Choose model…", Message::Workspace(Action::SettingsSection("Models"))),
            command("Save audio as…", (!r.busy).then(|| Message::ExportAudio(r.id.clone()))),
            command("Keep for later", (!r.busy).then(|| Message::RecoveryDefer(r.id.clone()))),
            command("Discard…", (!r.busy).then(|| Message::RecoveryConfirm(r.id.clone())))
        ].spacing(6).wrap());
    }
    container(panel).padding(12).width(Fill).style(container::rounded_box).into()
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
            command(text(format!("Append to take {earlier}")), choose(true)),
            command("Keep separate", choose(false)),
        ].spacing(6).wrap(),
    ].spacing(6).into()
}

pub fn hud(app:&App) -> Element<'_,Message> {
    crate::app::hud::view(app)
}
