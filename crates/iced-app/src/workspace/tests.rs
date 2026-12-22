use super::*;

#[test]
fn workspace_skip_scope_contains_content_but_is_unreachable_behind_the_drawer() {
    use iced::advanced::{Layout, layout::Limits, widget::{Id, Operation, Tree, operation}};
    use iced::{Font, Pixels, Renderer, Size};
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    for (width, expanded, covered) in [(360., false, false), (360., true, true), (641., false, false), (1101., false, false)] {
        let state = ViewState { width, expanded, can_start: true, ..Default::default() };
        let mut view = view(&state, None, false);
        let mut tree = Tree::new(view.as_widget());
        let node = view.as_widget_mut().layout(
            &mut tree, &renderer, &Limits::new(Size::ZERO, Size::new(width, 720.)),
        );
        let mut count = operation::scope(Id::from(CONTENT_SCOPE), operation::focusable::count());
        view.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut operation::black_box(&mut count));
        assert!(matches!(count.finish(), operation::Outcome::Some(result)
            if (result.total == 0) == covered && result.focused.is_none()));
    }
}

#[test]
fn update_banners_fill_fixed_slots_and_keep_guide_focus_both_themes() {
    use iced::advanced::{Layout, layout::Limits, widget::{Id, Operation, Tree, operation}};
    use iced::{color, Font, Pixels, Renderer, Size};
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    let limits = Limits::new(Size::ZERO, Size::new(1200., 720.));
    let state = |banners| ViewState {
        page: Page::Guide,
        update_banners: banners,
        ..Default::default()
    };
    let initial_state = state(crate::update_center::BannerDisplay::default());
    let mut initial = view(&initial_state, None, false);
    let mut tree = Tree::new(initial.as_widget());
    let node = initial.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let target = Id::from(GUIDE_HEADING_ID);
    let mut focus = operation::focusable::focus(target.clone());
    initial.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut focus);
    for banners in [
        crate::update_center::BannerDisplay {
            app_version: Some("0.52.0".into()),
            engine_version: None,
        },
        crate::update_center::BannerDisplay {
            app_version: Some("0.52.0".into()),
            engine_version: Some("CrispASR 2.0".into()),
        },
        crate::update_center::BannerDisplay {
            app_version: None,
            engine_version: Some("CrispASR 2.0".into()),
        },
        crate::update_center::BannerDisplay::default(),
    ] {
        let state = state(banners.clone());
        let mut updated = view(&state, None, false);
        tree.diff(updated.as_widget());
        let node = updated.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let mut focus = operation::focusable::is_focused(target.clone());
        updated.as_widget_mut().operate(
            &mut tree,
            Layout::new(&node),
            &renderer,
            &mut operation::black_box(&mut focus),
        );
        assert!(
            matches!(focus.finish(), operation::Outcome::Some(true)),
            "banner change disturbed focus for {banners:?}"
        );
        let words = crate::surfaces::surface_words(
            view(&state, None, false).map(crate::app::Message::Workspace),
        );
        assert_eq!(
            words.iter().any(|word| word.contains("Utterlane Desktop update available: 0.52.0")),
            banners.app_version.is_some()
        );
        assert_eq!(
            words.iter().any(|word| word.contains("CrispASR engine update available: CrispASR 2.0")),
            banners.engine_version.is_some()
        );
        if banners.app_version.is_some() || banners.engine_version.is_some() {
            assert!(words.iter().any(|word| word == "Review update"));
            assert!(words.iter().any(|word| word == "Dismiss"));
        }
    }
    for dark in [false, true] {
        let colors = Colors::new(dark);
        let (tint, on_tint) = if dark {
            (color!(0x233954), color!(0xD6E5FF))
        } else {
            (color!(0xEAF1FF), color!(0x233E61))
        };
        assert_eq!((colors.tint, colors.on_tint), (tint, on_tint));
        let state = state(crate::update_center::BannerDisplay {
            app_version: Some("0.52.0".into()),
            engine_version: Some("CrispASR 2.0".into()),
        });
        let words = crate::surfaces::surface_words(
            view(&state, None, dark).map(crate::app::Message::Workspace),
        );
        assert!(words.iter().any(|word| word == "Review update"));
        assert_eq!(words.iter().filter(|word| *word == "Dismiss").count(), 2);
    }
}

