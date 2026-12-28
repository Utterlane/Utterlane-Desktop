//! History, the transcript picker, and the import queue share stable job IDs. Preview strings are never used as the source for delivery or export.
use super::{Action, App, Message, Search, action_button, named_action_button};
use crate::app::{DeleteDialog, DeleteDialogStage, delete_scope_choice_id, delete_scope_label};
use crate::app::{detail_audio::{Action as AudioAction, Source}, playback::PlaybackStatus};
use crate::progress::ProgressBarStyle;
use crate::workspace::{BUTTON_PADDING, Look as WorkspaceLook, animated_switch, keyboard_choice};
use iced::advanced::text::{self as shaping, Paragraph};
use iced::advanced::{
    Layout, Widget, layout, mouse, renderer,
    widget::{Id, Operation, Tree, operate, operation, tree},
};
use iced::widget::{
    Column, Text, button, column, container, row, scrollable, space, svg, text, text_input,
    tooltip,
};
use iced::{
    Border, Center, Color, Element, Fill, Font, Length, Rectangle, Renderer, Size, Task, Theme,
    Vector, color, font, window,
};
use std::{borrow::Cow, collections::HashSet, time::{Duration, Instant}};
use std::sync::LazyLock;
use utterlane_controller::service::{ActiveImport, HistoryDeleteScope, HistoryFilter, HistoryPinTarget, ImportQueue, ImportStage};

pub(crate) const HISTORY_RESULTS: &str = "history-results";
pub(crate) const IMPORT_JOBS: &str = "import-jobs";

fn strong<'a>(value: impl Into<Cow<'a, str>>, size: f32) -> Text<'a> {
    text(value.into()).size(size).font(Font {
        weight: font::Weight::Semibold,
        ..Font::DEFAULT
    })
}

fn muted_color(theme: &Theme) -> Color {
    if theme.extended_palette().is_dark {
        color!(0xadbad0)
    } else {
        color!(0x617088)
    }
}

fn muted<'a>(value: impl Into<Cow<'a, str>>) -> Text<'a> {
    text(value.into()).size(14).style(|t: &Theme| text::Style {
        color: Some(muted_color(t)),
    })
}

fn eyebrow(value: &str) -> Text<'_> {
    strong(value, 10.).style(|t: &Theme| text::Style {
        color: Some(t.palette().primary),
    })
}

fn separator_color(t: &Theme) -> Color {
    if t.extended_palette().is_dark {
        color!(0x29374d)
    } else {
        color!(0xe5eaf3)
    }
}

fn card<'a>(body: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(body)
        .width(Fill)
        .padding(16)
        .style(|t: &Theme| {
            let paper = t.extended_palette().secondary.base;
            container::Style {
                background: Some(paper.color.into()),
                text_color: Some(paper.text),
                border: Border::default()
                    .color(separator_color(t))
                    .width(1)
                    .rounded(14),
                ..Default::default()
            }
        })
        .into()
}

fn divider() -> Element<'static, Message> {
    container(space())
        .width(Fill)
        .height(1)
        .style(|t| container::Style::default().background(separator_color(t)))
        .into()
}

fn chip<'a>(value: impl Into<Cow<'a, str>>) -> Element<'a, Message> {
    container(strong(value, 12.))
        .padding([3, 9])
        .style(|t: &Theme| {
            let tint = t.extended_palette().primary.weak;
            container::Style {
                background: Some(tint.color.into()),
                text_color: Some(tint.text),
                border: Border::default().rounded(20),
                ..Default::default()
            }
        })
        .into()
}

fn command<'a>(
    label: impl Into<Cow<'a, str>>,
    look: WorkspaceLook,
    action: Option<Message>,
) -> Element<'a, Message> {
    action_button(
        button(strong(label, 13.))
            .padding(BUTTON_PADDING)
            .style(look.style()),
        action,
    )
}

// The same rounded-stroke artwork as the workspace shell. Tint at draw time so even the independent picker follows the live system appearance.
macro_rules! icon {
    ($name:literal, $size:expr) => {{
        static HANDLE: LazyLock<svg::Handle> = LazyLock::new(|| {
            svg::Handle::from_memory(
                &include_bytes!(concat!("../workspace/assets/", $name, ".svg"))[..],
            )
        });
        svg(HANDLE.clone())
            .width($size)
            .height($size)
            .style(|t: &Theme, _| svg::Style {
                color: Some(t.palette().primary),
            })
    }};
}

fn page(title: &'static str, description: &'static str) -> Column<'static, Message> {
    column![strong(title, 32.), muted(description)].spacing(4)
}

fn document<'a>(id: &'static str, body: Column<'a, Message>) -> Element<'a, Message> {
    let content = container(body.spacing(16))
        .padding([20, 14])
        .width(Fill)
        .max_width(1390);
    scrollable(container(content).center_x(Fill))
        .id(id)
        .height(Fill)
        .width(Fill)
        .into()
}

type Para = <Renderer as shaping::Renderer>::Paragraph;

pub(crate) const RECENTS_PANE: &str = "recents-pane";
const RECENTS_RESULTS: &str = "recents-results";
const RECENT_ROW_HEIGHT: f32 = 37.;
const RECENT_VISIBLE_ROWS: usize = 5;
pub(crate) const DELETE_SCOPE: &str = "delete-transcript-confirmation";
pub(crate) const DELETE_KEEP: &str = "keep-transcript";
pub(crate) const DELETE_INVOKER: &str = "delete-transcript-invoker";

pub fn reveal_recent(index: usize) -> Task<Message> {
    use operation::{Scrollable, scrollable::AbsoluteOffset};

    struct RevealRecent(usize);
    impl Operation<Message> for RevealRecent {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<Message>)) {
            visit(self);
        }

        fn scrollable(&mut self, id: Option<&Id>, viewport: Rectangle, _: Rectangle, offset: Vector, state: &mut dyn Scrollable) {
            if id == Some(&Id::from(RECENTS_RESULTS)) {
                let top = self.0 as f32 * RECENT_ROW_HEIGHT;
                let bottom = top + RECENT_ROW_HEIGHT;
                let y = top.min(offset.y.max(bottom - viewport.height));
                if y != offset.y {
                    state.scroll_to(AbsoluteOffset { x: None, y: Some(y) });
                }
            }
        }
    }
    operate(RevealRecent(index))
}

/// The arrow advances past the visible rows before requesting anything from the search worker.
pub fn advance_recents() -> Task<Option<bool>> {
    operate(advance_recents_operation())
}

