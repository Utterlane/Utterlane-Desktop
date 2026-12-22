use super::*;
use super::motion::DOT_DELAY;

#[cfg(windows)]
#[test]
fn keyboard_control_requires_a_shown_hud_and_escape_keeps_it_open() {
    use platform_actions::{Intent, PlatformEvent};
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()),
        tray: false, shortcuts: false, startup: false, help: false,
    });
    let enter = |app: &mut App| {
        app.platform_event(PlatformEvent::Action(Intent::KeyboardControl)).units()
    };
    assert_eq!(enter(&mut app), 0);
    let id = window::Id::unique();
    app.hud = Some(id);
    assert_eq!(enter(&mut app), 0, "an allocated but hidden window is not a target");
    app.hud_state.ready = true;
    assert_eq!(app.update(Message::HudKeyboardControl(window::Id::unique())).units(), 0);
    assert!(enter(&mut app) > 0);
    assert_eq!(enter(&mut app), 0, "a repeat must not replace the original focus visit");
    app.capture_generation = Some(42);
    let _ = app.update(Message::Escape(id, Instant::now()));
    let _ = app.update(Message::Escape(id, Instant::now()));
    assert_eq!(app.hud, Some(id));
    assert!(app.discard_confirmation.deadline().is_none(), "Escape queued during focus return must not arm discard");
    assert_eq!(app.update(Message::HudKeyboardControl(id)).units(), 0, "another visit must wait for focus return");
    let visit = app.hud_state.keyboard_visit.clone().unwrap();
    visit.return_focus().unwrap();
    let _ = app.update(Message::HudKeyboardFinished(id, visit, Ok(())));
    assert!(app.update(Message::HudKeyboardControl(id)).units() > 0, "the current HUD button can start another visit after return");
}

#[test]
fn recreation_keeps_placement_scale_and_expansion_intent() {
    let now = Instant::now();
    let mut state = State::default();
    state.area = Some(Rectangle {
        x: 0.,
        y: 0.,
        width: 1280.,
        height: 800.,
    });
    state.anchor = Some(Point::new(420., 540.));
    state.bars = [Size::new(500., 52.), Size::new(610., 64.)];
    state.finishing = true;
    state.force_expand = true;
    state.linger_until = now + Duration::from_secs(9);
    let linger = state.linger_until;

    // Production computes the first window before reopening the state.
    let (size, position) = state.initial_window(false, 1., 48.);
    assert_eq!(size, Size::new(500., 100.));
    assert!(matches!(position, window::Position::Specific(_)));

    state.reopen();

    assert_eq!(state.anchor, Some(Point::new(420., 540.)));
    assert_eq!(state.bars, [Size::new(500., 52.), Size::new(610., 64.)]);
    assert!(state.finishing);
    assert!(state.force_expand);
    assert!(state.linger_until >= linger);
    let (size, position) = state.initial_window(false, 1., 48.);
    assert_eq!(size, Size::new(500., 100.));
    assert!(matches!(position, window::Position::Specific(_)));

    // X11 has no work-area query. A preserved anchor alone must still place a
    // recreated HUD at the user's screen position.
    let mut anchor_only = State::default();
    anchor_only.anchor = Some(Point::new(200., 300.));
    assert!(matches!(
        anchor_only.initial_window(false, 1., 0.).1,
        window::Position::Specific(_)
    ));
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
    // One control row only: the keyboard control shares the bar instead of a band below it.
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
    assert_eq!(
        dot.rect.center(),
        Point::new(blank.rect.center_x(), blank.rect.y + blank.bar / 2.),
    );
    assert_eq!(dot.rect.size(), Size::new(DOT_SIDE, DOT_SIDE));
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
    s.current = Some(s.frame(false, 1., 0., true));
    assert!(s.should_collapse(
        now + HOVER_DELAY - Duration::from_millis(1),
        true,
        false
    ));
    assert!(!s.should_collapse(now + HOVER_DELAY, true, false));
    s.hover_since = None;
    s.keyboard = true;
    assert!(!s.should_collapse(now, true, false));
    s.keyboard = false;
    s.gesture = Some(Gesture::Move);
    assert!(!s.should_collapse(now, true, false));
}

#[test]
fn unexpected_stop_keeps_the_hud_open_until_acknowledged_even_after_linger() {
    use utterlane_controller::service::{CaptureFailure, CaptureInterruption, CapturePreservation};
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false,
        startup: false, help: false,
    });
    let now = Instant::now();
    app.hud = Some(window::Id::unique());
    app.hud_state.ready = true;
    app.hud_state.next_area = now + Duration::from_secs(20);
    app.hud_state.linger_until = now;
    app.hud_state.current = Some(app.hud_state.frame(false, 1., 0., true));
    let _ = app.service_event(crate::app::Update::CaptureInterrupted(CaptureInterruption {
        generation: 42, cause: CaptureFailure::Input, preservation: CapturePreservation::Checking,
        started: true,
    }));
    let _ = app.sync_hud_at(now + Duration::from_secs(10));
    assert!(app.hud_state.current.is_some_and(|frame| !frame.collapsed));
    assert!(!app.hud_state.keyboard, "the interruption must not start keyboard control");
    let _ = app.update_message(Message::DismissCaptureInterruption(41));
    assert!(app.capture_interruption().is_some(), "a stale action must not dismiss a new fault");
    let _ = app.update_message(Message::DismissCaptureInterruption(42));
    let _ = app.service_event(crate::app::Update::CapturePreservationChecked(42, CapturePreservation::Unverified));
    assert!(app.capture_interruption().is_none(), "late verification must not resurrect the notification");
}

#[test]
fn another_interruption_keeps_the_older_alert_and_updates_its_recovery_status() {
    use utterlane_controller::service::{CaptureFailure, CaptureInterruption, CapturePreservation};
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false,
        startup: false, help: false,
    });
    for generation in 41..=42 {
        let _ = app.service_event(crate::app::Update::CaptureInterrupted(CaptureInterruption {
            generation, cause: CaptureFailure::Input, preservation: CapturePreservation::Checking,
            started: generation == 41,
        }));
    }
    let _ = app.service_event(crate::app::Update::CapturePreservationChecked(41, CapturePreservation::Audio {
        id: "fixture".into(), duration: "0:25.000".into(),
    }));
    let _ = app.update_message(Message::DismissCaptureInterruption(42));
    assert_eq!(app.capture_interruption().unwrap().preservation.recovery_id(), Some("fixture"));
    let _ = app.service_event(crate::app::Update::CaptureRecoveryUnavailable("fixture".into()));
    assert_eq!(app.capture_interruption().unwrap().preservation, CapturePreservation::Unavailable);
}