#[test]
fn update_banners_expose_component_version_accessible_names_in_both_themes() {
    use crate::update_center::UpdateComponent;
    use crate::workspace::chrome::update_banner_accessible_name;
    use iced::advanced::{
        Layout,
        layout::Limits,
        widget::{Id, Operation, Tree, operation},
    };
    use iced::{Font, Pixels, Rectangle, Renderer, Size};
    assert_eq!(
        update_banner_accessible_name("Review", UpdateComponent::App, "0.52.0"),
        "Review Utterlane Desktop update 0.52.0"
    );
    assert_eq!(
        update_banner_accessible_name("Dismiss", UpdateComponent::App, "0.52.0"),
        "Dismiss Utterlane Desktop update 0.52.0"
    );
    assert_eq!(
        update_banner_accessible_name("Review", UpdateComponent::Engine, "CrispASR 2.0"),
        "Review CrispASR engine update CrispASR 2.0"
    );
    assert_eq!(
        update_banner_accessible_name("Dismiss", UpdateComponent::Engine, "CrispASR 2.0"),
        "Dismiss CrispASR engine update CrispASR 2.0"
    );
    let banners = crate::update_center::BannerDisplay {
        app_version: Some("0.52.0".into()),
        engine_version: Some("CrispASR 2.0".into()),
    };
    let state = ViewState {
        update_banners: banners,
        ..Default::default()
    };
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    let limits = Limits::new(Size::ZERO, Size::new(1200., 720.));
    for dark in [false, true] {
        let mut element = view(&state, None, dark).map(crate::app::Message::Workspace);
        let mut tree = Tree::new(element.as_widget());
        let node = element.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let words = crate::surfaces::surface_words(
            view(&state, None, dark).map(crate::app::Message::Workspace),
        );
        assert_eq!(
            words.iter().filter(|word| *word == "Review update").count(),
            2,
            "visible labels stay concise in dark = {dark}: {words:?}"
        );
        assert_eq!(
            words.iter().filter(|word| *word == "Dismiss").count(),
            2,
            "visible labels stay concise in dark = {dark}: {words:?}"
        );
        let names = [
            update_banner_accessible_name("Review", UpdateComponent::App, "0.52.0"),
            update_banner_accessible_name("Dismiss", UpdateComponent::App, "0.52.0"),
            update_banner_accessible_name("Review", UpdateComponent::Engine, "CrispASR 2.0"),
            update_banner_accessible_name("Dismiss", UpdateComponent::Engine, "CrispASR 2.0"),
        ];
        for name in &names {
            assert!(
                name.contains("Utterlane Desktop") && name.contains("0.52.0")
                    || name.contains("CrispASR engine") && name.contains("CrispASR 2.0"),
                "accessible name must include component and version: {name}"
            );
        }
        assert_eq!(
            names.iter().collect::<std::collections::BTreeSet<_>>().len(),
            4,
            "every banner action has a distinct accessible name"
        );
        // Every banner action is keyboard-focusable and reveals its attached
        // tooltip/accessible-name overlay in both schemes.
        for id in [
            crate::update_center_view::UPDATE_BANNER_APP_REVIEW_ID,
            crate::update_center_view::UPDATE_BANNER_APP_DISMISS_ID,
            crate::update_center_view::UPDATE_BANNER_ENGINE_REVIEW_ID,
            crate::update_center_view::UPDATE_BANNER_ENGINE_DISMISS_ID,
        ] {
            let mut op: Box<dyn Operation> = Box::new(operation::focusable::focus(Id::from(id)));
            loop {
                element.as_widget_mut().operate(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    &mut *op,
                );
                match op.finish() {
                    operation::Outcome::Chain(next) => op = next,
                    _ => break,
                }
            }
            let redraw = iced::Event::Window(iced::window::Event::RedrawRequested(
                iced::time::Instant::now(),
            ));
            let mut messages = Vec::new();
            let mut shell = iced::advanced::Shell::new(&mut messages);
            element.as_widget_mut().update(
                &mut tree,
                &redraw,
                Layout::new(&node),
                iced::advanced::mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::with_size(Size::new(1200., 720.)),
            );
            assert!(
                element.as_widget_mut().overlay(
                    &mut tree,
                    Layout::new(&node),
                    &renderer,
                    &Rectangle::with_size(Size::new(1200., 720.)),
                    iced::Vector::ZERO,
                ).is_some(),
                "focused banner action {id} must reveal its accessible tooltip (dark = {dark})"
            );
        }
    }
}