pub(super) fn advance_recents_operation() -> impl Operation<Option<bool>> {
    use operation::{Outcome, Scrollable, scrollable::AbsoluteOffset};
    #[derive(Default)]
    struct Advance(Option<bool>);

    impl Operation<Option<bool>> for Advance {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation<Option<bool>>)) {
            visit(self);
        }
        fn scrollable(
            &mut self,
            id: Option<&Id>,
            viewport: Rectangle,
            content: Rectangle,
            offset: Vector,
            state: &mut dyn Scrollable,
        ) {
            if id != Some(&Id::from(RECENTS_RESULTS)) {
                return;
            }
            let end = (content.height - viewport.height).max(0.);
            if offset.y + 0.5 < end {
                let next_row = ((offset.y + viewport.height) / RECENT_ROW_HEIGHT).floor();
                let y = (next_row * RECENT_ROW_HEIGHT).min(end);
                state.scroll_to(AbsoluteOffset { x: None, y: Some(y) });
                self.0 = Some(y + 0.5 < end);
            }
        }
        fn finish(&self) -> Outcome<Option<bool>> {
            Outcome::Some(self.0)
        }
    }
    Advance::default()
}

fn preview_format(value: &str) -> shaping::Text<&str> {
    shaping::Text {
        content: value,
        bounds: Size::new(f32::INFINITY, f32::INFINITY),
        size: 14.into(),
        font: Font::DEFAULT,
        line_height: Default::default(),
        align_x: Default::default(),
        align_y: iced::alignment::Vertical::Top,
        shaping: shaping::Shaping::Advanced,
        wrapping: shaping::Wrapping::None,
    }
}

/// The reader already collapses newlines and bounds previews to 140 characters. Fit that small string to the actual row width, including proportional fonts and wide scripts.
fn shortened_preview(value: &str, width: f32) -> String {
    let measure = |s: &str| Para::with_text(preview_format(s)).min_width();
    let available = width - measure("…");
    let ends: Vec<_> = value
        .char_indices()
        .map(|(offset, ch)| offset + ch.len_utf8())
        .collect();
    let n = ends.partition_point(|&end| measure(&value[..end]) <= available);
    let end = n.checked_sub(1).map_or(0, |i| ends[i]);
    format!("{}…", value[..end].trim_end())
}

struct Preview<'a> {
    text: &'a str,
    picker: bool,
}

/// Shaping and width fitting happen only when the preview or available width changes. Keeping this cache in the widget tree also drops private previews when their rows disappear.
#[derive(Default)]
struct PreviewState {
    full: shaping::paragraph::Plain<Para>,
    width: f32,
    clipped: Option<Para>,
}

impl Widget<Message, Theme, Renderer> for Preview<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<PreviewState>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(PreviewState::default())
    }
    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Fixed(20.))
    }

    fn layout(&mut self, tree: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        let state = tree.state.downcast_mut::<PreviewState>();
        let size = limits.resolve(Fill, Length::Fixed(20.), Size::ZERO);
        if state.full.update(preview_format(self.text)) || state.width != size.width {
            state.width = size.width;
            state.clipped = (state.full.min_width() > size.width).then(|| {
                Para::with_text(preview_format(&shortened_preview(self.text, size.width)))
            });
        }
        layout::Node::new(size)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<PreviewState>();
        let bounds = layout.bounds();
        if let Some(clip) = bounds.intersection(viewport) {
            iced::advanced::widget::text::draw(
                renderer,
                style,
                bounds,
                state.clipped.as_ref().unwrap_or(state.full.raw()),
                text::Style {
                    color: (!self.picker).then(|| muted_color(theme)),
                },
                &clip,
            );
        }
    }

    fn operate(&mut self, _: &mut Tree, layout: Layout<'_>, _: &Renderer, op: &mut dyn Operation) {
        op.text(None, layout.bounds(), self.text);
    }
}

pub fn search(search: &Search, popup: Option<(window::Id, bool)>) -> Element<'_, Message> {
    search_view(search, popup, None, ProgressBarStyle::default())
}

pub fn history<'a>(search: &'a Search, imports: &'a ImportQueue) -> Element<'a, Message> {
    history_with_style(search, imports, ProgressBarStyle::default())
}

pub fn history_with_style<'a>(
    search: &'a Search,
    imports: &'a ImportQueue,
    style: ProgressBarStyle,
) -> Element<'a, Message> {
    search_view(search, None, Some(imports), style)
}