#[test]
fn capture_interruption_renders_both_surfaces_and_routes_review_to_the_recovered_take() {
    use crate::app::{Request, Runtime};
    use std::sync::mpsc;
    use utterlane_controller::service::{CaptureFailure, CaptureInterruption, CapturePreservation};
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false,
        startup: false, help: false,
    });
    app.workspace.notice.clear();
    app.hud = Some(window::Id::unique());
    let (tx, requests) = mpsc::channel();
    let (_, updates) = mpsc::channel();
    let (_, intents) = mpsc::channel();
    app.runtime = Some(Runtime { tx, updates, intents, registration: None, platform: None, worker: None });
    let _ = app.service_event(crate::app::Update::CaptureInterrupted(CaptureInterruption {
        generation: 7,
        cause: CaptureFailure::AudioConsumer,
        preservation: CapturePreservation::Audio { id: "take-7".into(), duration: "0:25.000".into() },
        started: true,
    }));
    for words in [
        crate::surfaces::surface_words(view(&app)),
        crate::surfaces::surface_words(crate::surfaces::main_body(&app, iced::widget::space().into())),
    ] {
        assert!(words.iter().any(|text| text.contains("Recording stopped.")), "{words:?}");
        assert!(words.iter().any(|text| text.contains("Check available storage before retrying.")), "{words:?}");
        assert!(words.iter().any(|text| text.contains("0:25.000 of audio is available in Recovery.")), "{words:?}");
        assert!(words.iter().any(|text| text == "Review recording"), "{words:?}");
        assert!(words.iter().any(|text| text == "Dismiss"), "{words:?}");
    }
    let _ = app.update_message(Message::ReviewCaptureInterruption { generation: 6, from_hud: false });
    assert!(matches!(requests.try_recv(), Err(mpsc::TryRecvError::Empty)), "a stale action must not open recovery");
    let _ = app.update_message(Message::ReviewCaptureInterruption { generation: 7, from_hud: false });
    assert!(matches!(
        requests.try_recv(),
        Ok(Request::ReviewInterrupted(id)) if id == "take-7"
    ));
    let _ = app.service_event(crate::app::Update::CaptureRouteLost);
    app.workspace.active = true;
    let words = crate::surfaces::surface_words(view(&app));
    assert!(
        words.iter().any(|text| text == "One audio source stopped. Recording continues on another selected source."),
        "{words:?}"
    );
}

#[test]
fn legacy_animation_preference_cannot_disable_the_hud_morph() {
    let data = tempfile::tempdir().unwrap();
    std::fs::write(
        data.path().join("ui-preferences.json"),
        br#"{"animate_hud":false,"appearance":"dark","hud_percent":120}"#,
    )
    .unwrap();
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()),
        tray: false,
        shortcuts: false,
        startup: false,
        help: false,
    });
    app.prefs = crate::preferences::Preferences::load(data.path()).unwrap();
    assert!(app.dark());
    assert_eq!(app.prefs.hud_scale(), 1.2);

    let id = window::Id::unique();
    app.hud = Some(id);
    app.hud_state.ready = true;
    app.hud_state.next_area = Instant::now() + Duration::from_secs(3);
    app.hud_state.linger_until = Instant::now();
    app.hud_state.current = Some(app.hud_state.frame(false, 1.2, 0., true));

    let _ = app.hud_event(id, Event::Reveal);
    assert!(app.hud_state.morph.moving(), "reveal must start an animation");
    let settled = app.hud_state.morph.at(Instant::now() + Duration::from_secs(1), true, true);
    assert_eq!(settled, 1.);
    app.hud_state.keyboard = false;
    app.hud_state.linger_until = Instant::now();
    let _ = app.hud_event(id, Event::Pulse);
    assert!(app.hud_state.morph.moving(), "collapse must start an animation");
}

#[test]
fn capture_reveal_expands_a_collapsed_hud_without_waiting_for_hover() {
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()),
        tray: false,
        shortcuts: false,
        startup: false,
        help: false,
    });
    let id = window::Id::unique();
    app.hud = Some(id);
    app.hud_state.ready = true;
    app.hud_state.linger_until = Instant::now();
    app.hud_state.current = Some(app.hud_state.frame(false, 1., 0., true));
    app.hud_state.querying = true;

    let _ = app.hud_event(id, Event::CaptureReveal);

    assert!(app.hud_state.current.is_some_and(|frame| !frame.collapsed));
    assert!(app.hud_state.morph.moving(), "capture must start the reveal immediately");
    let _ = app.sync_hud_at(Instant::now() + Duration::from_millis(90));
    assert!(app.hud_state.querying);
    assert!(
        app.hud_state.current.is_some_and(|frame| frame.reveal > 0. && frame.reveal < 1.),
        "the panel must continue growing while the monitor query is pending",
    );
}

#[test]
fn dot_routes_one_touch_to_record_and_a_hold_to_reposition() {
    use crate::app::{CaptureOrigin, Request, Runtime};
    use iced::advanced::{Layout, Shell, clipboard, layout, widget::Tree};
    use iced::{Event as Input, Font, Pixels, Renderer, touch};
    use std::sync::mpsc;

    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
    });
    let (tx, requests) = mpsc::channel();
    let (_, updates) = mpsc::channel();
    let (_, intents) = mpsc::channel();
    app.runtime = Some(Runtime { tx, updates, intents, registration: None, platform: None, worker: None });
    app.workspace.can_start = true;
    let id = window::Id::unique();
    app.hud = Some(id);
    let reset_dot = |app: &mut App| {
        let state = &mut app.hud_state;
        state.ready = true;
        state.linger_until = Instant::now();
        state.next_area = Instant::now() + Duration::from_secs(60);
        state.anchor = Some(Point::new(700., 500.));
        state.morph.at(Instant::now(), false, false);
        state.current = Some(state.frame(false, 1., 0., true));
    };
    reset_dot(&mut app);

    let batch = |app: &mut App, inputs: &[Input]| {
        let size = app.hud_state.current.unwrap().rect.size();
        let bounds = Rectangle::with_size(size);
        let cursor = if inputs.iter().any(|input| matches!(input, Input::Mouse(_))) {
            mouse::Cursor::Available(Point::new(20., 20.))
        } else {
            mouse::Cursor::Unavailable
        };
        let messages = {
            let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let mut element = view(app);
            let mut tree = Tree::new(element.as_widget());
            let node = element.as_widget_mut().layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
            let mut messages = Vec::new();
            for input in inputs {
                element.as_widget_mut().update(
                    &mut tree, input, Layout::new(&node), cursor, &renderer,
                    &mut clipboard::Null, &mut Shell::new(&mut messages), &bounds,
                );
            }
            messages
        };
        for message in messages {
            match message {
                Message::HudEvent(window, event) => { let _ = app.hud_event(window, event); }
                other => panic!("unexpected dot widget message: {other:?}"),
            }
        }
    };
    let route = |app: &mut App, input: Input| batch(app, &[input]);
    let finger = touch::Finger(6);
    let position = Point::new(20., 20.);
    batch(&mut app, &[
        Input::Touch(touch::Event::FingerPressed { id: finger, position }),
        Input::Touch(touch::Event::FingerLifted { id: touch::Finger(7), position }),
        Input::Touch(touch::Event::FingerLifted { id: finger, position }),
    ]);
    assert!(matches!(requests.try_recv(), Ok(Request::StartFrom(CaptureOrigin::Hud))));
    route(&mut app, Input::Touch(touch::Event::FingerLifted { id: finger, position }));
    assert!(matches!(requests.try_recv(), Err(mpsc::TryRecvError::Empty)));

    reset_dot(&mut app);
    batch(&mut app, &[
        Input::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        Input::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
    ]);
    assert!(matches!(requests.try_recv(), Ok(Request::StartFrom(CaptureOrigin::Hud))));

    reset_dot(&mut app);
    batch(&mut app, &[
        Input::Touch(touch::Event::FingerPressed { id: finger, position }),
        Input::Touch(touch::Event::FingerLost { id: finger, position }),
    ]);
    assert!(app.hud_state.dot_press.is_none());
    assert!(matches!(requests.try_recv(), Err(mpsc::TryRecvError::Empty)));

    let near_edge = Point::new(DOT_SIDE - 1., 20.);
    batch(&mut app, &[
        Input::Mouse(mouse::Event::CursorMoved { position: near_edge }),
        Input::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
        Input::Mouse(mouse::Event::CursorMoved { position: Point::new(DOT_SIDE + 1., 20.) }),
        Input::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
        Input::Mouse(mouse::Event::CursorMoved { position: near_edge }),
    ]);
    assert!(app.hud_state.dot_press.is_none());
    assert!(matches!(requests.try_recv(), Err(mpsc::TryRecvError::Empty)));

    let pointer = Pointer::Finger(finger);
    let point = app.hud_state.current.unwrap().rect.position() + Vector::new(position.x, position.y);
    app.hud_state.dot_press = Some(Press::new(pointer, Instant::now() - DOT_DELAY, point));
    let original = app.hud_state.anchor;
    let _ = app.hud_event(id, Event::DotMotion(pointer, point + Vector::new(15., 0.)));
    assert_eq!(app.hud_state.anchor, original.map(|point| point + Vector::new(15., 0.)));
    assert!(app.hud_state.morph.moving(), "a held dot starts expanding while it moves");
    let panel = app.hud_state.current.unwrap();
    let last = point + Vector::new(15., 0.);
    let moved_origin = panel.rect.position() + Vector::new(20., 0.);
    let local = Point::new(last.x - moved_origin.x, last.y - moved_origin.y);
    let before = app.hud_state.anchor;
    batch(&mut app, &[
        Input::Window(window::Event::Moved(moved_origin)),
        Input::Touch(touch::Event::FingerMoved { id: finger, position: local }),
    ]);
    assert_eq!(app.hud_state.anchor, before, "the native window move was not pointer movement");
    app.hud_state.area = Some(Rectangle { x: 0., y: 0., width: 900., height: 800. });
    let _ = app.hud_event(id, Event::DotMotion(pointer, last + Vector::new(250., 0.)));
    assert!(app.hud_state.current.unwrap().rect.center_x() > 900.);
    let _ = app.hud_event(id, Event::DotUp(pointer, Some(point)));
    assert!(matches!(requests.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[cfg(windows)]
#[test]
fn a_lost_native_mouse_capture_cannot_become_a_long_hold() {
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
    });
    let id = window::Id::unique();
    app.hud = Some(id);
    let now = Instant::now();
    let start = now - DOT_DELAY;
    let state = &mut app.hud_state;
    state.ready = true;
    state.linger_until = start;
    state.next_area = now + Duration::from_secs(60);
    state.current = Some(state.frame(false, 1., 0., true));
    state.dot_press = Some(Press::new(Pointer::Mouse, start, Point::new(1., 1.)));
    assert!(state.should_collapse(now, true, false), "a timed-out mouse press needs current capture");
    let _ = app.hud_event(id, Event::DotCapture(start, false));
    assert!(app.hud_state.dot_press.is_none());
    assert!(app.hud_state.current.unwrap().collapsed);
}