#[test]
fn background_notice_keeps_the_focused_guide_heading() {
    use iced::advanced::{Layout, layout::Limits, widget::{Id, Operation, Tree, operation}};
    use iced::{Font, Pixels, Renderer, Size};
    let before = ViewState { page: Page::Guide, ..Default::default() };
    let after = ViewState { page: Page::Guide, notice: "Background result is available".into(), ..Default::default() };
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    let limits = Limits::new(Size::ZERO, Size::new(1200., 720.));
    let mut initial = view(&before, None, false);
    let mut tree = Tree::new(initial.as_widget());
    let node = initial.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let target = Id::from(GUIDE_HEADING_ID);
    let mut focus = operation::focusable::focus(target.clone());
    initial.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut focus);

    let mut updated = view(&after, None, false);
    tree.diff(updated.as_widget());
    let node = updated.as_widget_mut().layout(&mut tree, &renderer, &limits);
    let mut focus = operation::focusable::is_focused(target);
    updated.as_widget_mut().operate(&mut tree, Layout::new(&node), &renderer, &mut operation::black_box(&mut focus));
    assert!(matches!(focus.finish(), operation::Outcome::Some(true)));
}

#[test]
fn narrow_drawer_removes_covered_record_button_from_widget_traversal() {
    use iced::advanced::{
        Layout,
        layout::Limits,
        widget::{Id, Operation, Tree},
    };
    use iced::{Font, Pixels, Rectangle, Renderer, Size};
    struct Labels(Vec<String>);
    impl Operation for Labels {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
            visit(self);
        }
        fn text(&mut self, _: Option<&Id>, _: Rectangle, content: &str) {
            self.0.push(content.into());
        }
    }
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    let mut s = ViewState {
        width: 480.,
        can_start: true,
        ..Default::default()
    };
    for open in [false, true] {
        s.expanded = open;
        let mut view = view(&s, None, false);
        let mut tree = Tree::new(view.as_widget());
        let node = view.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &Limits::new(Size::ZERO, Size::new(480., 720.)),
        );
        let mut labels = Labels(Vec::new());
        view.as_widget_mut()
            .operate(&mut tree, Layout::new(&node), &renderer, &mut labels);
        assert_eq!(labels.0.iter().any(|l| l == "Start recording"), !open);
        assert_eq!(labels.0.iter().any(|l| l == "Getting started"), open);
    }
}

#[test]
fn native_bodies_let_shell_own_scroll_even_when_the_guide_or_home_is_long() {
    let mut s = ViewState::default();
    for width in [360., 640., 641., 880., 1100., 1280.] {
        s.width = width;
        for destination in [Page::Home, Page::Statistics, Page::Guide] {
            s.page = destination;
            for dark in [false, true] {
                assert!(
                    !page(&s, dark).as_widget().size_hint().height.is_fill(),
                    "{destination:?} at {width} unexpectedly claimed the host viewport"
                );
            }
        }
    }
}

