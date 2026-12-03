use super::*;

#[test]
fn capture_reveal_skips_hover_delay_and_hover_reveals_after_115_milliseconds() {
    let now = Instant::now();
    let mut s = State::default();
    s.linger_until = now;
    s.current = Some(s.frame(false, 1., 0., true));

    // A settled hover still holds the dot briefly before expanding.
    assert!(s.wants_collapsed(now, true, false, false));
    s.hover_since = Some(now);
    assert!(s.wants_collapsed(
        now + HOVER_DELAY - Duration::from_millis(1),
        true,
        false,
        false
    ));
    assert!(!s.wants_collapsed(now + HOVER_DELAY, true, false, false));

    // Recording-start reveal bypasses the hover hold entirely.
    assert!(!s.wants_collapsed(now, true, false, true));
}

#[test]
fn capture_reveal_event_expands_an_existing_collapsed_hud() {
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()),
        tray: false,
        shortcuts: false,
        help: false,
    });
    let id = window::Id::unique();
    app.hud = Some(id);
    app.hud_state.ready = true;
    app.hud_state.linger_until = Instant::now();
    app.hud_state.current = Some(app.hud_state.frame(false, 1., 0., true));

    let _ = app.hud_event(id, Event::CaptureReveal);

    assert!(app.hud_state.current.is_some_and(|f| !f.collapsed));
}

#[test]
fn dot_and_transient_captions_share_the_compact_bar_center_on_a_negative_monitor() {
    let mut state = State::default();
    state.area = Some(Rectangle {
        x: -1280.,
        y: 40.,
        width: 1280.,
        height: 760.,
    });
    state.anchor = Some(Point::new(-430., 440.));
    let blank = state.frame(false, 1., 0., false);
    let caption = state.frame(false, 1., 48., false);
    let dot = state.frame(false, 1., 0., true);
    assert_eq!(
        blank.rect,
        Rectangle {
            x: -630.,
            y: 420.,
            width: 400.,
            height: 40.
        }
    );
    assert_eq!(caption.rect.y, blank.rect.y);
    assert_eq!(caption.rect.height, 88.);
    assert_eq!(dot.rect.center(), blank.rect.center());
    assert_eq!(dot.rect.size(), Size::new(28., 28.));
}

#[test]
fn tiny_work_area_clamps_the_zoom_and_preserves_independent_lecture_size() {
    let mut s = State::default();
    assert_eq!(s.frame(true, 1., 0., false).rect.width, 540.);
    s.bars[1] = Size::new(620., 80.);
    s.area = Some(Rectangle {
        x: -200.,
        y: -320.,
        width: 200.,
        height: 180.,
    });
    s.anchor = Some(Point::new(3000., 1300.));
    let small = s.frame(true, 3., 95., false);
    assert!(small.scale < 1.);
    assert!(small.rect.x >= -200. && small.rect.x + small.rect.width <= 0.01);
    assert!(small.rect.y >= -320. && small.rect.y + small.rect.height <= -139.99);
    s.area = None;
    assert_eq!(
        s.frame(true, 1., 0., false).rect.size(),
        Size::new(620., 80.)
    );
    assert_eq!(s.frame(false, 1., 0., false).rect.width, 400.);
}

#[test]
fn collapse_waits_for_hover_focus_and_gestures_and_never_hides_an_active_take() {
    let now = Instant::now();
    let mut s = State::default();
    s.linger_until = now;
    assert!(s.should_collapse(now, true, false));
    for (preference, busy) in [(false, false), (true, true)] {
        assert!(!s.should_collapse(now, preference, busy));
    }
    s.hover_since = Some(now);
    assert!(!s.should_collapse(now + Duration::from_secs(1), true, false));
    s.hover_since = None;
    s.keyboard = true;
    assert!(!s.should_collapse(now, true, false));
    s.keyboard = false;
    s.gesture = Some(Gesture::Move);
    assert!(!s.should_collapse(now, true, false));
}