#[test]
fn dot_starts_green_and_the_first_recording_frame_is_red_in_both_themes() {
    use iced::advanced::{Layout, layout, renderer, renderer::Headless, widget::Tree};
    use iced::{Color, Font, Pixels, Renderer};

    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
    });
    app.hud = Some(window::Id::unique());
    app.hud_state.current = Some(app.hud_state.frame(false, 1., 0., true));
    let size = Size::new(DOT_SIDE, DOT_SIDE);
    for dark in [false, true] {
        for recording in [false, true] {
            app.workspace.active = recording;
            let mut element = view(&app);
            let mut tree = Tree::new(element.as_widget());
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let layout = element.as_widget_mut().layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
            let theme = theme(dark);
            element.as_widget().draw(
                &tree, &mut renderer, &theme, &renderer::Style::default(),
                Layout::new(&layout), mouse::Cursor::Unavailable, &Rectangle::with_size(size),
            );
            let pixels = renderer.screenshot(Size::new(44, 44), 1., Color::BLACK);
            let center = &pixels[(22 * 44 + 22) * 4..][..3];
            let expected = if recording { theme.palette().danger.into_rgba8() } else { [35, 135, 99, 255] };
            assert_eq!(center, &expected[..3]);
        }
    }
}

#[test]
fn expanded_record_circle_uses_amber_tokens_and_becomes_a_red_square_while_recording() {
    use iced::advanced::{Layout, layout, renderer, renderer::Headless, widget::Tree};
    use iced::{Color, Font, Pixels, Renderer};

    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
    });
    app.hud = Some(window::Id::unique());
    let size = Size::new(400., 40.);
    for dark in [false, true] {
        app.system_dark = dark;
        let theme = theme(dark);
        let paper = theme.extended_palette().secondary.base.color.into_rgba8();
        for recording in [false, true] {
            app.workspace.active = recording;
            app.workspace.can_stop = recording;
            app.workspace.can_start = !recording;
            if !recording {
                app.recording_started = None;
            }
            app.hud_state.current = Some(app.hud_state.frame(false, 1., 0., false));
            let mut element = view(&app);
            let mut tree = Tree::new(element.as_widget());
            let mut canvas = Renderer::new(Font::DEFAULT, Pixels(15.));
            let node = element
                .as_widget_mut()
                .layout(&mut tree, &mut canvas, &layout::Limits::new(Size::ZERO, size));
            element.as_widget().draw(
                &tree,
                &mut canvas,
                &theme,
                &renderer::Style::default(),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &Rectangle::with_size(size),
            );
            let pixels = canvas.screenshot(Size::new(400, 40), 1., Color::BLACK);
            let pixel = |x: usize, y: usize| {
                let index = (y * 400 + x) * 4;
                [pixels[index], pixels[index + 1], pixels[index + 2]]
            };
            let tool = view::tool_width(size.width) as usize;
            let center = (8 + 2 * tool + tool / 2, 20);
            let token = hud_core::record_button_color(dark, recording);
            let centre_pixel = pixel(center.0, center.1);
            for (got, want) in centre_pixel.iter().zip(token) {
                assert!(
                    (i32::from(*got) - i32::from(want)).abs() <= 3,
                    "dark={dark} recording={recording}: centre {centre_pixel:?} vs {token:?}"
                );
            }
            // The rounded square covers (+5, +5); the idle circle leaves that pixel on paper.
            let corner = pixel(center.0 + 5, center.1 + 5);
            let corner_is_ink = corner.iter().zip(token).all(|(got, want)| {
                (i32::from(*got) - i32::from(want)).abs() <= 40
            });
            if recording {
                assert!(corner_is_ink, "recording corner must stay square: {corner:?}");
            } else {
                assert!(
                    corner.iter().zip(paper).all(|(got, want)| {
                        (i32::from(*got) - i32::from(want)).abs() <= 20
                    }),
                    "idle record must remain a circle: {corner:?} vs paper {paper:?}"
                );
            }
        }
    }
}