#[test]
fn breakpoints_and_manual_toggles_preserve_content_space() {
    // The flag reverses the width-dependent default, so an untouched window reflows without a resize handler guessing what the user last clicked.
    for (width, toggled, sidebar, overlay, modes, stack) in [
        (640., false, 0., false, 3, true),
        (640., true, 205., true, 3, true),
        (641., false, 66., false, 5, false),
        (880., true, 195., false, 3, true),
        (881., false, 190., false, 5, false),
        (1100., true, 66., false, 5, false),
        (1101., false, 222., false, 5, false),
    ] {
        let layout = Layout::new(width, toggled);
        assert_eq!(
            (
                layout.sidebar,
                layout.drawer,
                layout.mode_columns,
                layout.stack_dashboard
            ),
            (sidebar, overlay, modes, stack)
        );
    }
}

#[test]
fn stop_stays_available_if_start_becomes_unavailable_during_capture() {
    let mut s = ViewState::default();
    assert!(!s.record_enabled());
    s.can_stop = true; // The input can be released before its first confirmed frame.
    assert!(s.record_enabled());
    assert!(s.live_switch_block_reason("Meeting").is_none());
    assert!(
        s.live_switch_block_reason("Lecture")
            .is_some_and(|reason| reason.contains("Stop recording first"))
    );
    s.mode = "Lecture".into();
    assert!(s.live_switch_block_reason("Dictation").is_some());
}

#[test]
fn another_active_take_does_not_disable_copy_of_a_completed_home_result() {
    let mut s = ViewState::default();
    s.home_text = "Partial words".into();
    assert!(!s.can_copy_home());
    s.home_finished = true;
    s.active = true;
    assert!(s.can_copy_home());
    s.home_text.clear();
    assert!(!s.can_copy_home());
}

#[test]
fn file_only_guide_back_returns_to_the_step_that_offered_the_shortcut() {
    let mut guide = Guide::default();
    guide.go_to(7);
    guide.go_to(8);
    guide.back();
    assert_eq!(guide.step(), 7);
    guide.back();
    assert_eq!(guide.step(), 0);
    guide.go_to(99);
    assert_eq!(guide.step(), 0);
}

#[test]
fn writing_pace_pairs_words_only_with_their_own_positive_duration() {
    let mut stats = utterlane_desktop::statistics::Counts {
        writing_words: 360,
        writing_takes: 3,
        timed_words: 200,
        recorded_seconds: 60.,
        live_takes: 5,
        imports: 1,
        timed_takes: 2,
    };
    assert_eq!(stats.pace_and_savings(), Some((200, 4)));
    stats.recorded_seconds = 600.;
    assert_eq!(stats.pace_and_savings(), Some((20, 0)));
}

#[test]
fn missing_timing_does_not_invent_a_writing_rate_or_savings() {
    let mut stats = utterlane_desktop::statistics::Counts {
        timed_words: 77,
        writing_words: 99,
        ..Default::default()
    };
    for seconds in [0., -3., f64::NAN, f64::INFINITY] {
        stats.recorded_seconds = seconds;
        assert_eq!(stats.pace_and_savings(), None);
    }
    stats.recorded_seconds = 3.;
    stats.timed_words = 0;
    assert_eq!(stats.pace_and_savings(), None);
}

