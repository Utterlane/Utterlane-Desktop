use super::*;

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
    s.active = true;
    assert!(s.record_enabled());
    assert!(!s.mode_enabled());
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
    let mut stats = WritingStatistics {
        writing_words: 360,
        writing_takes: 3,
        timed_words: 200,
        recorded_seconds: 60.,
        live_takes: 5,
        imports: 1,
        unavailable: 0,
    };
    assert_eq!(statistics::pace_and_savings(&stats), Some((200, 4)));
    stats.recorded_seconds = 600.;
    assert_eq!(statistics::pace_and_savings(&stats), Some((20, 0)));
}

#[test]
fn missing_timing_does_not_invent_a_writing_rate_or_savings() {
    let mut stats = WritingStatistics {
        timed_words: 77,
        writing_words: 99,
        ..Default::default()
    };
    for seconds in [0., -3., f64::NAN, f64::INFINITY] {
        stats.recorded_seconds = seconds;
        assert_eq!(statistics::pace_and_savings(&stats), None);
    }
    stats.recorded_seconds = 3.;
    stats.timed_words = 0;
    assert_eq!(statistics::pace_and_savings(&stats), None);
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