fn search_view<'a>(
    search: &'a Search,
    popup: Option<(window::Id, bool)>,
    imports: Option<&'a ImportQueue>,
    style: ProgressBarStyle,
) -> Element<'a, Message> {
    let picker = popup.is_some();
    let field = text_input(
        if picker {
            "Search transcripts…"
        } else {
            "Search titles and transcripts…"
        },
        &search.query,
    )
    .id(if picker {
        "recent-search"
    } else {
        "history-search"
    })
    .on_input(move |s| Message::Search(popup.map(|(id, _)| id), s))
    .size(14)
    .padding([8, 10])
    .style(|t: &Theme, status| {
        let mut style = text_input::default(t, status);
        let ext = t.extended_palette();
        let focused = matches!(status, text_input::Status::Focused { .. });
        style.background = ext.secondary.base.color.into();
        style.placeholder = muted_color(t);
        style.border = Border::default()
            .rounded(7)
            .width(if focused { 3. } else { 1. })
            .color(if focused {
                t.palette().primary
            } else {
                ext.background.strong.color
            });
        style
    });
    let mut list = column![].width(Fill);
    for (index, (id, title, preview)) in search.rows.iter().enumerate() {
        let line = Element::new(Preview {
            text: preview,
            picker,
        });
        let entry = if picker {
            line
        } else {
            let source = if id.starts_with("take-") {
                icon!("audio", 18)
            } else {
                icon!("folder", 18)
            };
            row![
                source,
                column![
                    strong(title.as_str(), 15.).wrapping(text::Wrapping::WordOrGlyph),
                    line
                ]
                .width(Fill)
                .spacing(2),
                icon!("chevron", 14)
            ]
            .spacing(10)
            .align_y(Center)
            .into()
        };
        let selected = picker && search.selected.as_ref() == Some(id);
        let button = button(entry)
            .padding(if picker { [8, 8] } else { [10, 4] })
            .height(if picker { Length::Fixed(RECENT_ROW_HEIGHT - 1.) } else { Length::Shrink })
            .width(Fill)
            .clip(true)
            .style(if selected { WorkspaceLook::Nav(true) } else { WorkspaceLook::List }.style());
        let action = Some(Message::Recent(popup.map(|(window, _)| window), id.clone()));
        let result = if search.first_older == Some(index) {
            named_action_button(
                if picker {
                    "recents-first-older"
                } else {
                    "history-first-older"
                },
                button,
                action,
            )
        } else {
            action_button(button, action)
        };
        list = if picker {
            list.push(result).push(divider())
        } else {
            list.push(divider()).push(result)
        };
    }
    if search.rows.is_empty() {
        list = list.push(muted(if search.loading() {
            "Searching locally…"
        } else if search.unavailable > 0 {
            "No readable matches."
        } else if !search.query.is_empty() && picker {
            "No matching transcripts."
        } else if !search.query.is_empty() {
            "No matching recordings."
        } else if picker {
            "No retained transcripts to show."
        } else if search.filter == HistoryFilter::Imports {
            "No retained imports to show."
        } else if search.filter != HistoryFilter::All {
            "No retained recordings of this type."
        } else {
            "No retained recordings to show."
        }));
    }
    if search.unavailable > 0 {
        list = list.push(muted(format!(
            "{} result(s) could not be read.",
            search.unavailable
        )));
    }
    let more = (!search.loading()).then_some(Message::More(picker));
    if let Some((id, global)) = popup {
        let close = named_action_button(
            "recents-close",
            button(text("×").size(22)).padding([0, 8]).style(WorkspaceLook::List.style()),
            Some(Message::Close(id)),
        );
        let heading = row![
            strong("Recent transcripts", 18.).width(Fill),
            tooltip(close, "Close recent transcripts", tooltip::Position::Bottom),
        ].align_y(Center);
        let delivery = if global { "Paste into focused field" } else { "Copy transcript" };
        let selected = search.selected.as_ref()
            .filter(|selected| search.rows.iter().any(|row| row.0 == **selected))
            .map(|selected| Message::Recent(Some(id), selected.clone()));
        let mut footer = row![
            container(command(delivery, WorkspaceLook::Command, selected)).width(Fill),
        ].align_y(Center);
        if search.has_more || search.recents_hidden_rows.unwrap_or(search.rows.len() > RECENT_VISIBLE_ROWS) {
            let older = command("↓", WorkspaceLook::Command, (!search.loading()).then_some(Message::OlderRecents(id)));
            footer = footer.push(tooltip(older, "Older matching transcripts", tooltip::Position::Top));
        }
        return container(
            column![
                heading,
                field,
                scrollable(list)
                    .id(RECENTS_RESULTS)
                    .height(RECENT_ROW_HEIGHT * RECENT_VISIBLE_ROWS as f32)
                    .on_scroll(move |viewport| Message::RecentsScrolled(id,
                        viewport.absolute_offset().y + viewport.bounds().height + 0.5 < viewport.content_bounds().height
                    )),
                footer.height(34),
            ]
            .spacing(8),
        )
        .padding(14)
        .id(RECENTS_PANE)
        .height(Fill)
        .width(Fill)
        .style(|theme: &Theme| {
            let paper = theme.extended_palette().secondary.base;
            container::Style {
                background: Some(paper.color.into()),
                text_color: Some(paper.text),
                border: Border::default().rounded(12).width(1).color(muted_color(theme)),
                ..Default::default()
            }
        })
        .into();
    }
    let more = search.has_more.then(|| {
        command(
            if search.loading() { "Loading older matches…" } else { "↓  Older matches" },
            WorkspaceLook::Command,
            more,
        )
    });
    let filter = |label, kind| {
        let selected = search.filter == kind;
        command(
            if selected {
                format!("✓ {label}")
            } else {
                String::from(label)
            },
            if selected {
                WorkspaceLook::Primary
            } else {
                WorkspaceLook::Command
            },
            Some(Message::Filter(kind)),
        )
    };
    let count = search.rows.len();
    let suffix = if search.has_more { "+" } else { "" };
    let noun = if count == 1 && !search.has_more {
        "match"
    } else {
        "matches"
    };
    let heading = row![
        column![eyebrow("LIBRARY"), strong("Recordings", 19.)].width(Fill),
        chip(if count == 0 && search.loading() {
            "Searching…".into()
        } else {
            format!("{count}{suffix} {noun}")
        })
    ]
    .align_y(Center);
    let panel = column![
        heading,
        column![strong("Search recordings", 13.), field].spacing(6),
        row![
            filter("All", HistoryFilter::All),
            filter("Imports", HistoryFilter::Imports),
            filter("Dictation", HistoryFilter::Dictation),
            filter("Notes", HistoryFilter::Notes),
            filter("Meeting", HistoryFilter::Meeting),
            filter("Lecture", HistoryFilter::Lecture),
            filter("Agentic", HistoryFilter::Agentic),
        ].spacing(8).wrap(),
    ]
    .extend(imports.and_then(|queue| history_imports(queue, search, style)))
    .push(list)
    .extend(more)
    .spacing(12);
    document(
        HISTORY_RESULTS,
        column![
            page(
                "History",
                "Find a recording and pick up where you left off."
            ),
            card(panel)
        ],
    )
}

fn history_imports<'a>(
    queue: &'a ImportQueue,
    search: &Search,
    style: ProgressBarStyle,
) -> Option<Element<'a, Message>> {
    if !matches!(search.filter, HistoryFilter::All | HistoryFilter::Imports) {
        return None;
    }
    let query = search.query.trim().to_lowercase();
    let mut matching = queue.jobs.iter()
        .filter(|job| query.is_empty() || job.title.to_lowercase().contains(&query))
        .peekable();
    matching.peek()?;
    let mut rows = column![divider(), strong("Imports in progress", 15.), muted(queue_eta_text(queue)).size(12)].spacing(8);
    for job in matching {
        rows = rows.push(active_import_row_with_style(
            job,
            queue.speaker_model_available,
            style,
        ));
    }
    Some(rows.into())
}

fn queue_eta_text(queue: &ImportQueue) -> String {
    let now = Instant::now();
    if queue.jobs.iter().any(|job| job.stage == ImportStage::Decoding && job.audio.estimate_unavailable_at(now)) {
        return "Estimate unavailable".into();
    }
    queue.eta.map_or_else(|| "Queue time unavailable".into(), |remaining| {
        format!("≈ {} to transcribe the queue", remaining_time(remaining))
    })
}

fn remaining_time(remaining: Duration) -> String {
    let seconds = remaining.as_secs().saturating_add(u64::from(remaining.subsec_nanos() != 0));
    crate::app::hud::format_recording_time(seconds)
}

pub(super) fn active_import_row(
    file: &ActiveImport,
    model_available: bool,
) -> Element<'_, Message> {
    active_import_row_with_style(file, model_available, ProgressBarStyle::default())
}