#[test]
fn escape_dismisses_open_mode_menu_before_discard_during_capture() {
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()),
        tray: false, shortcuts: false, startup: false, help: false,
    });
    let id = window::Id::unique();
    app.hud = Some(id);
    app.hud_state.ready = true;
    app.workspace.mode = "Meeting".into();
    app.workspace.active = true;
    app.workspace.can_stop = true;
    app.capture_generation = Some(7);
    app.hud_state.modes = true;
    let _ = app.update(Message::Escape(id, Instant::now()));
    assert!(!app.hud_state.modes, "Escape closes the mode menu before keyboard leave or discard");
    assert_eq!(app.hud, Some(id));
    assert!(
        app.discard_confirmation.deadline().is_none() && app.workspace.discard_warning.is_none(),
        "closing the mode menu must not arm discard for the active capture"
    );
}

#[test]
fn hud_mode_control_has_a_named_focus_target_during_capture() {
    use iced::advanced::{
        Layout, layout,
        widget::{Id, Operation, Tree, operation},
    };
    use iced::{Font, Pixels, Renderer};

    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()),
        tray: false, shortcuts: false, startup: false, help: false,
    });
    app.hud = Some(window::Id::unique());
    app.hud_state.ready = true;
    app.workspace.mode = "Meeting".into();
    app.workspace.active = true;
    app.workspace.can_stop = true;
    let renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
    let mut ui = view(&app);
    let mut tree = Tree::new(ui.as_widget());
    let size = Size::new(400., 60.);
    let node = ui.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, size),
    );
    let target = Id::from("floating-controls-mode");
    let mut focus = operation::focusable::focus(target.clone());
    ui.as_widget_mut().operate(
        &mut tree,
        Layout::new(&node),
        &renderer,
        &mut focus,
    );
    let mut query = operation::focusable::is_focused(target);
    ui.as_widget_mut().operate(
        &mut tree,
        Layout::new(&node),
        &renderer,
        &mut operation::black_box(&mut query),
    );
    assert!(
        matches!(query.finish(), operation::Outcome::Some(true)),
        "the waveform mode control keeps a stable focus target for menu dismissal"
    );
}

#[test]
fn mode_menu_during_capture_lists_live_modes_and_explains_the_disabled_lecture_tile() {
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
    });
    app.hud = Some(window::Id::unique());
    app.workspace.mode = "Meeting".into();
    app.workspace.active = true;
    app.workspace.can_stop = true;
    app.hud_state.modes = true;
    let words = crate::surfaces::surface_words(view(&app));
    for mode in ["Dictation", "Notes", "Meeting", "Lecture", "Agentic"] {
        assert!(words.iter().any(|word| word == mode), "{mode}: {words:?}");
    }
    assert!(
        words
            .iter()
            .any(|word| word.contains("Stop recording first to switch to Lecture")
                && word.contains("computer playback")),
        "{words:?}"
    );
    app.workspace.mode = "Lecture".into();
    let words = crate::surfaces::surface_words(view(&app));
    assert!(
        words
            .iter()
            .any(|word| word.contains("Stop this Lecture recording before changing capture mode")),
        "{words:?}"
    );
}

/// The icon-only keyboard control shares the one bar with the other tools at the compact default
/// and at the 260-point minimum. The glyph is measured against the Record dot's baseline, and the
/// same frames are saved as QA evidence when `UTTERLANE_HUD_CAPTURE` names a directory.
#[test]
fn keyboard_control_shares_the_top_row_at_both_widths_and_themes() {
    use iced::advanced::{Layout, layout, renderer, renderer::Headless, widget::Tree};
    use iced::{Color, Font, Pixels, Renderer};

    let blocked = tempfile::NamedTempFile::new().unwrap();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(blocked.path().to_owned()), tray: false, shortcuts: false, startup: false, help: false,
    });
    app.hud = Some(window::Id::unique());
    app.hud_state.ready = true;
    app.workspace.can_start = true;
    let capture = std::env::var_os("UTTERLANE_HUD_CAPTURE").map(std::path::PathBuf::from);

    for dark in [false, true] {
        app.system_dark = dark;
        for width in [400u32, 260] {
            let size = Size::new(width as f32, 40.);
            let mut element = view(&app);
            let mut tree = Tree::new(element.as_widget());
            let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
            let node =
                element
                    .as_widget_mut()
                    .layout(&mut tree, &mut renderer, &layout::Limits::new(Size::ZERO, size));
            element.as_widget().draw(
                &tree,
                &mut renderer,
                &theme(dark),
                &renderer::Style::default(),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &Rectangle::with_size(size),
            );
            let pixels = renderer.screenshot(Size::new(width, 40), 1., Color::BLACK);
            let row = width as usize;
            let at = |x: usize, y: usize| {
                let index = (y * row + x) * 4;
                [pixels[index], pixels[index + 1], pixels[index + 2]]
            };
            let tool = view::tool_width(size.width) as usize;
            // The bar insets its row by 8, so the grip occupies the first slot and the keyboard the second.
            let start = 8 + tool;
            let end = start + tool;
            let paper = at(start + 1, 3);
            let mut ink = (usize::MAX, usize::MAX, 0usize, 0usize);
            let mut red = (usize::MAX, usize::MAX, 0usize, 0usize);
            // Stay inside the panel outline and the slot's own padding so only the glyph's ink counts.
            for y in 2..38 {
                for x in start + 1..end - 1 {
                    let [r, g, b] = at(x, y);
                    if (i32::from(r) - i32::from(paper[0])).abs() > 60
                        || (i32::from(g) - i32::from(paper[1])).abs() > 60
                        || (i32::from(b) - i32::from(paper[2])).abs() > 60
                    {
                        ink = (ink.0.min(x), ink.1.min(y), ink.2.max(x), ink.3.max(y));
                    }
                }
                // The pre-recording Record circle is one slot to the right, uses the amber token
                // and shares the vertical centre.
                let amber = hud_core::record_button_color(dark, false);
                for x in end..end + tool {
                    let [r, g, b] = at(x, y);
                    if (i32::from(r) - i32::from(amber[0])).abs() <= 4
                        && (i32::from(g) - i32::from(amber[1])).abs() <= 4
                        && (i32::from(b) - i32::from(amber[2])).abs() <= 4
                    {
                        red = (red.0.min(x), red.1.min(y), red.2.max(x), red.3.max(y));
                    }
                }
            }
            if let Some(directory) = &capture {
                let name = format!("hud-{}-{width}.png", if dark { "dark" } else { "light" });
                image::RgbaImage::from_raw(width, 40, pixels.clone())
                    .unwrap()
                    .save(directory.join(name))
                    .unwrap();
            }
            assert!(ink.0 <= ink.2 && ink.1 <= ink.3, "no keyboard glyph at {width}");
            assert!(red.0 <= red.2 && red.1 <= red.3, "no Record dot at {width}");
            let drawn = (ink.2 - ink.0 + 1, ink.3 - ink.1 + 1);
            // The 24-unit keycap plus its 1.65 stroke renders at the shared 16-unit box.
            assert!((13..=16).contains(&drawn.0), "glyph width {drawn:?} at {width}");
            assert!((9..=11).contains(&drawn.1), "glyph height {drawn:?} at {width}");
            let glyph_centre = (ink.1 + ink.3) as f32 / 2.;
            let dot_centre = (red.1 + red.3) as f32 / 2.;
            assert!((glyph_centre - dot_centre).abs() <= 1., "baseline {glyph_centre} vs {dot_centre} at {width}");
            assert!(glyph_centre >= 18. && glyph_centre <= 22., "bar centre {glyph_centre} at {width}");
        }
    }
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
        startup: false,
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
            ready_to_capture: false,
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
        // The icon-only keyboard control is the tab stop between the move grip and Record.
        assert!(matches!(
            send(
                &enter,
                Some(Box::new(operation::focusable::focus_next())),
                mouse::Cursor::Unavailable
            )
            .as_slice(),
            [Message::HudKeyboardControl(_)]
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
        // While a capture exists, the waveform mode label stays keyboard operable and the next
        // focus stop after the waveform is the destructive Cancel action.
        assert!(matches!(
            send(
                &enter,
                Some(Box::new(operation::focusable::focus_next())),
                mouse::Cursor::Unavailable
            )
            .as_slice(),
            [Message::HudEvent(_, Event::ToggleModes)]
        ));
        assert!(matches!(
            send(
                &enter,
                Some(Box::new(operation::focusable::focus_next())),
                mouse::Cursor::Unavailable
            )
            .as_slice(),
            [Message::HudEvent(_, Event::CancelRecording)]
        ));
        let right = IcedEvent::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right));
        let grip = mouse::Cursor::Available(Point::new(20., 20.));
        assert!(matches!(
            send(&right, None, grip).as_slice(),
            [Message::HudEvent(_, Event::ToggleScaleMenu(false))]
        ));
        assert!(send(&right, None, mouse::Cursor::Available(Point::new(45., 20.))).is_empty());
        let press = IcedEvent::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        assert!(matches!(
            send(&press, None, grip).as_slice(),
            [Message::HudEvent(_, Event::StartMove)]
        ));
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

