use super::*;
use crate::gnome_hud::layer_host::{Host, Interactivity};

fn visible() -> Snapshot {
    Snapshot {
        instance: "publisher".into(),
        revision: 1,
        generation: 1,
        epoch: 5,
        visible: true,
        capture: Capture::Idle,
        caption: Some("Synthetic caption".into()),
        ..Snapshot::default()
    }
}

fn mapped(version: u32, at: Instant) -> Host {
    let mut host = Host::new(version).unwrap();
    assert!(host.snapshot(visible(), at));
    assert!(host.configured());
    assert!(host.mapped(at));
    host
}

#[test]
fn a_layer_role_is_required_and_no_view_is_reported_before_the_native_map() {
    let now = Instant::now();
    assert!(Host::new(0).is_none());
    let mut host = Host::new(4).unwrap();
    assert!(host.snapshot(visible(), now));
    assert!(!host.mapped(now));
    assert!(!host.view(300).mapped);
    assert_eq!(host.view(300).width, 0);
    assert_eq!(host.interactivity(), Interactivity::None);
    assert!(host.configured());
    assert!(!host.view(300).mapped);
    assert!(host.mapped(now));
    assert!(host.view(300).mapped);
    host.closed();
    assert!(host.presentation().is_none());
    assert!(!host.view(300).mapped);
    assert!(!host.mapped(now));
}

#[test]
fn state_generation_and_hidden_transition_clear_old_paint() {
    let now = Instant::now();
    let mut host = mapped(4, now);
    let frame = Frame {
        generation: 1,
        sequence: 3,
        levels: vec![0.25, 0.75],
        ..Frame::default()
    };
    assert!(host.frame(frame.clone()));
    assert!(!host.frame(Frame {
        sequence: 2,
        ..frame.clone()
    }));
    assert_eq!(host.presentation().unwrap().1.unwrap().levels, [0.25, 0.75]);
    assert!(host.snapshot(
        Snapshot {
            revision: 2,
            generation: 2,
            ..visible()
        },
        now
    ));
    assert!(host.presentation().unwrap().1.is_none());
    assert!(!host.frame(Frame {
        sequence: 4,
        ..frame
    }));
    assert!(host.snapshot(
        Snapshot {
            revision: 3,
            generation: 3,
            visible: false,
            ..visible()
        },
        now
    ));
    assert!(host.presentation().is_none());
    assert!(!host.view(300).mapped);
    assert!(host.snapshot(
        Snapshot {
            revision: 4,
            generation: 4,
            ..visible()
        },
        now
    ));
    assert!(!host.mapped(now), "remap needs a fresh configure");
    assert!(host.configured() && host.mapped(now));
}

#[test]
fn keyboard_control_is_explicit_versioned_and_waits_for_the_seat() {
    let now = Instant::now();
    let wanted = Snapshot {
        revision: 2,
        keyboard_wanted: true,
        keyboard_serial: 1,
        ..visible()
    };
    let mut old = mapped(3, now);
    assert!(old.snapshot(wanted.clone(), now));
    assert_eq!(old.interactivity(), Interactivity::None);
    assert_eq!(old.view(0).keyboard, Keyboard::Unavailable);

    let mut host = mapped(4, now);
    assert!(!host.keyboard_entered(now));
    assert!(host.snapshot(wanted.clone(), now));
    assert_eq!(host.interactivity(), Interactivity::OnDemand);
    assert_eq!(host.view(0).keyboard, Keyboard::Pending);
    assert!(host.keyboard_entered(now));
    assert_eq!(host.view(0).keyboard, Keyboard::Focused);
    let leave = host.release_keyboard().unwrap();
    assert_eq!(leave.command, Command::KeyboardLeave(1));
    assert_eq!(host.interactivity(), Interactivity::None);
    assert!(host.snapshot(
        Snapshot {
            revision: 3,
            ..wanted.clone()
        },
        now
    ));
    assert_eq!(
        host.interactivity(),
        Interactivity::None,
        "a late snapshot cannot reacquire focus"
    );
    assert!(host.snapshot(
        Snapshot {
            revision: 4,
            keyboard_serial: 2,
            ..wanted
        },
        now
    ));
    host.tick(now + Duration::from_secs(3));
    assert_eq!(host.interactivity(), Interactivity::None);
    assert_eq!(host.view(0).serial, 2);
    assert_eq!(host.view(0).keyboard, Keyboard::Unavailable);
}

#[test]
fn pointer_tap_uses_press_epoch_and_never_toggles_a_later_take() {
    let now = Instant::now();
    let mut host = mapped(4, now);
    assert!(host.capture_press(true, now));
    let start = host
        .capture_release(true, now + Duration::from_millis(20))
        .unwrap();
    assert_eq!((start.command, start.epoch), (Command::Record, 5));
    assert!(host.capture_press(true, now));
    assert!(host.snapshot(
        Snapshot {
            revision: 2,
            epoch: 6,
            capture: Capture::Recording,
            ..visible()
        },
        now
    ));
    assert!(host.capture_release(true, now).is_none());
    assert!(host.capture_press(false, now));
    assert!(
        host.capture_release(false, now).is_none(),
        "outside release is never a Stop"
    );
    assert!(host.capture_press(false, now));
    let stop = host.capture_release(true, now).unwrap();
    assert_eq!((stop.command, stop.epoch), (Command::Stop, 6));
}

#[test]
fn dot_hover_hold_and_cancel_are_separate_from_start() {
    let now = Instant::now();
    let mut host = mapped(4, now);
    host.pointer_hover(true, now);
    host.tick(now + Duration::from_millis(114));
    assert!(!host.view(0).hovered);
    host.tick(now + Duration::from_millis(115));
    assert!(host.view(0).hovered);
    host.pointer_hover(false, now);
    assert!(host.capture_press(true, now));
    host.tick(now + Duration::from_millis(999));
    assert!(!host.view(0).held);
    host.tick(now + Duration::from_secs(1));
    assert!(host.view(0).held);
    assert!(
        host.capture_release(true, now + Duration::from_secs(1))
            .is_none()
    );
    assert!(!host.view(0).held);
    assert!(host.capture_press(true, now));
    host.cancel_capture_press();
    assert!(host.capture_release(true, now).is_none());
}

#[test]
fn hiding_during_keyboard_control_cannot_restore_the_same_request_on_remap() {
    let now = Instant::now();
    let mut host = mapped(4, now);
    let requested = Snapshot {
        revision: 2,
        keyboard_serial: 1,
        keyboard_wanted: true,
        ..visible()
    };
    assert!(host.snapshot(requested.clone(), now));
    assert!(host.keyboard_entered(now));
    assert!(host.snapshot(
        Snapshot {
            revision: 3,
            generation: 2,
            visible: false,
            ..requested.clone()
        },
        now
    ));
    assert!(host.snapshot(
        Snapshot {
            revision: 4,
            generation: 3,
            ..requested
        },
        now
    ));
    assert!(host.configured() && host.mapped(now));
    assert_eq!(host.interactivity(), Interactivity::None);
}