pub(super) fn active_import_row_with_style(
    file: &ActiveImport,
    model_available: bool,
    style: ProgressBarStyle,
) -> Element<'_, Message> {
    let state = match file.stage {
        ImportStage::Queued => "Queued",
        ImportStage::AwaitingLive => "Awaiting live transcription",
        ImportStage::Decoding => "Transcribing locally",
        ImportStage::Yielding => "Yielding to live transcription",
        ImportStage::Finishing => "Finishing transcription…",
        ImportStage::Saving => "Saving result…",
        ImportStage::Cancelling => "Cancelling…",
    };
    let now = Instant::now();
    let percent = file.audio.percent();
    let measurement = match (file.audio.processed, file.audio.total, percent) {
        (processed, Some(total), Some(percent)) => format!(
            "{} / {} decoded · {percent}%", playback_time(processed.unwrap_or_default()), playback_time(total),
        ),
        (Some(processed), _, _) => format!("{} decoded · Total duration unavailable", playback_time(processed)),
        _ => "Progress unavailable".into(),
    };
    let mut details = column![
        strong(file.title.as_str(), 15.).wrapping(text::Wrapping::WordOrGlyph),
        muted(state).size(13),
        muted(measurement).size(12),
    ].width(Fill).spacing(4);
    if let Some(percent) = percent {
        let animated = file.stage == ImportStage::Decoding && !file.audio.estimate_unavailable_at(now);
        details = details.push(crate::progress::bar::<Message>(
            style,
            Some(f64::from(percent) / 100.),
            5.,
            false,
            animated,
        ));
    }
    if file.stage == ImportStage::Decoding {
        let time = match file.audio.eta_at(now) {
            Some(remaining) => format!("≈ {} left to transcribe", remaining_time(remaining)),
            None if file.audio.estimate_unavailable_at(now) => "Estimate unavailable".into(),
            None if file.audio.total.is_some() => "Estimating time left…".into(),
            None => "Time unavailable".into(),
        };
        details = details.push(muted(time).size(12));
    }
    let meeting_enabled = file.stage.can_change_meeting() && (file.meeting || model_available);
    let meeting_message = Message::SetImportMeeting { id: file.id.clone(), enabled: !file.meeting };
    let meeting_label = if !model_available && !file.meeting { "Meeting · speaker model needed" } else { "Meeting" };
    let meeting = keyboard_choice(
        row![
            text(meeting_label).size(12),
            animated_switch(file.meeting, meeting_enabled, meeting_message.clone()),
        ]
        .spacing(6)
        .align_y(Center)
        .into(),
        meeting_enabled.then_some(meeting_message),
    );
    let mut actions = row![meeting].spacing(8).align_y(Center);
    if file.stage.can_cancel() {
        actions = actions.push(command("Cancel", WorkspaceLook::Command, Some(Message::CancelImport(file.id.clone()))));
    }
    row![icon!("audio", 17), details, actions]
        .align_y(Center)
        .spacing(8)
        .into()
}

// The queue may still hold the immediate transcript when History retained only audio. Name the scope of each retention claim explicitly.
fn queue_stage(stage: &str) -> &str {
    match stage {
        "Completed · transcript and audio retained" => "Completed · History: transcript and audio",
        "Completed · transcript retained" => "Completed · History: transcript only",
        "Completed · audio only" => "Completed · History: audio only",
        "Completed · text available for this session only" => {
            "Completed · Transcript available this session only · Not kept in History"
        }
        _ => stage,
    }
}

pub fn imports(app: &App) -> Element<'_, Message> {
    let tools = row![
        named_action_button(
            crate::workspace::IMPORT_FILES_ID,
            crate::workspace::standard_button_widget("Add audio files", WorkspaceLook::Primary, false),
            Some(Message::Workspace(Action::ImportFiles))
        ),
        named_action_button(
            crate::workspace::IMPORT_FOLDER_ID,
            crate::workspace::standard_button_widget("Add folder", WorkspaceLook::Command, false),
            Some(Message::ImportFolder)
        ),
        command(
            "View imports in History",
            WorkspaceLook::Command,
            Some(Message::ShowHistory(HistoryFilter::Imports))
        )
    ]
    .spacing(8)
    .wrap();
    let setup = card(column![
        row![column![eyebrow("AUDIO TO TEXT"), strong("Import recordings", 19.)].width(Fill), icon!("upload", 20)].align_y(Center),
        muted("Choose local recordings or a folder. For 3GP phone videos, only the audio is transcribed. Folders are scanned recursively."),
        tools,
    ].spacing(12));
    let mut jobs = Column::new().width(Fill).spacing(8);
    let mut count = app.import_queue.jobs.len();
    let active: HashSet<_> = app.import_queue.jobs.iter().map(|file| file.id.as_str()).collect();
    for file in &app.import_queue.jobs {
        jobs = jobs.push(divider()).push(active_import_row_with_style(
            file,
            app.import_queue.speaker_model_available,
            app.progress_bar_style(),
        ));
    }
    for (id, name, stage) in &app.queue {
        if id.starts_with("take-") || active.contains(id.as_str())
            || !["Completed", "Pending", "Cancelled", "Damaged"].iter().any(|prefix| stage.starts_with(*prefix))
        {
            continue;
        }
        count += 1;
        let action = if stage.starts_with("Completed") {
            command(
                "Open result",
                WorkspaceLook::Command,
                (stage != "Completed · no retained result")
                    .then(|| Message::OpenQueued(id.clone())),
            )
        } else if stage.starts_with("Pending") || stage.starts_with("Cancelled") {
            command(
                "Retry",
                WorkspaceLook::Command,
                Some(Message::Retry(id.clone())),
            )
        } else {
            space().width(0).into()
        };
        let description = column![
            strong(name.as_str(), 15.).wrapping(text::Wrapping::WordOrGlyph),
            muted(queue_stage(stage)).size(13)
        ]
        .width(Fill)
        .spacing(4);
        jobs = jobs.push(divider()).push(
            row![
                icon!("audio", 17),
                description,
                action
            ]
            .align_y(Center)
            .spacing(8),
        );
    }
    if count == 0 {
        jobs = jobs.push(muted(
            "No files in the import queue. Add a file or folder to begin.",
        ));
    }
    let remaining = app.workspace.imports_remaining;
    let status = if remaining == 0 && !active.is_empty() {
        "Cancelling…".to_owned()
    } else if remaining == 0 {
        "Ready".to_owned()
    } else {
        format!("{remaining} remaining")
    };
    let queue = card(column![row![strong("Import queue", 19.).width(Fill), chip(status)].align_y(Center)]
        .extend((remaining > 0).then(|| muted(queue_eta_text(&app.import_queue)).size(12).into()))
        .push(jobs)
        .spacing(12));
    let mut sections = column![
        page("Imports", "Transcribe files and folders while you keep recording."),
        setup,
        queue,
    ];
    // A mixed folder may contain thousands of unrelated files. Show every reason without constructing a widget for every path on each UI update.
    const PER_PAGE: usize = 10;
    let mut pages = app.skipped_imports.chunks(PER_PAGE);
    if !app.skipped_imports.is_empty() {
        let last = pages.len() - 1;
        let current = app.skipped_import_page.min(last);
        let mut skipped = column![strong(format!("Skipped files ({})", app.skipped_imports.len()), 18.)].spacing(8);
        for reason in pages.nth(current).unwrap_or_default() {
            skipped = skipped.push(muted(reason.as_str()).wrapping(text::Wrapping::WordOrGlyph));
        }
        if last > 0 {
            skipped = skipped.push(row![
                command("Previous", WorkspaceLook::Command, current.checked_sub(1).map(Message::SkippedImportPage)),
                muted(format!("Page {} of {}", current + 1, last + 1)),
                command("Next", WorkspaceLook::Command, (current < last).then_some(Message::SkippedImportPage(current + 1))),
            ].align_y(Center).spacing(8));
        }
        sections = sections.push(card(skipped));
    }
    document(
        IMPORT_JOBS,
        sections.push(muted(
                "Imports read the original file in place. History keeps the transcript only when text retention is on."
            )
            .size(12)),
    )
}

