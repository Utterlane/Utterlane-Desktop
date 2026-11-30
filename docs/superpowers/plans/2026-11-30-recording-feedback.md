# Recording feedback implementation plan

> Execute in the existing Windows preview worktree; verify each change independently.

**Goal:** Prevent silent starts with missing model setup, distinguish input from recognition failures, and smooth the native waveform without increasing recognition load.

**Architecture:** Controller checks the frozen selection and publishes a typed setup problem; Iced presents the settings route. The warning combines measured levels and decoder phase. The HUD widget interpolates capped snapshots on redraw events.

**Spec:** [Recording readiness and waveform feedback](../specs/2026-11-30-recording-feedback-design.md).

- [x] Reproduce an incomplete setup with the controller’s injected capture route; require a settings event before the route opens. Verify audible input never receives a microphone-silence warning; suppress stale word warnings during loading/failure and preserve the failure status.
- [x] Wire the same startup gate through Home, HUD and shortcut; verify missing model, missing engine, installed selection, and no microphone activation under test. The locked/offline controller suite passed 72 ordinary checks; four Desktop awareness checks passed. Paced public JFK audio produced its first live caption before Stop, after 14.43 seconds with the catalog model and automatic language. The reported installation’s model and engine selection remain unknown.
- [ ] Test waveform midpoint, clamp, reset and settled frames. Keep capture RMS independent of frame rendering, and use a lightweight native draw path that stops after convergence. Verify both themes with synthetic PCM.
- [ ] Run locked offline checks on the resulting Windows build, exercise real configured recognition with the public speech fixture, and retain provenance for the preview.
