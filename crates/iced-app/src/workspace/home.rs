use super::artwork::{self, Glyph};
use super::controls::{activate, body, command, heading, hint, line, link, panel, workspace_action_button};
use super::style::{Colors, Look, border, semibold, surface};
use super::{
    Action, HOME_RECORD_ID, Page, ViewState, animated_switch, keyboard_choice,
    named_action_button, transcript,
};
use iced::widget::{Column, Row, button, column, container, row, space, stack, text, tooltip};
use iced::{Center, Color, Degrees, Element, Fill, Length, Padding, color, gradient};

#[derive(Clone, Copy, Default)]
pub(super) struct MeetingSpeakerControls {
    pub on: bool,
    pub one_speaker: bool,
    pub model_ready: bool,
    pub writable: bool,
}

struct Mode {
    name: &'static str,
    glyph: Glyph,
    ready: &'static str,
    description: &'static str,
}

const MODES: [Mode; 5] = [
    Mode {
        name: "Dictation",
        glyph: Glyph::Mic,
        ready: "Ready to dictate.",
        description: "Turn speech into text at your cursor.",
    },
    Mode {
        name: "Notes",
        glyph: Glyph::Note,
        ready: "Ready to take a note.",
        description: "Collect spoken ideas in a Markdown note.",
    },
    Mode {
        name: "Meeting",
        glyph: Glyph::Meeting,
        ready: "Ready for the meeting.",
        description: "Capture a conversation. Speaker labels are optional.",
    },
    Mode {
        name: "Lecture",
        glyph: Glyph::Lecture,
        ready: "Ready to caption.",
        description: "Review your audio routes before capturing a lecture.",
    },
    Mode {
        name: "Agentic",
        glyph: Glyph::Agent,
        ready: "Ready to dictate.",
        description: "Agentic currently uses plain dictation. No agent is contacted.",
    },
];