#[cfg(windows)]
#[test]
fn selecting_a_hud_step_resizes_the_active_hud_and_saves_only_ui_preferences() {
    use iced::advanced::{Layout, Shell, clipboard, layout, widget::Tree};
    use iced::{Font, Pixels, Renderer};

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let (mut app, _unexecuted) = App::boot(&crate::launch::Options {
        root: Some(root.to_owned()),
        tray: false,
        shortcuts: false,
        startup: false,
        help: false,
    });
    let id = window::Id::unique();
    app.hud = Some(id);
    app.hud_state.ready = true;
    app.hud_state.next_area = Instant::now() + Duration::from_secs(5);
    app.workspace.active = true;
    app.workspace.can_stop = true;
    app.caption = "A caption from the active take.".into();
    let _ = app.sync_hud();
    let before = app.hud_state.current.unwrap();
    let _ = app.update(Message::HudEvent(id, Event::ToggleScaleMenu(false)));
    let open = app.hud_state.current.unwrap();
    assert!(open.rect.height > before.rect.height);
    assert_eq!(open.rect.width, before.rect.width);

    let click_in_menu = |app: &App, point: Point| {
        let mut ui = view(app);
        let mut tree = Tree::new(ui.as_widget());
        let mut renderer = Renderer::new(Font::DEFAULT, Pixels(15.));
        let frame = app.hud_state.current.unwrap();
        let size = Size::new(frame.rect.width / frame.scale, frame.rect.height / frame.scale);
        let node = ui.as_widget_mut().layout(&mut tree, &renderer, &layout::Limits::new(Size::ZERO, size));
        let bounds = Rectangle::with_size(size);
        for dark in [false, true] {
            ui.as_widget().draw(
                &tree, &mut renderer, &theme(dark), &iced::advanced::renderer::Style::default(),
                Layout::new(&node), mouse::Cursor::Unavailable, &bounds,
            );
        }
        let mut messages = Vec::new();
        for press in [true, false] {
            let button = mouse::Button::Left;
            let event = if press { mouse::Event::ButtonPressed(button) } else { mouse::Event::ButtonReleased(button) };
            ui.as_widget_mut().update(
                &mut tree, &iced::Event::Mouse(event), Layout::new(&node),
                mouse::Cursor::Available(point), &renderer,
                &mut clipboard::Null, &mut Shell::new(&mut messages),
                &bounds,
            );
        }
        messages
    };
    let messages = click_in_menu(&app, Point::new(65., 57.));
    assert!(matches!(messages.as_slice(), [Message::HudEvent(_, Event::StepScale(true))]));
    for message in messages {
        let _ = app.update(message);
    }
    let after = app.hud_state.current.unwrap();
    assert!(!app.hud_state.scale_menu);
    assert!(after.rect.width > before.rect.width);
    assert_eq!(after.scale, 1.2);
    assert!(app.workspace.active && app.workspace.can_stop);
    assert_eq!(app.caption, "A caption from the active take.");
    assert_eq!(crate::preferences::Preferences::load(root).unwrap().hud_scale(), 1.2);

    let _ = app.update(Message::HudEvent(id, Event::StepScale(true)));
    assert_eq!(app.prefs.hud_scale(), 1.2, "ignore an action from a dismissed menu");
    let _ = app.update(Message::HudEvent(id, Event::ToggleScaleMenu(false)));
    let _ = app.update(Message::Escape(id, Instant::now()));
    assert!(!app.hud_state.scale_menu);
    assert_eq!(app.hud, Some(id));

    let path = root.join("ui-preferences.json");
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    let _ = app.update(Message::Preferences(crate::preferences::Message::HudScale(300)));
    assert_eq!(app.hud_scale(), 1.2);
    std::fs::write(&path, original).unwrap();
    let _ = app.update(Message::Preferences(crate::preferences::Message::RetryUi));
    assert_eq!(app.hud_scale(), 3.);
    assert_eq!(crate::preferences::Preferences::load(root).unwrap().hud_scale(), 3.);

    let _ = app.update(Message::HudEvent(id, Event::ToggleScaleMenu(false)));
    let disabled = click_in_menu(&app, Point::new(65., 57.));
    assert!(!disabled.iter().any(|message| matches!(message, Message::HudEvent(_, Event::StepScale(_)))));
    let smaller = click_in_menu(&app, Point::new(65., 86.));
    assert!(matches!(smaller.as_slice(), [Message::HudEvent(_, Event::StepScale(false))]));
}

#[cfg(windows)]
fn hud_launch_preference_case(startup: bool, open: bool) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut prefs = crate::preferences::Preferences::load(root).unwrap();
    if !open {
        prefs
            .update(crate::preferences::Message::OpenHudAtLaunch(false), root)
            .unwrap();
    }
    let options = crate::launch::Options {
        root: Some(root.to_owned()),
        tray: false,
        shortcuts: false,
        startup,
        help: false,
    };
    let (mut app, _unexecuted) = App::boot(&options);
    let _unexecuted = app.update(Message::MainOpened(options));
    assert_eq!(app.hud.is_some(), open);
}

// Keep one app boot per test case. Four boots in one function left the
// windows-latest test binary intermittently aborting inside a later boot even
// when the case ran alone. The per-test CI process isolation then gives each
// case a fresh process as well; see COMMON_PITFALLS.md.
#[cfg(windows)]
#[test]
fn ordinary_launch_follows_the_saved_hud_preference() {
    hud_launch_preference_case(false, true);
}

#[cfg(windows)]
#[test]
fn ordinary_launch_honors_a_disabled_hud_preference() {
    hud_launch_preference_case(false, false);
}

#[cfg(windows)]
#[test]
fn login_launch_follows_the_saved_hud_preference() {
    hud_launch_preference_case(true, true);
}

