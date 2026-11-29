use crate::{app::{App, Message, Recovery, Search}, workspace::{Action, action_button, named_action_button}};
use iced::{Element, Fill, alignment, widget::{button, column, container, row, scrollable, text, text_input, tooltip}};

#[cfg(test)]
mod keyboard_tests;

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
            command("Stop", Message::HudRecord),command("Dismiss", Message::DismissReminder)].spacing(6));
    }
    if let Some(warning)=&app.warning {top=top.push(text(warning).size(13));}
    let r = &app.recovery;
    if !r.id.is_empty() {
        top = top.push(recovery_panel(r));
    } else if r.deferred > 0 {
        top = top.push(command(text(format!("Review saved recordings ({})",r.deferred)), Message::RecoveryReview));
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
            command("Transcribe saved audio", (r.can_transcribe && !r.busy).then(|| Message::RecoveryTranscribe(r.id.clone()))),
            command("Choose model…", Message::Workspace(Action::SettingsSection("Models"))),
            command("Save audio as…", (!r.busy).then(|| Message::ExportAudio(r.id.clone()))),
            command("Keep for later", (!r.busy).then(|| Message::RecoveryDefer(r.id.clone()))),
            command("Discard…", (!r.busy).then(|| Message::RecoveryConfirm(r.id.clone())))
        ].spacing(6).wrap());
    }
    container(panel).padding(12).width(Fill).style(container::rounded_box).into()
}

pub fn search(search:&Search, picker:bool) -> Element<'_,Message> {
    let title = if picker { "Recent transcripts" } else { "History" };
    let mut page = column![text(title).size(if picker {20} else {32}),
        text_input("Search full transcripts…",&search.query).id(if picker {"recent-search"} else {"history-search"})
            .on_input(move |s|Message::Search(picker,s)).padding(8)].spacing(10);
    if !picker {
        page = page.push(row![command("All transcripts", Message::Filter(false)),
            command("Imports", Message::Filter(true))].spacing(8));
    }
    let mut list = column![].spacing(4);
    for (id,title,preview) in &search.rows {
        let line=container(text(preview).size(14).wrapping(iced::widget::text::Wrapping::None)).width(Fill).clip(true);
        let item = if picker { column![line] } else { column![text(title).size(16),line] };
        list = list.push(action_button(button(item).width(Fill).style(button::secondary), Some(Message::Recent(picker,id.clone()))));
    }
    if search.rows.is_empty() {
        list = list.push(text(if search.loading() {"Searching local transcripts…"} else if search.query.is_empty() {"No retained transcripts to show."} else {"No matching transcripts."}));
    }
    if search.unavailable > 0 { list = list.push(text(format!("{} result(s) could not be read.",search.unavailable))); }
    page = page.push(scrollable(list).id(if picker { "recents-results" } else { "history-results" }).height(Fill));
    if search.has_more { page = page.push(command("↓  Older matches", Message::More(picker))); }
    container(page).padding(if picker {14} else {20}).height(Fill).width(Fill).into()
}

pub fn detail(app:&App) -> Element<'_,Message> {
    let Some(d) = &app.detail else {return text("No transcript selected").into()};
    let mut transcript=column![text(&d.text)].spacing(6);
    for &track in &app.audio_tracks {
        transcript=transcript.push(command(text(format!("Save retained audio · track {}…",u32::from(track)+1)), Message::SaveTrack(d.id.clone(),track)));
    }
    if !app.speaker_labels.is_empty() {
        transcript=transcript.push(text("Speaker estimates · original wording").size(18));
        for segment in &app.speaker_labels {
            let speaker=segment.speaker.map_or_else(||"Unknown speaker".into(),|s|format!("Speaker {s}"));
            let seconds=segment.start_ms/1000;
            transcript=transcript.push(text(format!("{speaker} · {}:{:02}",seconds/60,seconds%60)).size(13)).push(text(&segment.text));
        }
    }
    let label=if app.labeling.as_ref()==Some(&d.id) {"Labeling speakers…"} else {"Label speakers"};
    column![text("Transcript").size(30), text(&d.title).size(20), text(&d.info).size(14),
        scrollable(container(transcript).width(Fill).padding(14).style(container::rounded_box)).id("transcript-detail").height(Fill),
        row![command("Copy transcript", (!d.text.is_empty()).then_some(Message::CopyDetail)),
            command("Save as…", (!d.text.is_empty()).then_some(Message::SaveDetail)),
            command(label, (!d.text.is_empty() && app.has_speaker_model() && app.labeling.is_none()).then(||Message::LabelSpeakers(d.id.clone()))),
            command("Speaker model…", Message::Workspace(Action::SettingsSection("Models"))),
            command("Close", Message::CloseDetail)].spacing(8).wrap()
    ].spacing(12).padding(20).into()
}