fn hero(s: &ViewState, c: Colors, meeting: MeetingSpeakerControls) -> Element<'_, Action> {
    let l = s.layout();
    let mode = MODES.iter().find(|m| m.name == s.mode);
    let status = match (s.capture_status.is_empty(), s.active, s.ready_to_capture) {
        (false, _, _) => &s.capture_status,
        (_, true, _) => "Recording",
        (_, false, true) => "Ready on this device",
        _ => "Recording unavailable",
    };
    let title = if s.active {
        "Listening…"
    } else if s.ready_to_capture {
        mode.map_or(s.mode.as_str(), |m| m.ready)
    } else {
        &s.mode
    };
    let dot_color = if s.active {
        color!(0xFFAC97)
    } else if s.ready_to_capture {
        color!(0x78E2BD)
    } else {
        color!(0xABC4D8)
    };
    let readiness = row![
        container(space())
            .width(7)
            .height(7)
            .style(surface(dot_color, c.ink, dot_color, 4., 0.)),
        heading(status, 11, color!(0xC8E8FF))
    ]
    .spacing(8)
    .align_y(Center);
    let mut copy = column![
        readiness,
        heading(
            title,
            if l.narrow {
                31.
            } else {
                (s.width * 0.03).clamp(29., 44.)
            },
            Color::WHITE
        )
    ]
    .spacing(8);
    if let Some(mode) = mode {
        copy = copy.push(body(mode.description, color!(0xD8E7F8)));
    }
    if !s.recognition_status.is_empty() {
        copy = copy.push(text(&s.recognition_status).size(13).color(color!(0xC8E8FF)));
    }
    let icon = if s.can_stop { Glyph::Stop } else { Glyph::Mic };
    let ink = if s.can_stop {
        c.on_recording
    } else {
        color!(0x082957)
    };
    let label = if s.can_stop {
        "Stop recording"
    } else {
        "Start recording"
    };
    let record = named_action_button(
        HOME_RECORD_ID,
        button(
            row![icon.icon(16., ink), text(label).font(semibold()).size(14)]
                .spacing(8)
                .align_y(Center),
        )
        .padding([10, 16])
        .style(Look::Record(s.can_stop).style()),
        s.record_enabled().then_some(if s.can_stop { Action::Stop } else { Action::Start }),
    );
    let mut actions = row![record].align_y(Center).spacing(12);
    if !s.shortcut.trim().is_empty() {
        let mut keys = Row::new().spacing(4);
        for key in s
            .shortcut
            .split('+')
            .map(str::trim)
            .filter(|key| !key.is_empty())
        {
            keys = keys.push(container(text(key).size(11)).padding([2, 5]).style(surface(
                Color::from_rgba(1., 1., 1., 0.07),
                color!(0xEDF6FF),
                Color::from_rgba(1., 1., 1., 0.3),
                4.,
                1.,
            )));
        }
        actions = actions.push(keys);
    }
    let speaker: Option<Element<'_, Action>> = (s.mode == "Meeting").then(|| {
        let toggle = Action::HomeSpeakerLabels(!meeting.on);
        let switch = keyboard_choice(
            animated_switch(meeting.on, meeting.writable, toggle.clone()),
            meeting.writable.then_some(toggle),
        );
        let state = heading(if meeting.on { "On" } else { "Off" }, 11, Color::WHITE);
        let detail: Element<'_, Action> = if meeting.one_speaker {
            text("One speaker (no speaker model)")
                .size(12)
                .color(color!(0xD8E7F8))
                .into()
        } else if meeting.on && meeting.model_ready {
            text("Speaker model ready")
                .size(12)
                .color(color!(0xD8E7F8))
                .into()
        } else if meeting.on {
            row![
                text("Speaker model unavailable")
                    .size(12)
                    .color(color!(0xFFD7A8)),
                workspace_action_button(
                    button(text("Set up speaker model").size(12).color(c.ink))
                        .padding([4, 8])
                        .style(Look::Command.style()),
                    Some(Action::SettingsSection("Models", "home-meeting-speaker-setup")),
                    Color::WHITE,
                ),
            ]
            .spacing(8)
            .align_y(Center)
            .into()
        } else {
            text("Plain transcription only")
                .size(12)
                .color(color!(0xD8E7F8))
                .into()
        };
        row![
            switch,
            column![
                heading("Speaker labels", 13, Color::WHITE),
                row![state, detail].spacing(6).align_y(Center),
            ]
            .spacing(2)
        ]
        .spacing(10)
        .align_y(Center)
        .into()
    });
    let hero_width =
        ((s.width - if l.drawer { 0. } else { l.sidebar }).min(1390.) - 2. * l.inset).max(1.);
    let copy_fraction = if l.narrow {
        1.
    } else if s.width <= 880. {
        0.76
    } else {
        0.65
    };
    let mut action_area = column![actions.wrap()].spacing(10);
    if let Some(speaker) = speaker {
        action_area = action_area.push(speaker);
    }
    let content = container(copy.push(space().height(3)).push(action_area))
        .padding(if l.narrow { [20, 20] } else { [24, 29] })
        .max_width(hero_width * copy_fraction);
    let art = row![
        space().width(Length::FillPortion(if l.narrow { 47 } else { 44 })),
        artwork::landscape()
            .width(Length::FillPortion(if l.narrow { 53 } else { 56 }))
            .height(Fill)
            .opacity(if l.narrow { 0.24_f32 } else { 1.0_f32 }),
    ]
    .width(Fill)
    .height(Fill);
    let layers = stack![container(content).width(Fill)].push_under(art);
    container(layers)
        .width(Fill)
        .style(|_| {
            let gradient = gradient::Linear::new(Degrees(90.))
                .add_stop(0., color!(0x292043))
                .add_stop(0.5, color!(0x1C3051))
                .add_stop(1., color!(0x153349));
            container::Style {
                background: Some(gradient.into()),
                border: border(color!(0x29374D), 19., 1.),
                ..Default::default()
            }
        })
        .into()
}