/// Reveal no transcript or preview before the user explicitly opens a result.
pub fn session_results<'a>(
    results: &'a [(String, String)],
    notes: &'a [utterlane_controller::service::NoteResult],
) -> Element<'a, Message> {
    let mut list = column![eyebrow("THIS SESSION"), strong("Completed takes", 19.)].spacing(8);
    let mut has_session_rows = false;
    for (id, title) in results.iter().filter(|(id, _)| !id.starts_with("take-notes-")) {
        has_session_rows = true;
        list = list.push(divider()).push(
            row![
                strong(title.as_str(), 15.)
                    .wrapping(text::Wrapping::WordOrGlyph)
                    .width(Fill),
                command(
                    "Open result",
                    WorkspaceLook::Command,
                    Some(Message::OpenQueued(id.clone()))
                )
            ]
            .spacing(8)
            .align_y(Center),
        );
    }
    if !has_session_rows && notes.is_empty() {
        list = list.push(muted("No session results are available."));
    }
    let mut content = column![page(
        "Session results",
        "Session-only transcripts remain available until you quit. Opening a result does not add it to History."
    )];
    if !notes.is_empty() {
        let mut deliveries = column![strong("Notes results", 19.)].spacing(8);
        for note in notes {
            deliveries = deliveries.push(divider()).push(row![
                column![
                    strong(note.title.as_str(), 15.).wrapping(text::Wrapping::WordOrGlyph),
                    muted(note_status(note)).size(13),
                ].width(Fill).spacing(4),
                command("Open Notes result", WorkspaceLook::Command, Some(Message::OpenNote(note.id.clone()))),
            ].spacing(8).align_y(Center).wrap());
        }
        content = content.push(card(deliveries));
    }
    if has_session_rows || notes.is_empty() {
        content = content.push(card(list));
    }
    document(
        "session-results",
        content.push(command("Back to workspace", WorkspaceLook::Command, Some(Message::SessionResults(false)))),
    )
}

fn note_status(note: &utterlane_controller::service::NoteResult) -> &'static str {
    use utterlane_desktop::notes::DeliveryState;
    if note.busy {
        return "Delivery pending · checking destination";
    }
    match note.state {
        DeliveryState::Pending => "Delivery pending",
        DeliveryState::Confirmed => "Delivery confirmed",
        DeliveryState::Uncertain => "Delivery uncertain",
    }
}

pub fn note_detail<'a>(note: &'a utterlane_controller::service::NoteResult, entry: &'a str, confirming_discard: bool) -> Element<'a, Message> {
    let header = row![
        column![eyebrow("NOTES RESULT"), strong(note.title.as_str(), 24.).wrapping(text::Wrapping::WordOrGlyph)]
            .width(Fill),
        command("Close", WorkspaceLook::Command, Some(Message::CloseDetail)),
    ].spacing(8).align_y(Center);
    let destination = note.destination.as_ref().map_or_else(
        || "No verified destination".into(),
        |path| path.display().to_string(),
    );
    let mut delivery = column![
        strong(note_status(note), 18.),
        muted(format!("Destination: {destination}")).wrapping(text::Wrapping::WordOrGlyph),
    ].spacing(8);
    if let Some(issue) = &note.issue {
        delivery = delivery.push(muted(issue.as_str()).wrapping(text::Wrapping::WordOrGlyph));
    }
    if note.has_staged_entry {
        delivery = delivery.push(muted("The private retry copy remains available across relaunch until delivery is confirmed or the retry copy is explicitly discarded."));
    }
    if note.state == utterlane_desktop::notes::DeliveryState::Confirmed {
        delivery = delivery.push(muted("Confirmation describes the recorded delivery. The entry below comes from the available take text; the notebook is not opened."));
    }
    let can_retry = note.can_retry && !note.busy && !confirming_discard;
    let prepared = column![
        strong("Prepared entry", 18.),
        row![
            command("Copy prepared entry", WorkspaceLook::Primary, Some(Message::CopyNote(note.id.clone()))),
            command("Save as…", WorkspaceLook::Command, Some(Message::SaveNote(note.id.clone()))),
            command(
                "Retry delivery",
                WorkspaceLook::Command,
                can_retry.then(|| Message::RetryNote(note.id.clone())),
            ),
            command(
                "Discard retry…",
                WorkspaceLook::Command,
                can_retry.then(|| Message::ConfirmDiscardNoteRetry(note.id.clone())),
            ),
        ].spacing(8).wrap(),
        crate::workspace::result_transcript(entry).map(Message::Workspace),
    ].spacing(10);
    if confirming_discard {
        delivery = delivery.push(column![
            strong("Discard this Notes retry?", 16.),
            muted("This removes any private retry copy and releases this take’s place in the notebook. The source recording, any separately retained transcript, and the destination stay unchanged. Save the prepared entry first if you need a copy."),
            row![
                named_action_button(
                    "keep-note-retry",
                    button(text("Keep retry")).padding(BUTTON_PADDING).style(WorkspaceLook::Primary.style()),
                    Some(Message::KeepNoteRetry),
                ),
                command("Discard retry", WorkspaceLook::Danger, Some(Message::DiscardNoteRetry(note.id.clone()))),
            ].spacing(8).wrap(),
        ].spacing(8));
    }
    document("note-result", column![header, card(delivery), card(prepared)])
}

