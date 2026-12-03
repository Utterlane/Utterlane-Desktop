use hud_core::{Reveal, VISIBLE, Waveform};
use std::time::{Duration, Instant};

#[test]
fn waveform_columns_match_the_golden_audio_clock_sequence() {
    let start = Instant::now();
    let mut waveform = Waveform::new();
    waveform.observe(8, &[10, 20, 30, 40, 50, 60, 70, 80], start);

    // At 348 units, the Iced HUD uses a 6-unit sample pitch and draws every 3 units. Use the same positions any renderer would pass into the model, with the numbers fixed against the original Iced envelope.
    let columns_at = |waveform: &Waveform, now| {
        let frame = waveform.frame(now);
        let step = 348. / VISIBLE as f32;
        [0., 3., 6., 9., 15., 18.].map(|x| frame.level_at_x(x, step))
    };
    assert_eq!(
        columns_at(&waveform, start),
        [Some(25.), Some(20.), Some(15.), Some(10.), Some(10.), None]
    );
    assert_eq!(
        columns_at(&waveform, start + Duration::from_micros(12_500)),
        [
            Some(30.),
            Some(25.),
            Some(20.),
            Some(15.),
            Some(10.),
            Some(10.)
        ]
    );

    let batch = start + Duration::from_millis(100);
    let before = columns_at(&waveform, batch);
    waveform.observe(
        12,
        &[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 80, 60],
        batch,
    );
    let expected = [
        Some(65.),
        Some(60.),
        Some(55.),
        Some(50.),
        Some(40.),
        Some(35.),
    ];
    assert_eq!(before, expected);
    assert_eq!(columns_at(&waveform, batch), expected);
}

#[test]
fn waveform_redraws_keep_the_grid_and_stop_at_the_latest_measurement() {
    let start = Instant::now();
    let mut waveform = Waveform::new();
    waveform.observe(8, &[10, 20, 30, 40, 50, 60, 70, 80], start);

    let first = start + Duration::from_micros(16_667);
    assert_eq!(waveform.request_frame(start), Some(first));
    assert_eq!(
        waveform.request_frame(start + Duration::from_millis(10)),
        Some(first)
    );
    assert_eq!(
        waveform.request_frame(first),
        Some(start + Duration::from_micros(33_334))
    );
    // Sample just past the drain boundary; the original clock can round down at exactly 150 ms.
    assert_eq!(
        waveform.request_frame(start + Duration::from_millis(151)),
        None
    );
}

#[test]
fn reveal_reverses_from_the_painted_value_without_jumping() {
    let start = Instant::now();
    let mut reveal = Reveal::default();
    assert_eq!(reveal.at(start, false, false), 0.);
    assert_eq!(reveal.at(start, true, true), 0.);
    assert!(reveal.moving());

    let reverse = start + Duration::from_millis(90);
    assert_eq!(reveal.at(reverse, false, true), 0.5);
    assert!(reveal.moving());
    assert_eq!(
        reveal.at(reverse + Duration::from_millis(90), false, true),
        0.25
    );
    assert_eq!(
        reveal.at(reverse + Duration::from_millis(180), false, true),
        0.
    );
    assert!(!reveal.moving());
}

#[test]
fn reveal_can_start_expanded_without_animating_from_an_unpainted_dot() {
    let start = Instant::now();
    let mut reveal = Reveal::default();
    assert_eq!(reveal.at(start, true, false), 1.);
    assert!(!reveal.moving());
    assert_eq!(reveal.at(start + Duration::from_millis(45), true, true), 1.);
}
