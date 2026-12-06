# Adaptive live speaker schedule with complete final labels

**Branch:** `feature/speaker-schedule`, created from Desktop `main` at `26c10e2d5afce419b95fc0291270e922fd12c472`. The test-only Meeting witness commit `97edd17` is cherry-picked on top so measurement uses the existing witness harness.

## Intent

Speaker labels must keep up during capture, and the final labels at Stop must cover every word. The recorded labels-on baseline is **0.7562 audio/wall** with a **22.8 s** Stop-to-final-label tail on the pinned 70.8 s fixture at four threads. The live controller targets **label lag <= 3 s** during capture; it does not target the Stop tail. The corrected acceptance target is: final labels complete for all audio, Stop-to-final-label **no worse than 22.8 s, ideally under 15 s**, and transcript text unchanged.

## Settings and modes

- **Adaptive** is the default. It starts at the current live window duration and never goes finer; it only processes less audio under lag.
- **Fixed** processes every window at the configured window duration with the controller bypassed. The current 20 ms duration reproduces today's live labeling exactly. The fixed duration is configurable (10, 20, 40 or 80 ms; default 20 ms).
- **Complete final speaker labels at Stop** is a separate setting, default on. It runs only when the live schedule skipped audio. It completes speaker attribution and never changes or delays transcript text. It is a no-op for fixed full rate because nothing was skipped.

## Control signal and law

`backlog` is published source audio the speaker follower has not consumed, converted to 16 kHz frames. `labeling_rate` is consumed 16 kHz frames per wall second over a one-second rolling window. `lag = backlog / 16_000 / max(labeling_rate, 0.25)`; it is never CPU percentage.

- Setpoint about 2 s, hysteresis 1-3 s.
- `lag > 3 s`: coarsen exactly one step per processed block.
- `1 s <= lag <= 3 s`: hold.
- `lag < 1 s` continuously for 30 s: refine one step toward full rate.
- Floor: determined by the coverage screen, not assumed. On the pinned fixture the 75% duty point left 5 of 92 reference-labeled words with a different speaker in one segment and 18 words in ten segments unlabeled; a contiguous 75% control (6 s processed, 2 s skipped) left 1 word in one segment different and 17 words in six segments unlabeled. Neither held identity, so the sweep stopped at 75% and the 50% point was not run. The last viable coverage is none, so the safe floor is **100% (full rate)**. The controller never goes below it. Processing less removes the context the diarizer needs and can degrade speaker identity, not just boundaries. The final pass corrects boundary error, not an identity error.

## Cadence mechanisms and comparison

Diarization cost is linear in processed audio seconds. Both mechanisms process less audio and interpolate held probability rows for skipped windows:

- **Stride:** process one window every N.
- **Duty:** process the first k ms of every N ms, then interpolate the rest.

At the same cost, run one trial of each with the final-label pass off and compare the witness voice-retention evidence. Use the better-attribution mechanism as the controller's step. The product settings expose only Adaptive and Fixed; Stride and Duty are test-only comparison modes.

## Final label pass

For a live-owned Meeting, the live segments are the starting point. If `skipped_frames > 0` and the setting is on, `LiveSpeakerResult::label_replay_timed` releases the live worker (bounded 5 s), then runs one full-take speaker pass over the saved audio and publishes those segments. The timing report separates slot release, worker/model startup and decode. The full pass is skipped entirely when no windows were skipped, so fixed full rate keeps the old tail. The text final pass is out of scope and unchanged.

## Spool source, memory and background execution

The final pass reads the capture-store journal, not a whole-recording buffer. `capture-store::Recovered::visit` replays the validated prefix in frame order and bounds memory by the largest journal record; the speaker pass pushes those PCM records in windows and never materializes the take. The spool is read after Stop while the text is already published; the label job is a separate background worker, so the transcript and paste never wait for it. The label job is cancellable through the existing cancellation token.

If the spool is missing, unreadable or changes, the final pass stops and the live interpolation segments are published as incomplete labels. It never blocks or replaces the transcript.

## Deletion ordering

The spool may be deleted only after every enabled final label pass has finished with it. The existing app state already keeps `speakers_running` and `journal_busy` while a label request is queued or running; expiry must defer a due spool while that lease is held and delete it only after the worker releases it. If History keeps audio, the spool becomes the History asset and is not deleted by this path. If History does not keep audio, the spool is deleted last, after the final label pass and any other enabled consumer. A missing spool degrades to interpolation/incomplete labels rather than deleting or blocking text.

## Failure and overload

The speaker worker is optional and off the capture/ASR path. A slow worker raises lag and coarsens the schedule; the follower keeps consuming and never blocks ASR or drops source audio. A worker push failure clamps to the floor and fills held rows. If final labels cannot run, the plain transcript is already published; the speaker stage degrades without stalling capture.

## Measurement

Build the witness offline with the build-scratch wrapper and stage it beside the pinned CrispASR bundle. Run the full-rate labels-on reference, then one duty-cycle trial per coverage point 75, 50, 30 and 15%; continue with 10, 5 and 1% only if 15% shows no speaker misidentification. If the 75% duty point fails, run one contiguous 75% control (6 s processed, 2 s skipped) before deciding whether fragmentation or coverage caused the failure; a control failure supports coverage and still stops the sweep. Record identity agreement against full rate, different-speaker and unlabeled word/segment counts as separate outcomes, boundary median/p95, wall, CPU and the cadence trace. Stop at the first coverage that misidentifies a speaker; report the last viable coverage. Recommend the adaptive floor as that coverage rounded up one step, and never let the controller go below it. The final pass remains off during the coverage screen so it isolates live identity; fixed full rate is the unchanged reference and the adaptive default uses the recommended floor. If the recommended floor does not reach 0.95 audio/wall, report the shortfall rather than widening the cap.