#[cfg(windows)]
#[test]
fn login_launch_honors_a_disabled_hud_preference() {
    hud_launch_preference_case(true, false);
}

#[cfg(windows)]
#[test]
fn a_second_instance_reads_the_saved_preference_without_creating_an_unusable_hud() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut prefs = crate::preferences::Preferences::load(root).unwrap();
    prefs.update(crate::preferences::Message::OpenHudAtLaunch(false), root).unwrap();
    let options = crate::launch::Options {
        root: Some(root.to_owned()),
        tray: false,
        shortcuts: false,
        startup: false,
        help: false,
    };
    let (first, _) = App::boot(&options);
    assert!(first.runtime.is_some());
    let (mut duplicate, _) = App::boot(&options);
    assert!(duplicate.runtime.is_none());
    assert!(!duplicate.prefs.open_hud_at_launch());
    let _ = duplicate.update(Message::MainOpened(options));
    assert!(duplicate.hud.is_none());
}

#[test]
fn finalizing_hud_uses_the_newest_stopped_take_and_learns_from_measured_work() {
    let mut finishing = Finishing::default();
    let now = Instant::now();
    finishing.start("take-first".into(), "older caption".into());
    finishing.start("take-next".into(), "current caption".into());
    finishing.finish("take-first");
    finishing.progress("take-first", local_asr::DecodeProgress { completed: 3, total: 4 }, now);
    assert_eq!(finishing.visible(false).unwrap().caption, "current caption");
    assert!(finishing.visible(true).is_none());
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "Time unavailable");
    assert_eq!(finishing.visible(false).unwrap().fraction(), None);

    finishing.progress("take-next", local_asr::DecodeProgress { completed: 1, total: 4 }, now);
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "Estimating…");
    assert_eq!(finishing.visible(false).unwrap().fraction(), Some(0.25));
    finishing.progress(
        "take-next",
        local_asr::DecodeProgress { completed: 2, total: 4 },
        now + Duration::from_secs(4),
    );
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "≈ 8s left");
    assert_eq!(finishing.visible(false).unwrap().measurement(true), "≈8s");
    finishing.progress(
        "take-next",
        local_asr::DecodeProgress { completed: 4, total: 4 },
        now + Duration::from_secs(12),
    );
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "Finishing…");
    assert_eq!(finishing.visible(false).unwrap().fraction(), Some(1.0));
    finishing.progress("take-next", local_asr::DecodeProgress::RESET, now);
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "Time unavailable");
    finishing.finish("take-next");
    assert!(finishing.visible(false).is_none());
}

#[test]
fn just_stopped_hud_uses_live_timing_before_the_first_final_decoder_event() {
    use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
    let mut finishing = Finishing::default();
    finishing.begin(
        "take-a".into(),
        "Last words".into(),
        Some(
            FinishingPlan::new(1_000, StagePlan::from_seconds(1.0, 1.0, 0.1))
                .with_final_asr(Some(StagePlan::from_seconds(0.2, 0.0, 0.1))),
        ),
    );
    let take = finishing.visible(false).unwrap();
    assert!((take.fraction().unwrap() - 10.0 / 12.0).abs() < 0.001);
    assert_eq!(take.measurement(false), "≈ 2s left");

    // A verified fast path can finish as a single native work unit.
    finishing.progress("take-a", local_asr::DecodeProgress { completed: 1, total: 1 }, Instant::now());
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "Finishing…");
}

#[test]
fn workspace_and_hud_read_the_same_finalization_projection() {
    use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
    let directory = tempfile::tempdir().unwrap();
    let (mut app, _) = App::boot(&crate::launch::Options {
        root: Some(directory.path().to_owned()),
        tray: false,
        shortcuts: false,
        startup: false,
        help: false,
    });
    let plan = FinishingPlan::new(1_000, StagePlan::from_seconds(1.0, 0.5, 1.0))
        .with_final_asr(Some(StagePlan::from_seconds(0.5, 0.0, 1.0)));
    let _ = app.service_event(utterlane_controller::service::Update::HudFinishing {
        id: "take-shared".into(),
        caption: "Shared caption".into(),
        plan: Some(plan),
        at: Instant::now(),
    });
    let display = app.finishing_progress().expect("finalization projection");
    let take = app.hud_finishing.visible(false).expect("visible finishing take");
    assert_eq!(take.fraction(), display.fraction);
    assert_eq!(take.measurement(false), display.measurement);
    assert_eq!(display.measurement, "≈ 1s left");
}

#[test]
fn finalization_eta_uses_the_recording_clock_format_for_long_waits() {
    use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
    let mut finishing = Finishing::default();
    finishing.begin(
        "take-long".into(),
        "Long take".into(),
        Some(FinishingPlan::new(
            16_000,
            StagePlan::from_seconds(5_400.0, 0.0, 1.0),
        )),
    );
    let take = finishing.visible(false).unwrap();
    assert_eq!(take.measurement(false), "≈ 1h 30min left");
    assert_eq!(take.measurement(true), "≈1h 30min");
}

#[test]
fn a_slow_final_speaker_stage_keeps_the_hud_bar_below_high_before_it_runs() {
    use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
    let mut finishing = Finishing::default();
    finishing.begin(
        "take-speakers".into(),
        "Meeting".into(),
        Some(
            FinishingPlan::new(16_000, StagePlan::from_seconds(10.0, 10.0, 10.0))
                .with_final_asr(Some(StagePlan::from_seconds(10.0, 10.0, 10.0)))
                .with_final_speakers(Some(StagePlan::from_seconds(100.0, 0.0, 1.0))),
        ),
    );
    let take = finishing.visible(false).unwrap();
    assert!(take.fraction().unwrap() < 0.1, "{:?}", take.fraction());
    assert_eq!(take.measurement(false), "≈ 1min 40s left");
}

#[test]
fn a_full_pass_restarts_progress_with_live_timing_and_streams_only_the_current_take() {
    use utterlane_desktop::finalization::{FinishingPlan, StagePlan};
    let mut finishing = Finishing::default();
    let now = Instant::now();
    finishing.begin(
        "take-a".into(), "Live words".into(),
        Some(
            FinishingPlan::new(1_000, StagePlan::from_seconds(1.0, 1.0, 0.1))
                .with_final_asr(Some(StagePlan::from_seconds(1.0, 0.0, 0.1))),
        ),
    );
    finishing.progress("take-a", local_asr::DecodeProgress::RESET, now);
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "≈ 10s left");
    finishing.progress("take-a", local_asr::DecodeProgress { completed: 250, total: 1_000 }, now);
    assert_eq!(finishing.visible(false).unwrap().measurement(false), "≈ 8s left");
    finishing.caption("older", "Unrelated speech".into());
    assert_eq!(finishing.visible(false).unwrap().caption, "Live words");
    finishing.caption("take-a", "New decoded words".into());
    assert_eq!(finishing.visible(false).unwrap().caption, "New decoded words");
    assert!(finishing.visible(true).is_none());
}

mod message_menu {
    #[cfg(test)]
    mod tests {
        use crate::app::hud::{MESSAGE_ID, MESSAGE_MENU_HEIGHT};
        use crate::app::{App, Message};
        use std::time::Instant;