pub fn detail(app: &App) -> Element<'_, Message> {
    let Some(d) = &app.detail else {
        return muted("No recording selected.").into();
    };
    let has_text = !d.text.trim().is_empty();
    let has_tracks = !app.audio_tracks.is_empty();
    let has_original = d.original.as_ref().is_some_and(|original| original.available);
    let cleanup_pending = d.audio_cleanup_pending;
    let inventory_loaded = app.detail_audio.inventory_loaded;
    let contents = match (has_text, has_tracks || has_original) {
        (true, true) => Some("Transcript and audio"),
        (true, false) if cleanup_pending => Some("Transcript only · audio cleanup pending"),
        (true, false) if inventory_loaded => Some("Transcript only"),
        (false, true) => Some("Audio only"),
        (false, false) if cleanup_pending => Some("Audio cleanup pending"),
        _ => None,
    };
    let can_delete = !d.delivery_fallback
        && !d.queued
        && inventory_loaded
        && app.deleting_history.is_none()
        && app.retranscribing.is_none();
    let mut header = column![
        eyebrow("COMPLETED RESULT"),
        row![
            strong(d.title.as_str(), 24.)
                .width(Fill)
                .wrapping(text::Wrapping::WordOrGlyph),
            named_action_button(
                DELETE_INVOKER,
                crate::workspace::standard_button_widget("Delete…", WorkspaceLook::Command, false),
                can_delete.then(|| Message::ConfirmDeleteTranscript(d.id.clone())),
            ),
            command("Close", WorkspaceLook::Command, Some(Message::CloseDetail))
        ]
        .align_y(Center)
        .spacing(8)
        .wrap(),
        muted(d.info.as_str())
    ]
    .spacing(6);
    if let Some(contents) = contents {
        header = header.push(chip(contents));
    }
    if d.text_pinned {
        header = header.push(chip("Transcript pinned"));
    }
    if d.audio_pinned {
        header = header.push(chip("Audio pinned"));
    }
    if cleanup_pending {
        header = header.push(chip("Audio cleanup pending"));
    }
    let mut transcript_heading = row![strong("Transcript", 18.)].spacing(8).align_y(Center);
    if d.text_pinned {
        transcript_heading = transcript_heading.push(chip("Pinned"));
    }
    let mut transcript = column![transcript_heading].spacing(10);
    if !d.versions.is_empty() {
        let mut versions = row![muted("Versions")].spacing(6).align_y(Center);
        for version in &d.versions {
            let mut label = version.label.clone();
            if version.text_pinned {
                label.push_str(" · pinned");
            }
            if version.id == d.transcript_id {
                versions = versions.push(chip(format!("{label} · shown")));
            } else {
                versions = versions.push(named_action_button(
                    format!("open-version-{}", version.id),
                    crate::workspace::standard_button_widget(label, WorkspaceLook::Command, false),
                    (!d.queued && !d.delivery_fallback && app.deleting_history.is_none()).then(|| {
                        Message::OpenTranscriptVersion {
                            id: d.id.clone(),
                            transcript_id: version.id.clone(),
                        }
                    }),
                ));
            }
        }
        transcript = transcript.push(versions.wrap());
    }
    if has_text {
        transcript = transcript
            .push(crate::workspace::result_transcript(&d.text).map(Message::Workspace));
    } else {
        transcript = transcript.push(muted("No transcript text is available to copy, export or label."));
    }
    let can_pin_transcript = has_text
        && d.can_pin_transcript
        && !d.queued
        && !d.delivery_fallback
        && !d.session_only
        && app.deleting_history.is_none();
    let mut transcript_actions = row![
        command(
            "Copy transcript",
            WorkspaceLook::Primary,
            has_text.then_some(Message::CopyDetail)
        ),
        command(
            "Save as…",
            WorkspaceLook::Command,
            has_text.then_some(Message::SaveDetail)
        ),
    ]
    .spacing(8);
    if d.can_pin_transcript || d.text_pinned {
        transcript_actions = transcript_actions.push(named_action_button(
            "pin-history-transcript",
            crate::workspace::standard_button_widget(
                if d.text_pinned { "Unpin transcript" } else { "Pin transcript" },
                WorkspaceLook::Command,
                false,
            ),
            can_pin_transcript.then(|| Message::SetHistoryPin {
                id: d.id.clone(),
                transcript_id: d.transcript_id.clone(),
                target: HistoryPinTarget::Transcript,
                pinned: !d.text_pinned,
            }),
        ));
    }
    if has_tracks && d.can_pin_transcript {
        let both_pinned = d.text_pinned && d.audio_pinned;
        transcript_actions = transcript_actions.push(named_action_button(
            "pin-history-both",
            crate::workspace::standard_button_widget(
                if both_pinned { "Unpin both" } else { "Pin both" },
                WorkspaceLook::Command,
                false,
            ),
            (can_pin_transcript && inventory_loaded).then(|| Message::SetHistoryPin {
                id: d.id.clone(),
                transcript_id: d.transcript_id.clone(),
                target: HistoryPinTarget::Both,
                pinned: !both_pinned,
            }),
        ));
    }
    transcript = transcript.push(transcript_actions.wrap());
    if app.deleting_history.as_ref() == Some(&d.id) {
        transcript = transcript.push(muted("Deleting from History…"));
    }

    if !d.queued && !d.delivery_fallback && !d.session_only && d.can_retranscribe {
        let source_available = has_tracks || has_original;
        let can_start = source_available
            && inventory_loaded
            && app.deleting_history.is_none()
            && app.retranscribing.is_none();
        let mut retranscribe = column![
            divider(),
            strong("Re-transcribe", 15.),
            muted("Creates a new linked transcript version. Every existing version stays available. To use another model, choose it in Settings → Models, then select the current model."),
        ]
        .spacing(8);
        if app.retranscribing.as_deref() == Some(&d.id) {
            retranscribe = retranscribe.push(muted(
                "Re-transcription in progress. Existing transcript versions stay available.",
            ));
        } else if !source_available {
            retranscribe = retranscribe.push(muted(
                "The retained audio or original file is unavailable for re-transcription.",
            ));
        } else if !inventory_loaded {
            retranscribe = retranscribe.push(muted("Checking retained audio for re-transcription."));
        } else if app.retranscribing.is_some() {
            retranscribe = retranscribe.push(muted(
                "Another recording is being re-transcribed. Existing versions stay available.",
            ));
        } else {
            let mut choices = row![].spacing(8);
            choices = choices.push(named_action_button(
                "retranscribe-original",
                crate::workspace::standard_button_widget(
                    format!("With original model: {}", d.original_model),
                    WorkspaceLook::Command,
                    false,
                ),
                can_start.then(|| Message::RetranscribeRecording {
                    id: d.id.clone(),
                    transcript_id: d.transcript_id.clone(),
                    use_current_model: false,
                }),
            ));
            if let Some(current) = d
                .current_model
                .as_deref()
                .filter(|current| *current != d.original_model)
            {
                choices = choices.push(named_action_button(
                    "retranscribe-current",
                    crate::workspace::standard_button_widget(
                        format!("With current model: {current}"),
                        WorkspaceLook::Command,
                        false,
                    ),
                    can_start.then(|| Message::RetranscribeRecording {
                        id: d.id.clone(),
                        transcript_id: d.transcript_id.clone(),
                        use_current_model: true,
                    }),
                ));
            }
            retranscribe = retranscribe.push(choices.wrap());
        }
        transcript = transcript.push(retranscribe);
    }

    if !has_text && d.can_retry_archive {
        let ready = app.session_results.iter().any(|(id, _)| id == &d.id);
        let (label, action) = if ready {
            ("Open session transcript", Message::OpenQueued(d.id.clone()))
        } else {
            ("Transcribe retained audio for this session", Message::RecoverArchived(d.id.clone()))
        };
        transcript = transcript.push(command(
            label,
            WorkspaceLook::Command,
            Some(action),
        ));
    }

    if d.delivery_fallback {
        return document("transcript-detail", column![header, card(transcript)]);
    }

    let mut audio_heading = row![
        strong(if d.original.is_some() { "Original audio file" } else { "Audio" }, 18.)
    ]
    .spacing(8)
    .align_y(Center);
    if d.audio_pinned {
        audio_heading = audio_heading.push(chip("Pinned"));
    }
    let mut audio = column![audio_heading].spacing(8);
    if has_tracks {
        let can_pin_audio = !d.queued
            && !d.delivery_fallback
            && !d.session_only
            && app.deleting_history.is_none();
        audio = audio.push(
            row![named_action_button(
                "pin-history-audio",
                crate::workspace::standard_button_widget(
                    if d.audio_pinned { "Unpin audio" } else { "Pin audio" },
                    WorkspaceLook::Command,
                    false,
                ),
                can_pin_audio.then(|| Message::SetHistoryPin {
                    id: d.id.clone(),
                    transcript_id: d.transcript_id.clone(),
                    target: HistoryPinTarget::Audio,
                    pinned: !d.audio_pinned,
                }),
            )]
            .spacing(8)
            .wrap(),
        );
    }
    if let Some(original) = &d.original {
        audio = audio.push(crate::workspace::original_path(&original.display_path).map(Message::Workspace));
        if original.reference.path().to_str().is_none() {
            audio = audio.push(muted("Some filename characters could not be displayed exactly. Open original uses the exact verified path."));
        }
        audio = if original.available {
            let path = original.reference.path();
            let label = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
            audio.push(player(app, Source::Imported, label, None))
                .push(command("Open original", WorkspaceLook::Command, Some(Message::OpenOriginal(d.id.clone()))))
        } else {
            audio.push(muted("The original file is missing, changed, or cannot be verified. This is its last known path."))
        };
        if !app.detail_audio.original_notice.is_empty() {
            audio = audio.push(muted(&app.detail_audio.original_notice));
        }
    }
    if has_tracks {
        let metadata = &app.detail_audio.metadata;
        if let Some(primary) = metadata.iter().find(|source| source.ordinal == 0)
            && !app.audio_tracks.iter().any(|(track, _)| *track == 0)
        {
            audio = audio.push(muted(format!("Primary recognition source: {} · audio unavailable", primary.label)));
        }
        for &(track,format) in &app.audio_tracks {
            let source = metadata.iter().find(|source| source.ordinal == track);
            let label = source.map(|source| source.label.clone()).unwrap_or_else(|| format!("Track {} · source name unavailable", u32::from(track) + 1));
            let role = if track == 0 && source.is_some() { "Primary recognition source" } else { "Playback source" };
            audio = audio.push(divider())
                .push(chip(role))
                .push(player(app, Source::Track(track), label, source.and_then(|source| source.duration)))
                .push(command(
                    format!("Save {}…", format.extension().to_ascii_uppercase()),
                    WorkspaceLook::Command,
                    Some(Message::SaveTrack(d.id.clone(), track)),
                ));
        }
        if app.audio_tracks.len() > 1 {
            let duration = app.audio_tracks.iter().try_fold(std::time::Duration::ZERO, |latest, (ordinal, _)| {
                let source = metadata.iter().find(|source| source.ordinal == *ordinal)?;
                Some(latest.max(source.offset.checked_add(source.duration?)?))
            });
            audio = audio.push(divider())
                .push(player(app, Source::All, "All sources".into(), duration));
            if duration.is_none() {
                audio = audio.push(muted("Complete timing was not saved for every track. Playback checks the sources when opened."));
            }
        }
    } else if d.original.is_none() && !cleanup_pending {
        audio = audio.push(muted(if inventory_loaded { "No audio tracks are available for this result." } else { "Checking for retained audio…" }));
    }
    if cleanup_pending {
        audio = audio
            .push(divider())
            .push(muted("Audio removal is still pending. Delete the recording to finish removing the remaining files."));
        if can_delete {
            audio = audio.push(command(
                "Delete remaining audio…",
                WorkspaceLook::Danger,
                Some(Message::ConfirmDeleteTranscript(d.id.clone())),
            ));
        }
    }
    if !app.detail_audio.notice.is_empty() {
        audio = audio.push(muted(app.detail_audio.notice.as_str()));
    }
    let busy = app.labeling.as_ref() == Some(&d.transcript_id);
    let temporary = d.session_only;
    let can_label = has_text
        && !temporary
        && app.has_speaker_model()
        && app.labeling.is_none()
        && app.deleting_history.is_none();
    let mut speakers = column![
        strong("Speaker estimates", 18.),
        muted(if temporary && app.speaker_labels.is_empty() {
            "Optional speaker labels for this import stay in this session only."
        } else if temporary {
            "Speaker estimates for this import stay in this session only. The plain transcript above is unchanged."
        } else if !has_text {
            "Speaker labeling requires a transcript."
        } else if busy {
            "Labeling speakers. The original transcript is available above."
        } else if !app.has_speaker_model() {
            "Choose an optional speaker model to label the original wording."
        } else if app.labeling.is_some() {
            "Another recording is being labeled."
        } else {
            "Optional labels leave the original wording unchanged."
        }),
        row![
            command(
                if busy {
                    "Labeling speakers…"
                } else {
                    "Label speakers"
                },
                WorkspaceLook::Command,
                can_label.then(|| Message::LabelSpeakers(d.transcript_id.clone()))
            ),
            named_action_button(
                "detail-speaker-settings",
                crate::workspace::standard_button_widget("Speaker model…", WorkspaceLook::Command, false),
                Some(Message::Workspace(Action::SettingsSection("Models", "detail-speaker-settings")))
            )
        ]
        .spacing(8)
        .wrap(),
    ]
    .spacing(10);
    for segment in &app.speaker_labels {
        let speaker = segment
            .speaker
            .map_or_else(|| "Unknown speaker".into(), |n| format!("Speaker {n}"));
        let seconds = segment.start_ms / 1000;
        speakers = speakers
            .push(divider())
            .push(chip(format!(
                "{speaker} · {}:{:02}",
                seconds / 60,
                seconds % 60
            )))
            .push(text(&segment.text).size(14));
    }
    document(
        "transcript-detail",
        column![header, card(transcript), card(audio), card(speakers)],
    )
}

