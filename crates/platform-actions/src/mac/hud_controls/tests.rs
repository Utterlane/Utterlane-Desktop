use super::*;

#[test]
fn opening_state_keeps_stop_available_and_announces_the_real_status_without_recording() {
    assert_eq!(
        HudCaptureState::from_workspace(false, true, false),
        HudCaptureState::Opening
    );
    assert_eq!(
        HudCaptureState::from_workspace(true, true, false),
        HudCaptureState::Recording
    );
    assert_eq!(
        HudCaptureState::from_workspace(false, false, true),
        HudCaptureState::Idle
    );
    assert_eq!(
        HudCaptureState::from_workspace(false, false, false),
        HudCaptureState::Unavailable
    );
    let opening = HudCaptureState::Opening;
    assert!(opening.allows(HudAction::Stop));
    assert!(opening.allows(HudAction::CancelRecording));
    assert!(!opening.allows(HudAction::Record));
    let audio = "Opening sources; awaiting first saved audio block";
    let lecture = "Opening Lecture sources · no audio or captions retained";
    assert_eq!(announcement(opening, false, audio, None), audio);
    assert_eq!(announcement(opening, false, lecture, None), lecture);
    assert_eq!(announcement(opening, false, "", None), "Opening audio input");
    assert_ne!(announcement(opening, false, audio, None), "Recording controls active");
    assert_eq!(
        announcement(HudCaptureState::Recording, false, "Recording", None),
        "Recording controls active"
    );
    assert_eq!(
        announcement(HudCaptureState::Idle, false, "Ready", None),
        "Floating controls ready"
    );
    assert_eq!(
        announcement(HudCaptureState::Unavailable, false, "Unavailable", None),
        "Recording unavailable"
    );
}

#[test]
fn recognition_announcements_follow_stage_without_narrating_each_preview() {
    let active = HudCaptureState::Recording;
    assert_eq!(
        announcement(active, false, "Preparing live recognition", None),
        "Preparing live recognition"
    );
    assert_eq!(
        announcement(active, false, "Listening for a caption", None),
        "Recording · Live recognition"
    );
    assert_eq!(
        announcement(active, false, "Draft caption · Recognizing a local segment", None),
        "Recording · Live recognition"
    );
    assert_eq!(
        announcement(
            active,
            false,
            "Live recognition failed: synthetic diagnostic",
            None
        ),
        "Live recognition unavailable"
    );
    assert_eq!(
        announcement(HudCaptureState::Idle, true, "Ready", None),
        "Transcribing"
    );
    assert_eq!(
        announcement(
            active,
            false,
            "Recording",
            Some("Click again to cancel recording within 2 s")
        ),
        "Click again to cancel recording within 2 s"
    );
}

#[test]
fn each_resize_handle_keeps_the_opposite_edges_fixed() {
    let frame = [-720., -80., 400., 160.];
    let area = [-800., -120., 800., 600.];
    for (point, edge, expected) in [
        ([3., 156.], Edge::NW, [-735., -80., 415., 180.]),
        ([200., 157.], Edge::N, [-720., -80., 400., 180.]),
        ([398., 155.], Edge::NE, [-720., -80., 385., 180.]),
        ([397., 80.], Edge::E, [-720., -80., 385., 160.]),
        ([397., 4.], Edge::SE, [-720., -60., 385., 140.]),
        ([200., 3.], Edge::S, [-720., -60., 400., 140.]),
        ([5., 4.], Edge::SW, [-735., -60., 415., 140.]),
        ([3., 80.], Edge::W, [-735., -80., 415., 160.]),
    ] {
        assert_eq!(Edge::at([400., 160.], point), Some(edge));
        assert_eq!(edge.resize(frame, [-15., 20.], [260., 80.], area), expected);
    }
    assert_eq!(Edge::at([400., 160.], [100., 100.]), None);
    assert_eq!(
        Edge::NW.resize(frame, [-900., 800.], [260., 80.], area),
        [-800., -80., 480., 560.]
    );
}

#[test]
fn layout_fits_each_scale_and_keeps_dot_at_the_bar_center() {
    let area = [-1500., -500., 1600., 800.];
    for scale in [0.5, 1., 3.] {
        let panel = HudGeometry::fit(area, [-400., -150.], [400., 40.], scale, 0.).unwrap();
        assert_eq!(panel.scale, scale);
        let with_output = HudGeometry::fit(area, [-400., -150.], [400., 40.], scale, 40.).unwrap();
        assert_eq!(panel.frame(0.), with_output.frame(0.));
        let halfway = with_output.frame(0.5);
        assert!(halfway[2] > with_output.frame(0.)[2]);
        assert!(halfway[2] < with_output.frame(1.)[2]);
    }
    let narrow =
        HudGeometry::fit([-240., 0., 240., 300.], [-120., 150.], [540., 40.], 3., 64.).unwrap();
    assert!(narrow.scale < 1.);
    assert!(narrow.frame(1.)[2] <= 240.);
    assert!(narrow.frame(1.)[3] <= 300.);
}

