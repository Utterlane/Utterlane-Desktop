//! Measured run for the shared finalization projection.
//!
//! The stage executor below advances audio work at known wall-clock rates and feeds the real
//! tracker through the same observations the service and UI use. It is a controlled wall-clock
//! run, not a model benchmark: model loading, CPU contention and speaker accuracy are out of
//! scope. Run with `cargo test --manifest-path crates/desktop/Cargo.toml --test finishing_estimate -- --ignored --nocapture`.

use std::{
    thread,
    time::{Duration, Instant},
};
use utterlane_desktop::finalization::{
    ASR_AUDIO_PER_WALL_SEED, FinishingPlan, FinishingProgress, SPEAKER_AUDIO_PER_WALL_SEED,
    StagePlan,
};

#[test]
#[ignore = "wall-clock measured run; invoke explicitly with --ignored"]
fn measured_projection_tracks_an_overlapped_take_at_each_quarter() {
    // Four seconds of live audio. Live speech is four times real time; live speakers are slower
    // than real time. The final passes process a one-second tail and two seconds of skipped
    // speaker audio.
    let live_audio: f64 = 4.0;
    let live_asr_rate: f64 = 4.0;
    let live_speaker_fast: f64 = 0.8;
    let live_speaker_slow: f64 = 0.64;
    let slowdown_at: f64 = 2.0;
    let final_asr_audio: f64 = 1.0;
    let final_speaker_audio: f64 = 2.0;
    let final_asr_rate: f64 = 4.0;
    let final_speaker_rate: f64 = 0.64;

    let live_speaker_at = |elapsed: f64| {
        if elapsed <= slowdown_at {
            elapsed * live_speaker_fast
        } else {
            (slowdown_at * live_speaker_fast + (elapsed - slowdown_at) * live_speaker_slow)
                .min(live_audio)
        }
    };
    let live_wall =
        slowdown_at + (live_audio - slowdown_at * live_speaker_fast).max(0.0) / live_speaker_slow;
    let final_asr_wall = final_asr_audio / final_asr_rate;
    let final_speaker_wall = final_speaker_audio / final_speaker_rate;
    let total_wall = live_wall + final_asr_wall + final_speaker_wall;

    let plan = FinishingPlan::new(
        16_000,
        StagePlan::from_seconds(live_audio, 0.0, ASR_AUDIO_PER_WALL_SEED),
    )
    .with_live_speakers(Some(StagePlan::from_seconds(
        live_audio,
        0.0,
        SPEAKER_AUDIO_PER_WALL_SEED,
    )))
    .with_final_asr(Some(StagePlan::from_seconds(
        final_asr_audio,
        0.0,
        live_asr_rate,
    )))
    .with_final_speakers(Some(StagePlan::from_seconds(
        final_speaker_audio,
        0.0,
        live_speaker_fast,
    )));
    let mut progress = FinishingProgress::new(plan);
    let started = Instant::now();
    let mut last = started;
    let mut last_live_asr = 0.0;
    let mut last_live_speaker = 0.0;
    let mut last_final_asr = 0.0;
    let mut last_final_speaker = 0.0;
    let targets = [0.25, 0.5, 0.75, 1.0];
    let mut next_target = 0;
    let mut rows = Vec::new();
    let mut last_fraction = 0.0;

    while started.elapsed().as_secs_f64() < total_wall + 0.25 {
        let elapsed = started.elapsed().as_secs_f64();
        let now = Instant::now();
        let wall_step = now.saturating_duration_since(last);
        last = now;

        let live_asr_audio = (elapsed * live_asr_rate).min(live_audio);
        let live_speaker_audio = live_speaker_at(elapsed);
        let asr_delta = live_asr_audio - last_live_asr;
        let speaker_delta = live_speaker_audio - last_live_speaker;
        if asr_delta > 0.0 {
            progress.measure_live_asr(Duration::from_secs_f64(asr_delta), wall_step);
            last_live_asr = live_asr_audio;
        }
        if speaker_delta > 0.0 {
            progress.measure_live_speakers(Duration::from_secs_f64(speaker_delta), wall_step);
            last_live_speaker = live_speaker_audio;
        }
        progress.observe_live_asr(Duration::from_secs_f64(live_asr_audio));
        progress.observe_live_speakers(Duration::from_secs_f64(live_speaker_audio));

        if elapsed > live_wall {
            let final_elapsed = elapsed - live_wall;
            let final_asr_audio = (final_elapsed * final_asr_rate).min(final_asr_audio);
            let speaker_elapsed = (final_elapsed - final_asr_wall).max(0.0);
            let final_speaker_audio =
                (speaker_elapsed * final_speaker_rate).min(final_speaker_audio);
            let asr_delta = final_asr_audio - last_final_asr;
            let speaker_delta = final_speaker_audio - last_final_speaker;
            if asr_delta > 0.0 || final_elapsed >= final_asr_wall {
                progress.observe_final_asr(
                    (final_asr_audio * 16_000.0) as u64,
                    (final_asr_audio.max(1.0) * 16_000.0) as u64,
                    now,
                );
                last_final_asr = final_asr_audio;
            }
            if speaker_delta > 0.0 || final_elapsed >= final_asr_wall + final_speaker_wall {
                progress.observe_final_speakers(
                    (final_speaker_audio * 16_000.0) as u64,
                    (final_speaker_audio.max(1.0) * 16_000.0) as u64,
                    now,
                );
                last_final_speaker = final_speaker_audio;
            }
            if final_elapsed >= final_asr_wall {
                progress.finish_final_asr();
            }
            if final_elapsed >= final_asr_wall + final_speaker_wall {
                progress.finish_final_speakers();
            }
        }

        let projection = progress.projection();
        assert!(
            projection.fraction >= last_fraction,
            "projection went backwards at {elapsed:.2}s"
        );
        last_fraction = projection.fraction;

        if next_target < targets.len() && elapsed >= total_wall * targets[next_target] {
            let predicted = projection.remaining.as_secs_f64();
            let actual = (total_wall - elapsed).max(0.0);
            let error = if actual > 0.01 {
                (predicted - actual).abs() / actual * 100.0
            } else {
                predicted * 100.0
            };
            rows.push((targets[next_target], elapsed, predicted, actual, error));
            next_target += 1;
        }
        if elapsed >= total_wall {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    progress.finish();
    assert_eq!(progress.projection().fraction, 1.0);
    assert_eq!(rows.len(), 4, "every quarter must be observed");
    for (quarter, elapsed, predicted, actual, error) in &rows {
        println!(
            "at {:>3.0}% (t={elapsed:.2}s): predicted {predicted:.2}s remaining, actual {actual:.2}s, error {error:.1}%",
            quarter * 100.0
        );
        assert!(*error < 20.0, "{quarter}: {error:.1}%");
    }
}
