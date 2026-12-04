use super::artwork::{self, Glyph};
use super::controls::{activate, body, command, covered, heading, hint, line, workspace_action_button};
use super::style::{Colors, Look, semibold, surface};
use super::{Action, Layout, Page, ViewState};
use iced::widget::{
    Column, button, column, container, keyed_column, mouse_area, opaque, responsive, row,
    scrollable, space, stack, text, themer, tooltip,
};
use iced::{Center, Color, Element, Fill, Padding};

fn destinations(page: Page) -> Glyph {
    match page {
        Page::Home => Glyph::Home,
        Page::History => Glyph::History,
        Page::Imports => Glyph::Folder,
        Page::Statistics => Glyph::Statistics,
        Page::Guide => Glyph::Guide,
    }
}

fn nav_item(
    label: &'static str,
    glyph: Glyph,
    action: Action,
    current: bool,
    compact: bool,
    c: Colors,
) -> Element<'static, Action> {
    let icon = glyph.icon(17., if current { c.blue } else { c.ink });
    let contents: Element<_> = if compact {
        container(icon).center(Fill).into()
    } else {
        let caption = text(label).size(14);
        row![
            icon,
            if current {
                caption.font(semibold())
            } else {
                caption
            }
        ]
        .align_y(Center)
        .spacing(11)
        .into()
    };
    let item = workspace_action_button(
        button(contents)
            .width(Fill)
            .height(38)
            .padding([7, 11])
            .style(Look::Nav(current).style()),
        Some(action),
        c.blue,
    );
    if compact {
        hint(item, label, tooltip::Position::Right, c)
    } else {
        item
    }
}

fn sidebar(s: &ViewState, l: Layout, c: Colors) -> Element<'_, Action> {
    let compact = l.sidebar == 66.;
    let interior = responsive(move |bounds| {
        let mut nav = Column::new().spacing(2).width(Fill);
        if !l.drawer {
            let brand = activate(
                button(artwork::brand(compact || s.width <= 880., c.dark))
                    .padding(0)
                    .style(Look::Link.style()),
                Some(Action::Navigate(Page::Home)),
                c.blue,
            );
            nav = nav
                .push(if compact {
                    container(brand).center_x(Fill)
                } else {
                    container(brand).padding([0, 6])
                })
                .push(space().height(24));
        }
        if !compact {
            nav = nav.push(container(heading("WORKSPACE", 10, c.muted)).padding([4, 12]));
        }
        for dest in [Page::Home, Page::History, Page::Imports, Page::Statistics] {
            nav = nav.push(nav_item(
                dest.title(),
                destinations(dest),
                Action::Navigate(dest),
                s.page == dest,
                compact,
                c,
            ));
        }
        let local = container(space())
            .width(10)
            .height(10)
            .style(surface(c.local, c.ink, c.local, 5., 0.));
        let status: Element<_> = if compact {
            container(local).center_x(Fill).padding([4, 0]).into()
        } else {
            row![local, heading("Local workspace", 12, c.ink)]
                .spacing(7)
                .align_y(Center)
                .padding([4, 3])
                .into()
        };
        let quit = super::named_action_button(
            super::QUIT_BUTTON_ID,
            button(Glyph::Logoff.icon(17., c.ink))
                .padding(5)
                .style(Look::Link.style()),
            Some(Action::Quit),
        );
        let quit = hint(quit, "Quit Utterlane", tooltip::Position::Top, c);
        let footer = column![
            nav_item(
                "Settings",
                Glyph::Settings,
                Action::Settings,
                false,
                compact,
                c
            ),
            nav_item(
                "Getting started",
                Glyph::Guide,
                Action::Navigate(Page::Guide),
                s.page == Page::Guide,
                compact,
                c
            ),
            space().height(9),
            line(c),
            space().height(9),
            row![status, space().width(Fill), quit].align_y(Center),
        ]
        .spacing(2);
        let top = if l.drawer {
            16.
        } else if compact {
            22.
        } else {
            28.
        };
        let horizontal = if compact { 7. } else { 14. };
        let padding = Padding {
            top,
            right: horizontal,
            bottom: 16.,
            left: horizontal,
        };
        // Preserve access to the footer even on a short window instead of overflowing a fixed-height column.
        if bounds.height < 475. {
            scrollable(nav.push(space().height(20)).push(footer).padding(padding))
                .width(Fill)
                .height(Fill)
                .into()
        } else {
            nav.push(space().height(Fill))
                .push(footer)
                .height(Fill)
                .padding(padding)
                .into()
        }
    });
    container(row![
        interior,
        container(space())
            .width(1)
            .height(Fill)
            .style(surface(c.line, c.ink, c.line, 0., 0.))
    ])
    .width(l.sidebar)
    .height(Fill)
    .style(surface(c.paper, c.ink, c.line, 0., 0.))
    .into()
}

fn icon_tool(
    glyph: Glyph,
    label: &'static str,
    action: Option<Action>,
    c: Colors,
) -> Element<'static, Action> {
    let color = if action.is_some() { c.blue } else { c.muted };
    let tool = activate(
        button(glyph.icon(18., color))
            .padding(6)
            .style(Look::Link.style()),
        action,
        c.blue,
    );
    hint(tool, label, tooltip::Position::Bottom, c)
}