#[test]
fn waveform_painter_uses_the_w1_golden_columns_at_the_same_logical_width() {
    let t = Instant::now();
    let mut wave = Waveform::new();
    wave.observe(8, &[10, 20, 30, 40, 50, 60, 70, 80], t);
    let columns = |time| waveform_columns(wave.frame(time), 348.).collect::<Vec<_>>();
    let levels = |time| {
        let frame = columns(time);
        [0., 3., 6., 9., 15., 18.].map(|offset| {
            frame
                .iter()
                .find(|(x, _)| *x == 347. - offset)
                .map(|(_, level)| *level)
        })
    };
    assert_eq!(
        levels(t),
        [Some(25.), Some(20.), Some(15.), Some(10.), Some(10.), None]
    );
    assert_eq!(
        levels(t + Duration::from_micros(12_500)),
        [
            Some(30.),
            Some(25.),
            Some(20.),
            Some(15.),
            Some(10.),
            Some(10.)
        ],
    );
}

#[test]
fn hover_and_hold_use_independent_deadlines_and_releases() {
    let t = Instant::now();
    let ms = |value| t + Duration::from_millis(value);
    let mut mouse = DotGesture::default();
    mouse.hover(true, t);
    assert!(!mouse.advance(ms(114)));
    assert!(mouse.advance(ms(115)));
    mouse.hover(false, ms(116));
    mouse.press([0., 0.], t);
    assert!(!mouse.advance(ms(999)));
    assert_eq!(mouse.release([0., 0.], true, ms(999)), DotRelease::Record);
    mouse.press([0., 0.], t);
    assert_eq!(mouse.release([0., 0.], true, ms(1000)), DotRelease::Held);
    mouse.press([0., 0.], t);
    assert!(!mouse.advance(ms(999)));
    assert!(mouse.advance(ms(1000)));
    assert!(mouse.held());
    assert_eq!(mouse.release([40., 15.], false, ms(1001)), DotRelease::Held);
    mouse.press([0., 0.], t);
    assert_eq!(mouse.release([0., 0.], false, t), DotRelease::None);
    mouse.press([0., 0.], t);
    mouse.moved([9., 0.]);
    mouse.moved([0., 0.]);
    assert_eq!(mouse.release([0., 0.], true, t), DotRelease::None);
    mouse.press([0., 0.], t);
    mouse.cancel();
    assert_eq!(mouse.release([0., 0.], true, t), DotRelease::None);
}

#[test]
fn display_ticks_consume_at_most_one_slot_and_fallback_stays_single() {
    for hz in [60., 120., 144.] {
        let start = Instant::now();
        let mut clock = FrameClock::default();
        clock.start(start, true);
        let ticks = (1..=hz as u32)
            .filter(|n| {
                let now = start + Duration::from_secs_f64(f64::from(*n) / hz);
                clock.tick(now, true)
            })
            .count();
        assert!((59..=60).contains(&ticks), "{hz} Hz produced {ticks}");
    }
    let t = Instant::now();
    let mut clock = FrameClock::default();
    assert_eq!(clock.deadline(), None);
    clock.start(t, true);
    assert!(!clock.stalled(t + Duration::from_millis(249)));
    assert!(clock.stalled(t + Duration::from_millis(250)));
    clock.start(t, false);
    assert!(!clock.tick(t + FRAME, true));
    assert!(clock.tick(t + FRAME, false));
    assert!(!clock.tick(t + FRAME, false));
    clock.stop();
    assert!(!clock.tick(t + FRAME * 2, false));
    clock.start(t + FRAME * 2, true);
    assert!(!clock.tick(t + FRAME * 2, true));
}

#[test]
fn the_meter_never_reuses_existing_levels_for_a_new_take_before_update() {
    let t = Instant::now();
    let mut meter = HudMeter::default();
    meter.observe(Some(1), true, (10, &[45; 10]), t);
    assert_eq!(meter.wave.frame(t).level_at_x(0., 3.), Some(45.));
    meter.observe(Some(2), true, (10, &[45; 10]), t);
    meter.observe(Some(2), true, (10, &[45; 10]), t);
    assert_eq!(meter.wave.frame(t).level_at_x(0., 3.), None);
    meter.observe(Some(2), true, (0, &[]), t);
    meter.observe(Some(2), true, (10, &[45; 10]), t);
    assert_eq!(meter.wave.frame(t).level_at_x(0., 3.), Some(45.));
    meter.observe(Some(2), false, (10, &[45; 10]), t);
    assert_eq!(meter.wave.frame(t).level_at_x(0., 3.), None);
}
