# Stage-weighted finalization progress and remaining time

**Status:** implemented on `feature/finishing-estimate`, branched from Desktop `main` at `26c10e2`; not merged.

## Problem

The HUD and workspace reported final decode progress only after Stop. They ignored live speaker work that could still drain, and they did not reserve weight for an enabled final speaker pass. A slow speaker stage could therefore leave the bar near 90 percent and then jump at the end, and the two surfaces could disagree about the remaining time.

## Stages and order

A take can still run four stages before it is fully finalized:

1. **Live ASR during capture.** Completed work is the committed or verified-reusable prefix; the remainder is the captured audio not yet recognized.
2. **Live speaker labeling during capture.** It overlaps live ASR and yields to speech. The follower reports source frames read, 16 kHz frames processed, an audio-seconds-per-wall-second rate and the frames a future adaptive schedule deliberately skipped.
3. **Final ASR.** It runs only for the audio the live path did not prove reusable, or for the whole source when the user enabled a full final decode.
4. **Final speaker labeling.** It runs only when speaker labels are enabled, the take retains text, and the result needs a later pass: either the verified replay path labels the whole source, or an adaptive live schedule skipped audio that the final pass must revisit. A live-owned result with no skipped audio adds no final speaker stage.

Live ASR and live speakers overlap, so their remaining wall time is the **larger** of the two. The final stages add **serially** after Stop. A disabled stage is absent from the plan; it contributes neither weight nor time.

## Throughput learning

Each stage keeps an `audio seconds / wall second` estimate. A conservative seed is used until a window is measured:

- speech: `1.0` (the loaded model may be faster, but an optimistic seed would mislead),
- speakers: `0.5` (the recorded Meeting baseline was about `0.756`, so the seed leaves room for slower machines).

A measured window updates the estimate with an exponential moving average. The sample is clamped to one quarter and four times the current estimate before the update, so a single stalled or unusually fast window cannot dominate. Final ASR starts from the measured live speech rate; final speakers start from the measured live speaker rate. Progress events for the final passes teach their own rates with the same clamp.

## Projection

For each enabled stage:

```
remaining_wall = remaining_audio / rate
total_wall     = total_audio / rate
```

`live_remaining` is `max(live_asr_remaining, live_speaker_remaining)`. `live_total` is the matching `max`. The final stages contribute their own remaining and total wall time.

```
remaining = live_remaining + final_asr_remaining + final_speaker_remaining
total     = live_total + final_asr_total + final_speaker_total
fraction  = clamp(1 - remaining / total, 0, 1)
```

The fraction is monotone within a take. If a newly measured slow stage lowers the raw ratio, the displayed fraction stays where it was and the remaining time rises immediately. This is deliberate: the bar must not move backwards, and the user must see the slower estimate before the final pass starts.

A full final decode replaces the final ASR total with the full source duration while keeping the earlier estimate for that amount of work. The fraction does not reset; the remaining time reflects the new work.

## Surfaces

- `FinishingProgress` and `FinishingProjection` live in `crates/desktop/src/finalization.rs`, independent of Iced and of any platform.
- `Update::HudFinishing` carries the frozen plan. `Update::HudProgress`, `Update::HudSpeakerProgress` and `Update::HudLiveSpeaker` feed the same tracker. A take keeps its finalization display until its queued speaker request finishes, and live speaker counters continue updating while the final label worker drains the last audio.
- The HUD finalization bar and the workspace card read one projection. The workspace card shows `Transcribing`, the whole percent and the same two-unit clock text (`30s`, `1min 30s`, `1h 30min`) above the measured track.
- A plan-less finalization still shows decoder-only progress through a narrow fallback; the shared tracker remains the product path.

## Tests and measured run

Unit tests cover EMA updates and clamping, overlap projection, final-pass inclusion and exclusion, zero-work plans, clamping and monotonicity, and a slow final speaker stage that is weighted before it runs. HUD tests cover two-unit formatting and the slow-stage case; a pixel test checks the workspace card in both themes.

The measured run is `crates/desktop/tests/finishing_estimate.rs`, invoked with `--ignored`. It advances four seconds of live audio at four-times speech and a speaker stage that slows from `0.8` to `0.64` audio/wall after two seconds, then runs a one-second final ASR tail and a two-second final speaker replay at `0.64`. On the recorded run:

| milestone | predicted remaining | actual remaining | error |
| --- | --- | --- | --- |
| 25% | 6.12 s | 6.81 s | 10.0% |
| 50% | 3.91 s | 4.54 s | 13.8% |
| 75% | 2.27 s | 2.27 s | 0.0% |
| 100% | 0.00 s | 0.00 s | 0.0% |

The two early errors are the expected cost of learning a newly slower stage; by 75 percent the EMA has caught up. The run is a controlled stage-clock measurement, not a model benchmark: model loading, thermal throttling and speaker accuracy are outside it.

## Limits

- The adaptive live speaker schedule is not on `main` at the time of this branch. Its skipped-frame counter is part of the plan and metrics, but the current fixed schedule reports zero skipped frames, so a live-owned result adds no final speaker stage.
- A live speaker failure removes the live stage and includes the full replay stage, because the existing final path relabels the verified source. If that final pass fails, the normal completion event clears the estimate; the projection does not claim labels were produced.
- The estimate does not predict how long the user will keep speaking before Stop. It projects the work for the audio already captured and the final passes that will run.