pub fn imports(app:&App) -> Element<'_,Message> {
    let mut jobs = column![].spacing(8);
    for (id,name,stage) in &app.queue {
        if id.starts_with("take-") {continue;}
        let action = if stage.starts_with("Completed") {
            command("Open result", (stage!="Completed · no retained result").then(||Message::OpenQueued(id.clone())))
        } else {
            command("Retry", stage.starts_with("Pending").then(|| Message::Retry(id.clone())))
        };
        jobs = jobs.push(container(row![column![text(name),text(stage).size(13)].width(Fill),action].spacing(8))
            .padding(12).width(Fill).style(container::rounded_box));
    }
    if app.queue.iter().all(|(id,_,_)|id.starts_with("take-")) { jobs = jobs.push(text("No files in the import queue.")); }
    column![text("Imports").size(32), text("Transcribe local recordings while you keep working."),
        row![command("Add audio files", Message::Workspace(Action::ImportFiles)),
            command("Add folder", Message::ImportFolder),
            command("View completed imports", Message::CompletedImports)].spacing(8).wrap(),
        text("Local WAV files · folders are scanned recursively").size(13),
        scrollable(jobs).id("import-jobs").height(Fill)].spacing(12).padding(20).into()
}

fn tool(label:&'static str,hint:&'static str,action:Message) -> Element<'static,Message> {
    tooltip(action_button(button(text(label).size(15)).style(button::secondary).padding([4,6]), Some(action)),
        container(text(hint).size(13)).padding(6).style(container::rounded_box),tooltip::Position::Bottom).into()
}

fn overlap_choice(earlier:&str,later:&str)->Element<'static,Message> {
    let choose=|append|Message::ChooseOverlap{earlier:earlier.to_owned(),later:later.to_owned(),append};
    row![text(format!("Take {later}")).size(14),
        command(text(format!("Append to take {earlier}")), choose(true)),
        command("Keep separate", choose(false))].spacing(6).wrap().into()
}

pub fn hud(app:&App) -> Element<'_,Message> {
    let w = &app.workspace;
    let record = action_button(button(if w.active {"■ Stop"} else {"● Record"})
        .style(if w.active {button::danger} else {button::primary}),
        (w.active || w.can_start).then_some(Message::HudRecord));
    let mut signal=row![].spacing(1).align_y(alignment::Vertical::Center);
    for level in app.levels.iter().rev().take(24).rev() {
        signal=signal.push(container(iced::widget::Space::new()).width(2).height(2.+f32::from(*level)*0.22).style(container::primary));
    }
    let bar = row![tool("⠿","Move floating controls",Message::MoveHud),record,signal,text(&w.mode).width(Fill),
        tool("≡","Recent transcripts",Message::PickRecents),tool("⚙","Settings",Message::Workspace(Action::Settings)),
        tool("▣","Show main window",Message::Restore),tool("×","Hide floating controls",Message::HideHud)]
        .spacing(4).align_y(alignment::Vertical::Center);
    let mut contents = column![bar].spacing(4);
    if let Some((earlier,later))=app.overlaps.first() {
        contents=contents.push(overlap_choice(earlier,later));
    }
    if !app.caption.is_empty() {
        contents = contents.push(text(crate::caption::tail(&app.caption,100)).size(14));
    } else { contents = contents.push(text(&w.capture_status).size(12)); }
    if let Some(warning)=&app.warning {contents=contents.push(text(warning).size(12));}
    if app.reminder.is_some() {contents=contents.push(command("Recording reminder · Dismiss", Message::DismissReminder));}
    container(contents).padding(7).width(Fill).height(Fill).into()
}
