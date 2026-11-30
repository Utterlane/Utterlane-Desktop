use super::*;

pub(super) fn target() -> Target {
    Target {
        window: 100,
        focus: 101,
        thread: 22,
        process: 33,
        birth: 44,
        caret: [1, 2, 3, 4],
        selection: 23,
        change_epoch: None,
        text_length: None,
    }
}

#[test]
fn wrong_window_process_control_or_caret_never_receives_text() {
    let original = target();
    for current in [
        None,
        Some(Target {
            window: 200,
            ..target()
        }),
        Some(Target {
            focus: 202,
            ..target()
        }),
        Some(Target {
            process: 12,
            ..target()
        }),
        Some(Target {
            thread: 12,
            ..target()
        }),
        Some(Target {
            birth: 55,
            ..target()
        }),
        Some(Target {
            caret: [1, 2, 3, 5],
            ..target()
        }),
        Some(Target {
            selection: 24,
            ..target()
        }),
    ] {
        let result = route(&original, current.as_ref(), |_| {
            panic!("wrong destination received text")
        });
        assert_eq!(result, Insertion::Fallback(Fallback::TargetChanged));
    }
    assert_eq!(
        route(&original, Some(&target()), |_| Insertion::Submitted),
        Insertion::Submitted
    );
}

#[test]
fn an_automatic_ticket_rejects_an_intervening_change_even_when_focus_matches_again() {
    let original = Target { change_epoch: Some(10), text_length: Some(20), ..target() };
    let returned = Target { change_epoch: Some(11), ..original.clone() };
    assert_eq!(
        route(&original, Some(&returned), |_| panic!("stale input was submitted")),
        Insertion::Fallback(Fallback::TargetChanged)
    );
    let edited = Target { text_length: Some(30), ..original.clone() };
    assert_eq!(
        route(&original, Some(&edited), |_| panic!("changed field was submitted")),
        Insertion::Fallback(Fallback::TargetChanged)
    );
}

#[test]
fn editable_bindings_detect_conflicts_by_command_without_overwriting_the_previous_chord() {
    let mut bindings = Bindings::default();
    assert_eq!(bindings.get(Shortcut::Recents).to_string(), "Alt+Shift+V");
    let error = bindings
        .set(Shortcut::Notes, "shift+alt+v".parse().unwrap())
        .unwrap_err();
    assert!(error.to_string().contains("Transcript history"));
    assert_eq!(bindings.get(Shortcut::Notes).to_string(), "Alt+Shift+F9");
    for text in [
        "Ctrl+ArrowLeft",
        "F24",
        "Meta+Delete",
        "Ctrl+Alt+7",
        "Shift+F1",
    ] {
        let chord: Chord = text.parse().unwrap();
        bindings.set(Shortcut::Record, chord).unwrap();
        assert_eq!(bindings.get(Shortcut::Record).to_string(), text);
    }
    for invalid in [
        "V",
        "Shift+V",
        "Ctrl+Ctrl+A",
        "AltGraph+E",
        "F25",
        "F0",
        "Ctrl+KeyV",
        "Shift+",
        "F+1",
    ] {
        assert!(invalid.parse::<Chord>().is_err(), "{invalid}");
    }
}

#[test]
fn pointer_placement_respects_negative_origins_taskbar_and_small_work_areas() {
    let anchor = PointerAnchor {
        x: -24,
        y: 890,
        left: -1280,
        top: 40,
        right: 0,
        bottom: 900,
    };
    assert_eq!(anchor.placement(460, 320), Some((-460, 580, 460, 320)));
    assert_eq!(
        anchor.placement(u32::MAX, 2000),
        Some((-1280, 40, 1280, 860))
    );
    assert_eq!(anchor.placement(0, 40), None);
    assert_eq!(
        PointerAnchor {
            right: -1281,
            ..anchor
        }
        .placement(100, 100),
        None
    );
}

#[test]
fn appkit_retina_popup_flips_about_the_primary_display_after_fitting_on_the_pointer_display() {
    // Retina secondary screen to the left, extending below the primary. The Dock takes 50 points at the bottom (y=1500 in backing pixels).
    let anchor = PointerAnchor {
        x: -30,
        y: 1540,
        left: -2400,
        top: -400,
        right: 0,
        bottom: 1500,
    };
    assert_eq!(
        anchor.appkit_frame(2.0, 900.0, 440, 360),
        Some((-440.0, 150.0, 440.0, 360.0))
    );
    assert_eq!(
        anchor.appkit_frame(2.0, 900.0, 2000, 2000),
        Some((-1200.0, 150.0, 1200.0, 950.0))
    );
    assert_eq!(anchor.appkit_frame(0.0, 900.0, 440, 360), None);
}

#[test]
fn delivery_uncertainty_is_preserved_without_retry() {
    let mut calls = 0;
    let result = route(&target(), Some(&target()), |_| {
        calls += 1;
        Insertion::Unconfirmed
    });
    assert_eq!(result, Insertion::Unconfirmed);
    assert_eq!(calls, 1);
}