        fn app_with_hud() -> (App, iced::window::Id) {
            let blocked = tempfile::NamedTempFile::new().unwrap();
            let (mut app, _) = App::boot(&crate::launch::Options {
                root: Some(blocked.path().to_owned()),
                tray: false,
                shortcuts: false,
                startup: false,
                help: false,
            });
            let id = iced::window::Id::unique();
            app.hud = Some(id);
            app.hud_state.ready = true;
            app.hud_state.next_area = Instant::now() + std::time::Duration::from_secs(5);
            app.workspace.active = true;
            app.workspace.can_stop = true;
            app.caption = "A live caption".into();
            app.warning = Some("CrispASR model probe failed.\nThe saved audio remains.".into());
            // A real HUD has already measured its message area before a user can
            // right-click it; seed that measurement so the menu is laid out in
            // the same sized window a live surface would have.
            let _ = app.update(Message::HudEvent(id, crate::app::hud::Event::Output(80.)));
            let _ = app.sync_hud();
            (app, id)
        }

        /// Opening or closing the message menu may add the inline panel to the
        /// window, but it must not move the HUD, change its scale, reverse its
        /// expansion or disturb the active take.
        #[test]
        fn opening_and_escaping_preserve_placement_scale_expansion_and_the_take() {
            let (mut app, id) = app_with_hud();
            let before = app.hud_state.current.expect("the HUD has a measured frame");
            let anchor = app.hud_state.anchor;
            let bars = app.hud_state.bars;
            let caption = app.caption.clone();
            let _ = app.update(Message::OpenMessageMenu(
                MESSAGE_ID,
                Some(iced::Point::new(80., 30.)),
            ));
            let open = app.hud_state.current.expect("the HUD still has a frame");
            assert_eq!(app.hud_state.anchor, anchor);
            assert_eq!(app.hud_state.bars, bars);
            assert_eq!(open.scale, before.scale);
            assert_eq!(open.reveal, before.reveal);
            assert_eq!(open.collapsed, before.collapsed);
            assert!(open.rect.height >= before.rect.height);
            assert!(app.workspace.active && app.workspace.can_stop);
            assert_eq!(app.caption, caption);
            assert_eq!(app.hud_message_menu_height(), MESSAGE_MENU_HEIGHT);
            assert!(app.update(Message::Escape(id, Instant::now())).units() > 0);
            assert!(app.message_menu.is_none());
            assert_eq!(app.hud, Some(id));
            let closed = app.hud_state.current.expect("the HUD remains");
            assert_eq!(closed.scale, before.scale);
            assert_eq!(app.hud_state.anchor, anchor);
        }

        /// The HUD's menu must not copy a two-line tail when the caption is long.
        #[test]
        fn the_menu_payload_is_the_complete_message_area() {
            let (mut app, _) = app_with_hud();
            app.caption = format!("{} last", "words ".repeat(200));
            app.caption_status = "Recognizing locally".into();
            let payload = app.message_text(MESSAGE_ID).unwrap();
            assert!(payload.starts_with(&app.caption));
            assert!(payload.ends_with("CrispASR model probe failed.\nThe saved audio remains."));
            assert!(payload.len() > 1_000);
        }

        /// Opt-in HUD visual witness; a no-op in CI.
        #[test]
        fn write_hud_evidence_when_requested() {
            let Ok(directory) = std::env::var("UTTERLANE_COPY_MENU_EVIDENCE") else {
                return;
            };
            let directory = std::path::PathBuf::from(directory);
            std::fs::create_dir_all(&directory).unwrap();
            let (mut app, _) = app_with_hud();
            app.caption = "The model could not be probed. The committed caption remains here.".into();
            let _ = app.update(Message::OpenMessageMenu(
                MESSAGE_ID,
                Some(iced::Point::new(80., 30.)),
            ));
            let frame = app.hud_state.current.expect("the HUD has a frame");
            let size = iced::Size::new(
                frame.rect.width / frame.scale,
                frame.rect.height / frame.scale,
            );
            for dark in [false, true] {
                use iced::advanced::{Layout, layout, mouse, renderer::Headless, widget::Tree};
                app.system_dark = dark;
                let theme = crate::workspace::theme(dark);
                let mut element = crate::app::hud::view(&app);
                let mut renderer = iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(15.));
                let mut tree = Tree::new(element.as_widget());
                let node = element.as_widget_mut().layout(
                    &mut tree,
                    &renderer,
                    &layout::Limits::new(iced::Size::ZERO, size),
                );
                element.as_widget().draw(
                    &tree,
                    &mut renderer,
                    &theme,
                    &iced::advanced::renderer::Style {
                        text_color: theme.palette().text,
                    },
                    Layout::new(&node),
                    mouse::Cursor::Unavailable,
                    &iced::Rectangle::with_size(size),
                );
                let pixels = renderer.screenshot(
                    iced::Size::new(size.width as u32, size.height as u32),
                    1.,
                    theme.palette().background,
                );
                image::save_buffer(
                    directory.join(if dark { "hud-dark.png" } else { "hud-light.png" }),
                    &pixels,
                    size.width as u32,
                    size.height as u32,
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
        }

        struct FindCopy(Option<iced::Rectangle>);
        impl iced::advanced::widget::Operation for FindCopy {
            fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
                visit(self);
            }
            fn text(
                &mut self,
                _: Option<&iced::advanced::widget::Id>,
                bounds: iced::Rectangle,
                content: &str,
            ) {
                if content == crate::message_menu::COPY_LABEL {
                    self.0 = Some(bounds);
                }
            }
        }

        /// The HUD grows by a fixed seed when the inline menu opens. Verify the
        /// actual command is inside that height rather than clipped at the edge.
        #[test]
        fn the_inline_copy_command_fits_the_reserved_window_height() {
            let (mut app, _) = app_with_hud();
            let _ = app.update(Message::OpenMessageMenu(
                MESSAGE_ID,
                Some(iced::Point::new(80., 30.)),
            ));
            let frame = app.hud_state.current.expect("the HUD has a frame");
            let size = iced::Size::new(
                frame.rect.width / frame.scale,
                frame.rect.height / frame.scale,
            );
            let mut ui = crate::app::hud::view(&app);
            let mut tree = iced::advanced::widget::Tree::new(ui.as_widget());
            let renderer = iced::Renderer::new(iced::Font::DEFAULT, iced::Pixels(15.));
            let node = ui.as_widget_mut().layout(
                &mut tree,
                &renderer,
                &iced::advanced::layout::Limits::new(iced::Size::ZERO, size),
            );
            let mut find = FindCopy(None);
            ui.as_widget_mut().operate(
                &mut tree,
                iced::advanced::Layout::new(&node),
                &renderer,
                &mut find,
            );
            let command = find.0.expect("the Copy message command is laid out");
            assert!(
                command.y + command.height <= size.height,
                "command {command:?} must fit the seeded HUD height {size:?}"
            );
        }
    }
}

#[cfg(test)]
mod shared_progress_tests {
    use super::*;
    use crate::progress::{
        ProgressBarStyle, hud_finishing, hud_finishing_background,
    };
    use iced::advanced::renderer::Headless;
    use iced::advanced::{Layout, layout, mouse, renderer, widget::Tree};
    use iced::{Color, Font, Pixels, Rectangle, Size};

