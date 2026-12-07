use super::*;

#[test]
fn empty_direct_text_is_accepted_without_desktop_access() {
    assert_eq!(type_text(""), Insertion::Submitted);
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn direct_text_refuses_editing_controls_before_sending_the_prefix() {
    for text in ["keep\u{8}", "keep\u{7f}", "keep\0", "keep\u{1b}"] {
        assert_eq!(
            type_text_with(text, |_| panic!("there must be no partial submission")),
            Insertion::Fallback(Fallback::InputBlocked)
        );
    }
}

#[test]
fn clipboard_write_is_exclusive_through_paste_submission() {
    let assert_exclusive = || {
        assert!(matches!(
            CLIPBOARD_WRITER.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
    };
    let submitted = copy_and_paste(
        "Selected transcript",
        |text| {
            assert_exclusive();
            assert_eq!(text, "Selected transcript");
            Ok(())
        },
        || {
            assert_exclusive();
            Insertion::Submitted
        },
    );
    assert_eq!(submitted, Insertion::Submitted);

    let failed = copy_and_paste(
        "Unavailable transcript",
        |_| Err(io::Error::other("clipboard unavailable")),
        || panic!("cannot paste after a failed clipboard write"),
    );
    assert_eq!(failed, Insertion::Fallback(Fallback::ClipboardUnavailable));
}

#[test]
fn editable_bindings_detect_conflicts_by_command_without_overwriting_the_previous_chord() {
    let mut bindings = Bindings::default();
    assert_eq!(bindings.get(Shortcut::Recents).unwrap().to_string(), "Alt+Shift+V");
    let error = bindings
        .set(Shortcut::Notes, "shift+alt+v".parse().unwrap())
        .unwrap_err();
    assert!(error.to_string().contains("Transcript history"));
    assert_eq!(bindings.get(Shortcut::Notes).unwrap().to_string(), "Alt+Shift+F9");
    let error = bindings.set(Shortcut::Record, "Alt+Shift+K".parse().unwrap()).unwrap_err();
    assert!(error.to_string().contains("Keyboard control"));
    let error = bindings.set(Shortcut::KeyboardControl, "Ctrl+Space".parse().unwrap()).unwrap_err();
    assert!(error.to_string().contains("Record or stop"));
    for text in [
        "Ctrl+ArrowLeft",
        "F24",
        "Meta+Delete",
        "Ctrl+Alt+7",
        "Shift+F1",
    ] {
        let chord: Chord = text.parse().unwrap();
        bindings.set(Shortcut::Record, chord).unwrap();
        assert_eq!(bindings.get(Shortcut::Record).unwrap().to_string(), text);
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
fn picker_next_to_hud_uses_free_space_without_crossing_the_work_area() {
    let work_area = PointerAnchor { x: -800, y: 450, left: -1000, top: 40, right: -200, bottom: 640 };
    let below = work_area.adjacent_to(-910, 100, 145, 8, 340);
    assert_eq!(below.placement(416, 340), Some((-910, 153, 416, 340)));
    let above = work_area.adjacent_to(-380, 520, 565, 8, 340);
    assert_eq!(above.placement(416, 340), Some((-616, 172, 416, 340)));
    assert_eq!(above.placement(1000, 1000), Some((-1000, 40, 800, 600)));
}

#[test]
fn tray_menu_table_names_settings_and_the_dashboard_without_touching_a_take() {
    use super::*;

    let labels: Vec<_> = TrayEntry::ALL.iter().map(|entry| entry.label()).collect();
    assert_eq!(
        labels,
        ["Utterlane Dashboard", "Settings", "Show HUD", "Quit Utterlane"]
    );
    assert!(
        !labels.iter().any(|label| label.contains("Restore Utterlane")),
        "the retired tray label must not return"
    );
    // A native click must recover exactly the row that was displayed.
    for entry in TrayEntry::ALL {
        assert_eq!(TrayEntry::from_id(entry.id()), Some(entry));
    }
    assert_eq!(TrayEntry::from_id(0), None);
    assert_eq!(TrayEntry::from_id(5), None);
    assert_eq!(
        TrayEntry::ALL.map(TrayEntry::intent),
        [
            Intent::Restore,
            Intent::Settings,
            Intent::ShowHud,
            Intent::Quit,
        ]
    );
    // Opening the tray never starts capture, dictation or a HUD keyboard visit.
    assert!(TrayEntry::ALL.into_iter().all(|entry| !matches!(
        entry.intent(),
        Intent::ToggleRecording | Intent::Notes | Intent::KeyboardControl
    )));
}