pub fn delete_confirmation(dialog: &DeleteDialog) -> Element<'_, Message> {
    let panel = match dialog.stage {
        DeleteDialogStage::Choices => {
            let mut choices = column![].spacing(8);
            for &scope in &dialog.choices {
                let label = format!("{}…", delete_scope_label(scope, dialog.transcript_count));
                choices = choices.push(named_action_button(
                    delete_scope_choice_id(scope),
                    crate::workspace::standard_button_widget(label, WorkspaceLook::Command, false),
                    Some(Message::ChooseDeleteScope(scope)),
                ));
            }
            card(column![
                row![
                    strong("Delete from History", 19.).width(Fill),
                    command("Close", WorkspaceLook::Command, Some(Message::CancelDeleteTranscript)),
                ].spacing(8).align_y(Center),
                muted("Choose what to remove. This action cannot be undone. Other versions, retained assets, original import files and copies saved elsewhere are kept."),
                choices,
                command("Cancel", WorkspaceLook::Command, Some(Message::CancelDeleteTranscript)),
            ].spacing(12))
        }
        DeleteDialogStage::Confirm(scope) => {
            let count = dialog.transcript_count;
            let (title, explanation, confirm, keep): (String, String, String, String) = match scope {
                HistoryDeleteScope::Audio => (
                    "Delete this audio recording?".into(),
                    "This permanently removes the retained audio tracks. The transcript versions, speaker labels, original import files and copies saved elsewhere are kept.".into(),
                    "Delete audio".into(),
                    "Keep audio".into(),
                ),
                HistoryDeleteScope::Transcript => (
                    "Delete this transcript?".into(),
                    if count > 1 {
                        "This permanently removes the selected transcript and its speaker labels. Other transcript versions, retained audio, original import files and copies saved elsewhere are kept.".into()
                    } else {
                        "This permanently removes the saved transcript and its speaker labels. Retained audio, original import files and copies saved elsewhere are kept.".into()
                    },
                    "Delete transcript".into(),
                    "Keep transcript".into(),
                ),
                HistoryDeleteScope::AllTranscripts => (
                    format!("Delete all {count} linked transcripts?"),
                    "This permanently removes every transcript version for this recording, including originals and versions made with other models, plus their speaker labels. Retained audio, original import files and copies saved elsewhere are kept.".into(),
                    "Delete all transcripts".into(),
                    "Keep transcripts".into(),
                ),
                HistoryDeleteScope::AudioAndTranscript => (
                    "Delete the audio recording and this transcript?".into(),
                    "This permanently removes the retained audio and the selected transcript with its speaker labels. Other transcript versions, original import files and copies saved elsewhere are kept.".into(),
                    "Delete audio and transcript".into(),
                    "Keep audio and transcript".into(),
                ),
                HistoryDeleteScope::AudioAndAllTranscripts => (
                    format!("Delete the audio and all {count} linked transcripts?"),
                    "This permanently removes all retained audio and every transcript version for this recording, including versions made with other models, plus their speaker labels. Original import files and copies saved elsewhere are kept.".into(),
                    "Delete audio and all transcripts".into(),
                    "Keep audio and transcripts".into(),
                ),
            };
            card(column![
                row![
                    strong(title, 19.).width(Fill),
                    command("Close", WorkspaceLook::Command, Some(Message::CancelDeleteTranscript)),
                ].spacing(8).align_y(Center),
                muted(explanation),
                row![
                    named_action_button(
                        DELETE_KEEP,
                        crate::workspace::standard_button_widget(keep, WorkspaceLook::Primary, false),
                        Some(Message::CancelDeleteTranscript),
                    ),
                    command(
                        confirm,
                        WorkspaceLook::Danger,
                        Some(Message::DeleteHistory {
                            id: dialog.id.clone(),
                            transcript_id: dialog.transcript_id.clone(),
                            scope,
                        }),
                    ),
                ].spacing(8).wrap(),
            ].spacing(12))
        }
    };
    container(container(panel).max_width(580).width(Fill))
        .padding(15)
        .center(Fill)
        .id(DELETE_SCOPE)
        .style(|_| container::Style::default().background(Color::from_rgba(0., 0., 0., 0.38)))
        .into()
}