    fn shot(mut element: iced::Element<'_, Message>, dark: bool, size: Size) -> Vec<u8> {
        let mut renderer = iced::Renderer::new(Font::DEFAULT, Pixels(15.));
        let mut tree = Tree::new(element.as_widget());
        let layout = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
        let bounds = Rectangle::with_size(size);
        let theme = super::super::theme(dark);
        element.as_widget().draw(
            &tree,
            &mut renderer,
            &theme,
            &renderer::Style { text_color: theme.palette().text },
            Layout::new(&layout),
            mouse::Cursor::Unavailable,
            &bounds,
        );
        renderer.screenshot(
            Size::new((size.width * 2.) as u32, (size.height * 2.) as u32),
            2.,
            Color::WHITE,
        )
    }

    fn contrast_ratio(foreground: [u8; 4], background: [u8; 4]) -> f64 {
        fn luminance(color: [u8; 4]) -> f64 {
            let channel = |value: u8| {
                let value = f64::from(value) / 255.;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(color[0])
                + 0.7152 * channel(color[1])
                + 0.0722 * channel(color[2])
        }
        let first = luminance(foreground);
        let second = luminance(background);
        (first.max(second) + 0.05) / (first.min(second) + 0.05)
    }

    fn pixel(pixels: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let index = (y * width + x) * 4;
        [
            pixels[index],
            pixels[index + 1],
            pixels[index + 2],
            pixels[index + 3],
        ]
    }

    fn completed_finishing() -> Finishing {
        let mut finishing = Finishing::default();
        finishing.start("fixture".into(), String::new());
        finishing.progress(
            "fixture",
            local_asr::DecodeProgress {
                completed: 4,
                total: 4,
            },
            Instant::now(),
        );
        finishing
    }

    #[test]
    fn inline_labels_keep_strong_contrast_in_both_styles_and_themes() {
        for style in ProgressBarStyle::ALL {
            for dark in [false, true] {
                for width in [100., 200.] {
                    let finishing = completed_finishing();
                    let take = finishing.visible(false).unwrap();
                    assert_eq!(take.fraction_at(Instant::now()), Some(1.0));
                    let foreground = shot(
                        hud_finishing(take, width, style),
                        dark,
                        Size::new(width, 28.),
                    );
                    let background = shot(
                        hud_finishing_background(take, style),
                        dark,
                        Size::new(width, 28.),
                    );
                    let physical_width = (width * 2.) as usize;
                    assert_eq!(foreground.len(), background.len());
                    assert_eq!(foreground.len(), physical_width * 56 * 4);
                    for (name, start, end) in [
                        ("left title", 0, physical_width / 2),
                        ("right measurement", physical_width / 2, physical_width),
                    ] {
                        let mut strongest: f64 = 0.;
                        let mut strong_pixels = 0usize;
                        for y in 0..56 {
                            for x in start..end {
                                let ratio = contrast_ratio(
                                    pixel(&foreground, physical_width, x, y),
                                    pixel(&background, physical_width, x, y),
                                );
                                strongest = strongest.max(ratio);
                                if ratio >= 4.5 {
                                    strong_pixels += 1;
                                }
                            }
                        }
                        assert!(
                            strongest >= 4.5 && strong_pixels >= 8,
                            "{name} contrast {strongest:.2} with {strong_pixels} pixels >= 4.5 for {style:?} dark={dark} width={width}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn stale_finalization_hud_shows_estimate_unavailable_for_both_styles() {
        use utterlane_desktop::finalization::{
            SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
        };
        for style in ProgressBarStyle::ALL {
            let start = Instant::now() - Duration::from_secs(8);
            let mut finishing = Finishing::default();
            finishing.begin_at("fixture".into(), String::new(), None, start);
            finishing.speech(
                "fixture",
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Started(SavedSpeechPass {
                        kind: SpeechPassKind::UnsafeJoin,
                        frames: 1_000,
                        sample_rate: 100,
                        measured_audio_per_wall: Some(2.0),
                        reused_suffix_frames: 0,
                    }),
                },
                start,
            );
            finishing.speech(
                "fixture",
                SpeechPassEvent {
                    attempt: 1,
                    update: SpeechPassUpdate::Decoder { completed: 1, total: 4 },
                },
                start + Duration::from_secs(2),
            );
            let take = finishing.visible(false).unwrap();
            assert!(take.estimate_unavailable_at(Instant::now()));
            let ui = hud_finishing(take, 200., style);
            let words = crate::surfaces::surface_words(ui);
            assert!(words.iter().any(|word| word == "Estimate unavailable"), "{style:?}: {words:?}");
            assert!(words.iter().all(|word| !word.starts_with('~')), "{style:?}: {words:?}");
            assert!(
                words.iter().any(|word| word == "25%"),
                "the measured percentage remains visible ({style:?}): {words:?}"
            );
        }
    }

    #[test]
    fn hud_view_renders_the_reason_row_and_measured_track_for_both_styles_and_themes() {
        use utterlane_desktop::finalization::{
            SavedSpeechPass, SpeechPassEvent, SpeechPassKind, SpeechPassUpdate,
        };
        let directory = tempfile::tempdir().unwrap();
        let (mut app, _) = App::boot(&crate::launch::Options {
            root: Some(directory.path().to_owned()),
            tray: false,
            shortcuts: false,
            startup: false,
            help: false,
        });
        app.hud = Some(iced::window::Id::unique());
        app.workspace.active = false;
        app.workspace.can_stop = false;
        const REASON: &str = "Reprocessing audio: live segments could not be joined reliably.";
        for style in ProgressBarStyle::ALL {
            let _ = app.update(Message::Preferences(
                crate::preferences::Message::ProgressBarStyle(style)
            ));
            assert_eq!(app.prefs.progress_bar_style(), style);
            for dark in [false, true] {
                app.system_dark = dark;
                app.hud_finishing = Finishing::default();
                let start = Instant::now() - Duration::from_secs(2);
                app.hud_finishing
                    .begin_at("fixture".into(), String::new(), None, start);
                app.hud_finishing.speech(
                    "fixture",
                    SpeechPassEvent {
                        attempt: 1,
                        update: SpeechPassUpdate::Started(SavedSpeechPass {
                            kind: SpeechPassKind::UnsafeJoin,
                            frames: 1_000,
                            sample_rate: 100,
                            measured_audio_per_wall: Some(2.0),
                            reused_suffix_frames: 0,
                        }),
                    },
                    start,
                );
                app.hud_finishing.speech(
                    "fixture",
                    SpeechPassEvent {
                        attempt: 1,
                        update: SpeechPassUpdate::Decoder { completed: 1, total: 4 },
                    },
                    start + Duration::from_secs(1),
                );
                assert!(app.hud_has_output(), "reason makes the HUD output row visible");
                let words = crate::surfaces::surface_words(crate::app::hud::view(&app));
                assert!(
                    words.iter().any(|word| word == REASON),
                    "reason row must be rendered for {style:?} dark={dark}: {words:?}"
                );
                assert!(
                    words.iter().any(|word| word == "25%"),
                    "percentage label must accompany the separate track for {style:?} dark={dark}: {words:?}"
                );
                let take = app.hud_finishing.visible(false).unwrap();
                assert!(take.reason().is_some());
                let track = shot(
                    hud_finishing(take, 220., style),
                    dark,
                    Size::new(220., 28.),
                );
                assert!(track.iter().any(|channel| *channel != 255));
            }
        }
    }
}