fn toolbar(s: &ViewState, l: Layout, c: Colors) -> Element<'_, Action> {
    let rail = icon_tool(Glyph::Rail, "Toggle sidebar", Some(Action::ToggleRail), c);
    let mut tools = row![rail]
        .spacing(if l.narrow { 8. } else { 12. })
        .align_y(Center);
    if s.width >= 440. {
        tools = tools
            .push(
                container(space())
                    .width(1)
                    .height(14)
                    .style(surface(c.line, c.ink, c.line, 0., 0.)),
            )
            .push(text("Utterlane").size(12).color(c.muted))
            .push(text("/").size(12).color(c.muted));
    }
    tools = tools
        .push(heading(s.page.title(), 12, c.ink))
        .push(space().width(Fill));
    tools = if s.width >= 400. {
        tools.push(command("Show HUD", Glyph::Hud, Some(Action::Hud), c))
    } else {
        tools.push(icon_tool(Glyph::Hud, "Show HUD", Some(Action::Hud), c))
    };
    let tray = icon_tool(
        Glyph::Monitor,
        if s.can_tray {
            "Minimize to tray"
        } else {
            "System tray unavailable"
        },
        s.can_tray.then_some(Action::Tray),
        c,
    );
    let bar = container(tools.push(tray).width(Fill))
        .width(Fill)
        .center_y(51)
        .padding([0., l.inset])
        .style(surface(c.paper, c.ink, c.line, 0., 0.));
    column![bar, line(c)].height(52).into()
}

fn page_head(s: &ViewState, c: Colors) -> Element<'_, Action> {
    let heading_size = (s.width * 0.028).clamp(30., 42.);
    let titles = column![
        heading(s.page.title(), heading_size, c.ink),
        body(s.page.description(), c.muted)
    ]
    .spacing(4);
    if s.page != Page::Home {
        return titles.into();
    }
    let import = command(
        "Import audio",
        Glyph::Upload,
        Some(Action::Navigate(Page::Imports)),
        c,
    );
    if s.width < 380. {
        column![titles, import].spacing(8).into()
    } else {
        row![container(titles).width(Fill), import]
            .align_y(Center)
            .spacing(8)
            .into()
    }
}

/// Shrinking document bodies receive a title and scroll viewport. A filling body (e.g. History with its own scrolling list) owns its content heading and receives a finite viewport below the toolbar.
pub fn shell<'a, M: Clone + 'a>(
    s: &'a ViewState,
    body: Element<'a, M>,
    map: fn(Action) -> M,
    dark: bool,
) -> Element<'a, M> {
    let c = Colors::new(dark);
    let l = s.layout();
    let inset_y = if l.narrow {
        20.
    } else {
        (s.width * 0.025).clamp(22., 38.)
    };
    let fills_viewport = body.as_widget().size_hint().height.is_fill();
    let mut content = Column::new()
        .spacing(if l.narrow { 17. } else { 23. })
        .width(Fill);
    if !fills_viewport {
        content = content.push(page_head(s, c).map(map));
    }
    if !s.notice.is_empty() {
        content = content.push(
            container(text(&s.notice).size(14))
                .width(Fill)
                .padding([9, 13])
                .style(surface(c.tint, c.on_tint, c.outline, 8., 1.)),
        );
    }
    // Keep scroll position across live updates, but never open the next destination halfway down the previous page.
    let viewport: Element<M> = if fills_viewport {
        content.push(body).height(Fill).into()
    } else {
        let content = container(content.push(body).padding([inset_y, l.inset]))
            .max_width(1390)
            .width(Fill);
        scrollable(container(content).center_x(Fill))
            .id("workspace-document")
            .width(Fill)
            .height(Fill)
            .into()
    };
    let viewport = keyed_column([(s.page, viewport)]).width(Fill).height(Fill);
    let page: Element<M> = if l.drawer {
        let backdrop = mouse_area(container(space()).width(Fill).height(Fill).style(surface(
            Color::from_rgba8(16, 36, 63, 0.2),
            c.ink,
            c.line,
            0.,
            0.,
        )))
        .on_press(map(Action::ToggleRail));
        stack![
            covered(viewport.into()),
            opaque(backdrop),
            opaque(sidebar(s, l, c).map(map))
        ]
        .width(Fill)
        .height(Fill)
        .into()
    } else if l.narrow {
        // Preserve the same Stack base when opening and dismissing the drawer.
        stack![viewport].width(Fill).height(Fill).into()
    } else {
        viewport.into()
    };
    let mut pane = column![toolbar(s, l, c).map(map)].width(Fill).height(Fill);
    if let Some(warning) = &s.discard_warning {
        pane = pane.push(container(text(warning).size(14).color(c.warning))
            .width(Fill)
            .padding([9, 13]));
    }
    let pane = pane.push(page);
    let root: Element<M> = if l.sidebar > 0. && !l.drawer {
        row![sidebar(s, l, c).map(map), pane]
            .width(Fill)
            .height(Fill)
            .into()
    } else {
        pane.into()
    };
    themer(
        Some(super::theme(dark)),
        container(root)
            .width(Fill)
            .height(Fill)
            // The window theme already clears to c.bg; another full-window quad adds work to every damaged region.
            .style(move |_| container::Style::default().color(c.ink)),
    )
    .into()
}