#[test]
fn statistics_view_keeps_measured_session_history_and_examples_distinct_in_both_themes() {
    use iced::advanced::{
        Layout,
        layout::Limits,
        widget::{Id, Operation, Tree},
    };
    use iced::{Font, Pixels, Rectangle, Renderer, Size};
    use utterlane_desktop::statistics::{Activity, Kind, Period, today};

    #[derive(Default)]
    struct VisibleText(Vec<String>);
    impl Operation for VisibleText {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn Operation)) {
            visit(self);
        }
        fn text(&mut self, _: Option<&Id>, _: Rectangle, content: &str) {
            self.0.push(content.into());
        }
    }
    let mut session = Activity::default();
    session.record(Some(today()), Kind::Writing, 81, Some(60.));
    let mut history = Activity::default();
    history.record(Some(today()), Kind::Writing, 17, None);
    let mut state = ViewState {
        width: 360.,
        page: Page::Statistics,
        statistics: Some(WritingStatistics {
            session: session.into(),
            retained: history.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    for dark in [false, true] {
        for source in [
            statistics::Source::Session,
            statistics::Source::History,
            statistics::Source::Examples,
        ] {
            state.statistics_filters = statistics::Filters {
                source,
                period: Period::Week,
            };
            let mut view = page(&state, dark);
            let mut tree = Tree::new(view.as_widget());
            let node = view.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &Limits::new(Size::ZERO, Size::new(332., 3000.)),
            );
            let mut labels = VisibleText::default();
            view.as_widget_mut()
                .operate(&mut tree, Layout::new(&node), &renderer, &mut labels);
            let has = |value: &str| labels.0.iter().any(|label| label == value);
            assert_eq!(has("81 wpm"), source == statistics::Source::Session);
            assert_eq!(has("17"), source == statistics::Source::History);
            assert_eq!(
                labels
                    .0
                    .iter()
                    .any(|s| s.contains("Fictional daily totals")),
                source == statistics::Source::Examples
            );
        }
    }
}

#[test]
fn blue_harmony_primary_pairs_include_the_dark_on_primary_color() {
    use iced::color;
    let dark = theme(true);
    assert_eq!(dark.extended_palette().primary.base.color, color!(0xA4C7FF));
    assert_eq!(dark.extended_palette().primary.base.text, color!(0x082957));
    assert_eq!(
        theme(false).extended_palette().primary.base.text,
        iced::Color::WHITE
    );
}

mod message_menu {
    #[cfg(test)]
    mod tests {
        use iced::advanced::{
            Layout, layout, mouse,
            renderer::{Headless, Style},
            widget::Tree,
        };
        use iced::{Color, Element, Font, Pixels, Rectangle, Renderer, Size};

        /// Both menu states must use the Blue Harmony paper, ink and accent in
        /// both schemes; an invisible popover or chip would fail these reads.
        fn at(pixels: &[u8], x: usize, y: usize) -> &[u8] {
            let start = (y * 240 + x) * 4;
            &pixels[start..start + 3]
        }

        #[test]
        fn the_message_menu_and_copied_chip_paint_in_both_themes() {
            let paint = |dark: bool, copied: bool| {
                let theme = crate::workspace::theme(dark);
                let mut element: Element<'_, u8> = crate::workspace::message_menu_panel(
                    (!copied).then_some(1u8),
                    None,
                    copied,
                    false,
                    dark,
                );
                let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
                let mut tree = Tree::new(element.as_widget());
                let size = Size::new(240., 120.);
                let node = element.as_widget_mut().layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(Size::ZERO, size),
                );
                element.as_widget().draw(
                    &tree,
                    &mut renderer,
                    &theme,
                    &Style {
                        text_color: theme.palette().text,
                    },
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &Rectangle::with_size(size),
                );
                renderer.screenshot(Size::new(240, 120), 1., Color::BLACK)
            };
            for dark in [false, true] {
                let colors = crate::workspace::style::Colors::new(dark);
                let menu = paint(dark, false);
                let chip = paint(dark, true);
                let rgb = |color: Color| {
                    [color.r, color.g, color.b].map(|value| (value * 255.).round() as u8)
                };
                let paper = rgb(colors.paper);
                assert_eq!(at(&menu, 5, 5), &paper, "menu paper, dark = {dark}");
                assert_eq!(at(&chip, 5, 5), &paper, "chip paper, dark = {dark}");
                assert!(
                    (0..120).any(|y| (0..240).any(|x| at(&menu, x, y) != &paper)),
                    "menu command ink, dark = {dark}"
                );
                let success = rgb(colors.local);
                assert!(
                    (0..120).any(|y| (0..240).any(|x| at(&chip, x, y) == &success)),
                    "copied accent, dark = {dark}"
                );
            }
        }
    }
}