fn player(app: &App, source: Source, label: String, hint: Option<std::time::Duration>) -> Element<'static, Message> {
    use std::time::Duration;
    let active = app.detail_audio.snapshot().filter(|(selection, _)| *selection == source).map(|(_, snapshot)| snapshot);
    let source_info = app.detail_audio.source_info(source);
    let source_failed = source_info.as_ref().is_some_and(|track| track.error.is_some());
    let opening = app.detail_audio.opening(source);
    let duration = active.as_ref().map(|state| state.duration).filter(|time| !time.is_zero())
        .or_else(|| source_info.as_ref().and_then(|track| track.duration))
        .or(hint.filter(|_| !source_failed));
    let position = active.as_ref().map_or(Duration::ZERO, |state| state.position);
    let playing = active.as_ref().is_some_and(|state| matches!(state.status, PlaybackStatus::Playing | PlaybackStatus::Buffering));
    let busy = active.as_ref().is_some_and(|state| matches!(state.status, PlaybackStatus::Loading | PlaybackStatus::Buffering));
    let mut body = column![
        strong(label, 15.),
        row![
            command(if playing { "Pause" } else { "Play" }, WorkspaceLook::Primary, Some(Message::DetailAudio(
                if playing { AudioAction::Pause } else { AudioAction::Play(source) },
            ))),
            command("Stop", WorkspaceLook::Command, (opening || active.is_some()).then_some(Message::DetailAudio(AudioAction::Stop))),
            muted(format!("{} / {}", playback_time(position), duration.map_or_else(|| "—".into(), playback_time))),
        ].align_y(Center).spacing(8).wrap(),
    ].spacing(6);
    if let Some(duration) = duration.filter(|time| !time.is_zero()) {
        body = body.push(iced::widget::slider(
            0.0..=duration.as_secs_f64(), position.as_secs_f64().min(duration.as_secs_f64()),
            move |value| Message::DetailAudio(AudioAction::Seek(source, value)),
        ).step(0.01)).push(row![
            command("Back 10 s", WorkspaceLook::Command, (position > Duration::ZERO).then(|| {
                Message::DetailAudio(AudioAction::Seek(source, position.saturating_sub(Duration::from_secs(10)).as_secs_f64()))
            })),
            command("Forward 10 s", WorkspaceLook::Command, (position < duration).then(|| {
                Message::DetailAudio(AudioAction::Seek(source, position.saturating_add(Duration::from_secs(10)).min(duration).as_secs_f64()))
            })),
        ].spacing(8).wrap());
    } else if active.is_none() {
        body = body.push(muted("Play to load the duration and seek bar."));
    }
    if busy {
        body = body.push(muted("Preparing playback…"));
    }
    if let Some(error) = source_info.as_ref().and_then(|track| track.error.as_ref()) {
        body = body.push(muted(error.clone()));
    }
    if let Some(error) = active.and_then(|state| state.error) {
        body = body.push(muted(error.to_string()));
    }
    body.into()
}

fn playback_time(time: std::time::Duration) -> String {
    let seconds = time.as_secs();
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}
