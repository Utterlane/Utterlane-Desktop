use super::artwork::{self, Glyph};
use super::controls::{activate, body, command, covered, heading, hinted_button, line, workspace_action_button};
use super::style::{Colors, Look, semibold, surface};
use super::{
    Action, CONTENT_SCOPE, DISCARD_WARNING_ID, DRAWER_SCOPE, Layout, NOTICE_ID, Page,
    RAIL_BUTTON_ID, SKIP_BUTTON_ID, ViewState, message_area,
};
use iced::widget::{
    Column, button, column, container, mouse_area, opaque, responsive, row,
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
        let caption = text(if current { format!("✓ {label}") } else { label.to_owned() })
            .wrapping(text::Wrapping::WordOrGlyph).size(14);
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
    let item = button(contents)
        .width(Fill)
        .height(if compact { iced::Length::Fixed(38.) } else { iced::Length::Shrink })
        .padding([7, 11])
        .style(Look::Nav(current).style());
    if compact {
        let name = if current { format!("{label} · Current page") } else { label.to_owned() };
        let id = matches!(&action, Action::Settings).then_some(super::SETTINGS_BUTTON_ID);
        hinted_button(id, item, Some(action), name, tooltip::Position::Right, c)
    } else {
        workspace_action_button(item, Some(action), c.blue)
    }
}