#[test]
fn real_hud_grip_and_stop_are_separate_tab_stops_and_caption_layout_measures_wrapped_lines() {
    use iced::advanced::{
        Layout, Shell, clipboard, layout, renderer,
        widget::{Operation, Tree, operation},
    };
    use iced::{Event as IcedEvent, Font, Pixels, Renderer};
    use keyboard::{
        Key, Location, Modifiers,
        key::{Code, Named, Physical},
    };

    // A file cannot be a workspace directory. No controller starts, and the returned window-open task is never executed.
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()),
        tray: false,
        shortcuts: false,
        help: false,
    });
    assert!(app.runtime.is_none());
    let id = window::Id::unique();
    app.hud = Some(id);
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    let mut heights = vec![];
    for words in [
        "", // The controller owns the input, but no samples have arrived yet.
        "Short.",
        "Long caption with enough words to wrap to more than two lines at the narrowest bar. "
            .repeat(5)
            .as_str(),
    ] {
        let _ = app.service_event(crate::app::Update::Capture {
            mode: if words.is_empty() {
                "Lecture"
            } else {
                "Dictation"
            }
            .into(),
            active: !words.is_empty(),
            can_stop: true,
            can_start: false,
            can_edit_notes: false,
            status: "Opening Lecture sources".into(),
        });
        app.caption = words.to_owned();
        let size = Size::new(260., 130.);
        let bounds = Rectangle::with_size(size);
        let mut ui = view(&app);
        let mut tree = Tree::new(ui.as_widget());
        let node =
            ui.as_widget_mut()
                .layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
        let mut send = |event: &IcedEvent,
                        operation: Option<Box<dyn Operation>>,
                        cursor: mouse::Cursor| {
            if let Some(mut op) = operation {
                loop {
                    ui.as_widget_mut()
                        .operate(&mut tree, Layout::new(&node), &renderer, &mut *op);
                    if let operation::Outcome::Chain(next) = op.finish() {
                        op = next;
                    } else {
                        break;
                    }
                }
            }
            let mut messages = vec![];
            ui.as_widget_mut().update(
                &mut tree,
                event,
                Layout::new(&node),
                cursor,
                &renderer,
                &mut clipboard::Null,
                &mut Shell::new(&mut messages),
                &bounds,
            );
            messages
        };
        let redraw = IcedEvent::Window(window::Event::RedrawRequested(iced::time::Instant::now()));
        let redraw_messages = send(&redraw, None, mouse::Cursor::Unavailable);
        if !words.is_empty() {
            heights.push(
                redraw_messages
                    .into_iter()
                    .find_map(|msg| match msg {
                        Message::HudEvent(_, Event::Output(h)) => Some(h),
                        _ => None,
                    })
                    .expect("measured caption"),
            );
        }
        let enter = IcedEvent::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::Enter),
            modified_key: Key::Named(Named::Enter),
            physical_key: Physical::Code(Code::Enter),
            location: Location::Standard,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        });
        assert!(matches!(
            send(
                &enter,
                Some(Box::new(operation::focusable::focus(GRIP.into()))),
                mouse::Cursor::Unavailable
            )
            .as_slice(),
            [Message::HudEvent(_, Event::Reveal)]
        ));
        assert!(matches!(
            send(
                &enter,
                Some(Box::new(operation::focusable::focus_next())),
                mouse::Cursor::Unavailable
            )
            .as_slice(),
            [Message::HudStop]
        ));
        let press = IcedEvent::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        assert!(matches!(
            send(
                &press,
                None,
                mouse::Cursor::Available(Point::new(259., 129.))
            )
            .as_slice(),
            [Message::HudEvent(
                _,
                Event::StartResize(window::Direction::SouthEast)
            )]
        ));
        // Exercise normal drawing under both palettes without creating any OS window.
        for dark in [false, true] {
            let mut canvas = Renderer::new(Font::DEFAULT, Pixels(15.));
            ui.as_widget().draw(
                &tree,
                &mut canvas,
                &theme(dark),
                &renderer::Style::default(),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &bounds,
            );
        }
    }
    assert!(
        heights[0] < heights[1] && heights[1] - heights[0] <= 22.,
        "one or two caption lines: {heights:?}"
    );
}
