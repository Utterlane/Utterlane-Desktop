# Recording feedback implementation plan

> Execute in the existing Windows preview worktree; verify each change independently.

**Goal:** Prevent silent starts with missing model setup, distinguish input from recognition failures, and smooth the native waveform without increasing recognition load.

**Architecture:** Controller checks the frozen selection and publishes a typed setup problem; Iced presents the settings route. The warning combines measured levels and decoder phase. The HUD widget interpolates capped snapshots on redraw events.

**Spec:** [Recording readiness and waveform feedback](../specs/2026-11-30-recording-feedback-design.md).

- [x] Reproduce an incomplete setup with the controller’s injected capture route; require a settings event before the route opens. Verify audible input never receives a microphone-silence warning; suppress stale word warnings during loading/failure and preserve the failure status.
- [x] Wire the same startup gate through Home, HUD and shortcut; verify missing model, missing engine, installed selection, and no microphone activation under test. The locked/offline controller suite passed 72 ordinary checks; four Desktop awareness checks passed. Paced public JFK audio produced its first live caption before Stop, after 14.43 seconds with the catalog model and automatic language. The reported installation’s model and engine selection remain unknown.
- [x] Test waveform midpoint, clamp, reset and settled frames. Keep capture RMS independent of frame rendering, and use a lightweight native draw path that stops after convergence. Iced renderer tests used synthetic levels in both themes and verified timed redraw requests, no app messages, and no next request once settled. Actual display frame intervals and compositor load were not measured.
- [x] Run locked offline checks on the resulting Windows build, exercise real configured recognition with the public speech fixture, and retain provenance for the preview. Windows passed 271 ordinary checks across controller, Desktop, audio input and Iced. The exact staged executable `22c11be1ff7dd4bfd4ac919e63f54a438ced538890813834a9c6d8f980c797a5` opened Models in light mode and Engine in dark mode from Start without creating a journal or job. It also recovered JFK into one note with unchanged source bytes after relaunch. Paced live JFK reached the journal before Stop with the catalog and custom Parakeet Redux models. Real microphone behavior on the reported installation and display cadence on a physical screen remain unverified.

**Review corrections:** Missing saved files must be independently replaceable, even when both paths have moved. Delay audible-without-words feedback until after an actual wordless result, so a normal 12-second live buffer does not show it. Expose decoder status even when the floating controls are closed, and contain Tab in the setup dialog with focus returned to its invoker on dismissal.

**Follow-up acceptance:** Send Home only new, committed segments in take order and leave the latest-caption path for the HUD. The Home field keeps that text through status changes and Stop until the final result is ready. Both audio warnings now wait for 30 seconds without a word; low volume also requires one second of measured quiet. Windows tests cover multiple commits between polls, repeated identical words, rejecting an invalid journal commit, and retaining streamed text during finalization. The paced JFK fixture still committed live text before Stop.

**Follow-up review:** Legacy settings with missing retention fields still use the old defaults. Starting a HUD or shortcut take leaves the previous Home take’s committed text stream attached until it finishes or a new Home take takes over. Confirmed recovery discard clears only the matching unfinished Home preview. A short fresh signal is sufficient to distinguish an actual wordless decode from silence after the warning grace period.