fn sidebar(s: &ViewState, l: Layout, c: Colors) -> Element<'_, Action> {
    let compact = l.sidebar == 66.;
    let interior = responsive(move |bounds| {
        let skip = if compact {
            hinted_button(
                Some(SKIP_BUTTON_ID),
                button(Glyph::Arrow.icon(17., c.blue)).padding(7).style(Look::Link.style()),
                Some(Action::SkipWorkspace),
                "Skip to workspace (Ctrl+F6)", tooltip::Position::Right, c,
            )
        } else {
            super::named_action_button(
                SKIP_BUTTON_ID,
                super::standard_button_widget("Skip to workspace", Look::Link, true),
                Some(Action::SkipWorkspace),
            )
        };
        let mut nav = column![skip].spacing(2).width(Fill);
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
        let quit = hinted_button(
            Some(super::QUIT_BUTTON_ID),
            button(Glyph::Logoff.icon(17., c.ink))
                .padding(5)
                .style(Look::Link.style()),
            Some(Action::Quit),
            "Quit Utterlane", tooltip::Position::Top, c,
        );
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
        if bounds.height < 520. {
            scrollable(nav.push(space().height(20)).push(footer).padding(padding))
                .id("workspace-navigation-scroll")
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
    .id(DRAWER_SCOPE)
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
    hinted_button(
        None,
        button(glyph.icon(18., color))
            .padding(6)
            .style(Look::Link.style()),
        action,
        label, tooltip::Position::Bottom, c,
    )
}

fn toolbar(s: &ViewState, l: Layout, c: Colors) -> Element<'_, Action> {
    let rail = hinted_button(
        Some(RAIL_BUTTON_ID),
        button(Glyph::Rail.icon(18., c.blue)).padding(6).style(Look::Link.style()),
        Some(Action::ToggleRail),
        "Toggle sidebar", tooltip::Position::Bottom, c,
    );
    let mut tools = row![]
        .spacing(if l.narrow { 8. } else { 12. })
        .align_y(Center);
    if l.narrow {
        tools = tools.push(icon_tool(Glyph::Arrow, "Skip to workspace (Ctrl+F6)", Some(Action::SkipWorkspace), c));
    }
    tools = tools.push(rail);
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

pub(crate) fn update_banner_accessible_name(
    action: &str,
    component: crate::update_center::UpdateComponent,
    version: &str,
) -> String {
    use crate::update_center::UpdateComponent;
    let component_name = match component {
        UpdateComponent::App => "Utterlane Desktop",
        UpdateComponent::Engine => "CrispASR engine",
    };
    format!("{action} {component_name} update {version}")
}

fn update_banner(
    version: Option<String>,
    label: &'static str,
    component: crate::update_center::UpdateComponent,
    c: Colors,
    gap: f32,
) -> Element<'static, Action> {
    let Some(version) = version else {
        return space().height(0).into();
    };
    use crate::update_center::UpdateComponent;
    let (review_id, dismiss_id) = match component {
        UpdateComponent::App => (
            crate::update_center_view::UPDATE_BANNER_APP_REVIEW_ID,
            crate::update_center_view::UPDATE_BANNER_APP_DISMISS_ID,
        ),
        UpdateComponent::Engine => (
            crate::update_center_view::UPDATE_BANNER_ENGINE_REVIEW_ID,
            crate::update_center_view::UPDATE_BANNER_ENGINE_DISMISS_ID,
        ),
    };
    let review = hinted_button(
        Some(review_id),
        crate::workspace::standard_button_widget("Review update", Look::Command, false),
        Some(Action::ReviewUpdate),
        update_banner_accessible_name("Review", component, &version),
        tooltip::Position::Bottom,
        c,
    );
    let dismiss = hinted_button(
        Some(dismiss_id),
        crate::workspace::standard_button_widget("Dismiss", Look::Command, false),
        Some(Action::DismissUpdateBanner(component)),
        update_banner_accessible_name("Dismiss", component, &version),
        tooltip::Position::Bottom,
        c,
    );
    let panel = container(row![text(format!("{label} update available: {version}")).size(14), space().width(Fill), review, dismiss].spacing(8).align_y(Center).wrap())
        .width(Fill)
        .padding([9, 13])
        .style(surface(c.tint, c.on_tint, c.outline, 8., 1.));
    container(panel).padding(Padding::ZERO.bottom(gap)).width(Fill).into()
}

fn update_banner_slot(s: &ViewState, c: Colors, gap: f32) -> Element<'static, Action> {
    let app = update_banner(
        s.update_banners.app_version.clone(),
        "Utterlane Desktop",
        crate::update_center::UpdateComponent::App,
        c,
        gap,
    );
    let engine = update_banner(
        s.update_banners.engine_version.clone(),
        "CrispASR engine",
        crate::update_center::UpdateComponent::Engine,
        c,
        gap,
    );
    container(Column::from_vec(vec![app, engine]).width(Fill))
        .id(crate::update_center_view::UPDATE_BANNER_SLOT_ID)
        .width(Fill)
        .into()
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
    let gap = if l.narrow { 17. } else { 23. };
    let title: Element<M> = if fills_viewport {
        space().height(0).into()
    } else {
        container(page_head(s, c).map(map)).padding(Padding::ZERO.bottom(gap)).into()
    };
    let notice_after_body = s.page == Page::Statistics && !fills_viewport;
    let notice: Element<M> = if s.notice.is_empty() {
        space().height(0).into()
    } else {
        let panel = message_area(
            NOTICE_ID,
            container(text(&s.notice).size(14))
                .width(Fill)
                .padding([9, 13])
                .style(surface(c.tint, c.on_tint, c.outline, 8., 1.)),
            |id, pointer| Action::OpenMessageMenu(id, pointer),
        )
        .map(map);
        let padding = if notice_after_body { Padding::ZERO.top(gap) } else { Padding::ZERO.bottom(gap) };
        container(panel).padding(padding).width(Fill).into()
    };
    // Keep an explicit zero-height slot for absent notices and update banners. Reconciliation must never give a notice the page's widget state or vice versa.
    let banners = update_banner_slot(s, c, gap).map(map);
    let sections = if notice_after_body {
        vec![banners, title, body, notice]
    } else {
        vec![banners, title, notice, body]
    };
    let content = Column::from_vec(sections).width(Fill);
    // Keep the viewport, and therefore its scroll position, across live updates.
    let viewport: Element<M> = if fills_viewport {
        content.height(Fill).into()
    } else {
        let content = container(content.padding([inset_y, l.inset]))
            .max_width(1390)
            .width(Fill);
        scrollable(container(content).center_x(Fill))
            .id(super::DOCUMENT_SCROLL_ID)
            .width(Fill)
            .height(Fill)
            .into()
    };
    let viewport = container(viewport).id(CONTENT_SCOPE).width(Fill).height(Fill);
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
    let warning: Element<M> = s.discard_warning.as_ref().map_or_else(
        || space().height(0).into(),
        |warning| {
            message_area(
                DISCARD_WARNING_ID,
                container(text(warning).size(14).color(c.warning))
                    .width(Fill)
                    .padding([9, 13]),
                |id, pointer| Action::OpenMessageMenu(id, pointer),
            )
            .map(map)
        },
    );
    let pane = Column::from_vec(vec![toolbar(s, l, c).map(map), warning, page])
        .width(Fill).height(Fill);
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