fn modes(s: &ViewState, c: Colors) -> Element<'_, Action> {
    let l = s.layout();
    let gap = if s.width > 1100. { 9 } else { 6 };
    let mut group = column![
        row![
            column![
                heading("Capture mode", 21, c.ink),
                text(format!("Selected: {}", s.mode)).size(12).color(c.muted),
            ].width(Fill).spacing(3),
            link(
                "Configure modes",
                Action::SettingsSection("Capture modes", "home-capture-settings"),
                c
            )
        ]
        .spacing(8)
        .align_y(Center)
    ]
    .spacing(10);
    for chunk in MODES.chunks(l.mode_columns) {
        let mut tiles = Row::new().spacing(gap);
        for mode in chunk {
            let selected = s.mode == mode.name;
            let contents = row![
                mode.glyph.icon(16., c.blue),
                text(mode.name)
                    .size(if l.narrow { 12 } else { 13 })
                    .font(semibold())
            ]
            .spacing(if l.narrow { 4 } else { 7 })
            .align_y(Center);
            let mut tile = stack![container(contents).width(Fill).center_y(Fill)];
            if selected {
                let dot = container(space())
                    .width(5)
                    .height(5)
                    .style(surface(c.blue, c.ink, c.blue, 3., 0.));
                // The position indicator does not displace the label on short tiles.
                let marker = container(dot).align_right(Fill).padding(Padding {
                    top: 1.,
                    right: 0.,
                    bottom: 0.,
                    left: 0.,
                });
                tile = tile.push(marker);
            }
            let button = button(tile)
                .width(Fill)
                .height(53)
                .padding([6, 7])
                .style(Look::Mode(selected).style());
            let blocked = s.live_switch_block_reason(mode.name);
            let action = blocked.is_none().then(|| Action::Mode(mode.name.into()));
            tiles = tiles.push(hint(
                activate(button, action, c.blue),
                blocked.unwrap_or(mode.description),
                tooltip::Position::Bottom,
                c,
            ));
        }
        for _ in chunk.len()..l.mode_columns {
            tiles = tiles.push(space().width(Fill));
        }
        group = group.push(tiles);
    }
    if let Some(reason) = s.live_switch_block_reason("Lecture") {
        group = group.push(text(reason).size(12).color(c.warning));
    }
    group.into()
}

pub(super) fn recent(s: &ViewState, c: Colors, home: bool) -> Element<'_, Action> {
    let mut header = row![
        heading(
            if home {
                "Recent transcripts"
            } else {
                "Retained transcripts"
            },
            18,
            c.ink
        )
        .width(Fill)
    ]
    .spacing(8)
    .align_y(Center);
    if home {
        header = header.push(link("View history", Action::Navigate(Page::History), c));
    }
    let mut contents = column![header].spacing(10);
    if s.history.is_empty() {
        contents = contents.push(body(
            if s.history_loaded {
                "No retained transcripts yet."
            } else {
                "No retained transcripts to show."
            },
            c.muted,
        ));
    }
    for (id, title, detail) in s
        .history
        .iter()
        .take(if home { 4 } else { s.history.len() })
    {
        let glyph = if id.starts_with("file-") {
            Glyph::Folder
        } else {
            Glyph::Audio
        };
        let preview = column![
            heading(title.as_str(), 14, c.ink).wrapping(text::Wrapping::None),
            text(detail)
                .size(12)
                .color(c.muted)
                .wrapping(text::Wrapping::None)
        ]
        .spacing(3);
        let row = row![
            glyph.icon(17., c.blue),
            container(preview).width(Fill).clip(true),
            Glyph::Chevron.icon(13., c.blue)
        ]
        .align_y(Center)
        .spacing(10);
        let open = activate(
            button(row)
                .padding([9, 1])
                .width(Fill)
                .clip(true)
                .style(Look::Nav(false).style()),
            Some(Action::Open(id.clone())),
            c.blue,
        );
        contents = contents.push(line(c)).push(open);
    }
    panel(contents, s.layout().panel_padding, c)
}

