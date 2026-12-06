# Handoff: stage-weighted finalization progress

## Verdict

Implemented on `feature/finishing-estimate`, created from Desktop `main` at `26c10e2`. Do not merge as part of this assignment. Verified code candidate: `29a66a8` (includes `61d474d`, `b3efe51`, `83dd0c2`, `73f897e`); later documentation commits do not change production code.

The HUD, AppKit/Linux HUD and workspace now read one shared projection of the remaining finalization work. The projection includes live speech and live speaker work (overlapped), the final speech pass and the final speaker pass for audio the live schedule needs to revisit. A take keeps its finalization display until queued speaker labels finish.

## Evidence

- `cargo test --manifest-path crates/desktop/Cargo.toml --lib` on the branch: 118 passed, 9 ignored.
- `cargo test --manifest-path crates/app/headless/Cargo.toml --features workspace-ui --lib -- --test-threads=1`: 121 passed, 8 ignored. Parallel runs showed two unrelated shutdown/retention tests timing out under load; each passed alone, and the single-threaded full run passed.
- `cargo test --manifest-path crates/iced-app/Cargo.toml`: 181 passed.
- `cargo check --manifest-path crates/app/headless/Cargo.toml` and `cargo check --manifest-path crates/desktop/Cargo.toml`: no warnings.
- Measured run (`crates/desktop/tests/finishing_estimate.rs --ignored --nocapture`): 25% predicted 6.12 s vs 6.81 s actual (10.0% error), 50% 3.91 s vs 4.53 s (13.8%), 75% 2.27 s vs 2.26 s (0.0%), 100% 0.00 s vs 0.00 s (0.0%). The run introduces a 20 percent live-speaker slowdown after two seconds; the early errors are the EMA learning the slower stage.
- Design: `docs/superpowers/specs/2026-12-06-stage-weighted-finalization-progress-design.md`.
- Workspace card and HUD tests cover both themes, two-unit ETA formatting, a slow final speaker stage, and the same projection on both surfaces.

## Known limits

- The adaptive live speaker schedule is not on `main` at this branch point. The metrics and plan carry a `skipped_frames` field, but the fixed schedule reports zero, so a live-owned result adds no final speaker stage. When the adaptive schedule lands, feed that counter from its skipped blocks.
- No real live capture was measured on this machine. The controlled run exercises the real tracker and clock formatting, not model loading, thermals or speaker accuracy.
- The estimate does not predict future speech before Stop. It projects captured live work and the final passes that will run.
- Build scratch targets for this branch were checked closed (`clean`); receipts remain under the registered scratch roots.

## Next observation

Run one real Meeting take with a speaker model and `final_decode` both off and on, and compare the projection at 25/50/75/100 percent with the actual stop-to-labels-finished time. The important acceptance is that the workspace card and HUD never disagree and that a slow live speaker drain does not freeze the bar.