fn setup<'a>(s: &'a ViewState, c: Colors, language: Option<Element<'a, Action>>) -> Element<'a, Action> {
    let mut list = column![heading("Recording settings", 18, c.ink)].spacing(6);
    if let Some(language) = language {
        list = list.push(line(c)).push(language);
    }
    for (label, value, action, glyph) in [
        (
            format!("Audio routes · {}", s.mode),
            s.route_name.as_str(),
            Action::HomeRoutes(s.mode.clone()),
            Glyph::Mic,
        ),
        (
            "Speech model".into(),
            s.model_name.as_str(),
            Action::SettingsSection("Models", "home-models"),
            Glyph::Layers,
        ),
        (
            "Processing".into(),
            "Local engine status",
            Action::SettingsSection("Engine", "home-engine"),
            Glyph::Shield,
        ),
    ] {
        let value = if value.is_empty() {
            "View settings"
        } else {
            value
        };
        let content = row![
            glyph.icon(17., c.blue),
            column![
                text(label).size(11).color(c.muted),
                heading(value, 13, c.ink)
            ]
            .width(Fill),
            Glyph::Chevron.icon(13., c.blue)
        ]
        .spacing(10)
        .align_y(Center);
        list = list.push(line(c)).push(super::controls::workspace_action_button(
            button(content)
                .width(Fill)
                .padding([6, 1])
                .style(Look::Nav(false).style()),
            Some(action),
            c.blue,
        ));
    }
    panel(list, s.layout().panel_padding, c)
}

pub(super) fn home<'a>(
    s: &'a ViewState,
    c: Colors,
    language: Option<Element<'a, Action>>,
    meeting: MeetingSpeakerControls,
) -> Element<'a, Action> {
    let l = s.layout();
    let live_heading = row![
        heading("Live dictation", 18, c.ink).width(Fill),
        command(
            "Copy transcript",
            Glyph::Copy,
            s.can_copy_home().then_some(Action::CopyHome),
            c
        )
    ]
    .align_y(Center)
    .spacing(8);
    let mut live = column![live_heading, transcript::field(&s.home_text, c, s.home_height)].spacing(12);
    if !s.home_status.is_empty() {
        live = live.push(text(&s.home_status).size(12).color(c.muted));
    } else {
        live = live.push(
            text("Dictation started from Home appears here.")
                .size(12)
                .color(c.muted),
        );
    }
    let setup = setup(s, c, language);
    let dashboard: Element<_> = if l.stack_dashboard {
        column![recent(s, c, true), setup].spacing(12).into()
    } else {
        let width = ((s.width - l.sidebar).min(1390.) - 2. * l.inset).max(0.);
        let gap = if s.width <= 1100. { 12. } else { 19. };
        let secondary = ((width - gap) / 2.75).max(228.);
        row![
            container(recent(s, c, true)).width(Fill),
            container(setup).width(secondary)
        ]
        .spacing(gap)
        .into()
    };
    let mut body = Column::new();
    if s.imports_remaining > 0 {
        let remaining = if s.imports_remaining == 1 {
            String::from("1 file remaining")
        } else {
            format!("{} files remaining", s.imports_remaining)
        };
        body = body.push(panel(
            row![
                column![
                    heading("Background transcription", 16, c.ink),
                    text(remaining).size(13).color(c.muted)
                ]
                .spacing(3)
                .width(Fill),
                command("View imports", Glyph::Upload, Some(Action::Navigate(Page::Imports)), c)
            ]
            .spacing(8)
            .align_y(Center)
            .wrap(),
            l.panel_padding,
            c,
        ));
    }
    body.push(hero(s, c, meeting))
        .push(modes(s, c))
        .push(panel(live, l.panel_padding, c))
        .push(dashboard)
        .width(Fill)
        .spacing(if l.narrow { 18 } else { 23 })
        .into()
}
