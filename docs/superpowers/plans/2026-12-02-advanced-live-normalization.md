# Advanced live normalization implementation plan

> **For agentic workers:** Execute inline with focused test-first checks and a final independent review. Steps track verification, not publication approval.

**Goal:** Deliver the single default-off Advanced control through the ordinary capture path.

**Architecture:** Snapshot the controller setting at Start and pass it only to the primary timed journal reader. A dedicated preprocessing boundary consumes source windows, feeds only new frames to optional stages, and produces the normal decoder request with a mapping to source time. Scheduling and speaker evidence continue on the source clock.

**Tech stack:** Rust, Iced, the existing CrispASR timed worker.

**Spec:** [Optional normalization](../specs/2026-12-02-advanced-live-normalization.md).

## Global constraints

Use the existing models, original PCM and frame clock, 500 ms microphone Stop tail, and bounded cancellation and recovery. No new runtime or dependency. One control, off for existing and new workspaces.

## Verification

- [x] Prove a missing preference defaults to off and explicit true survives serialization; check the frozen Start snapshot.
- [x] Verify anti-aliasing, exact overlapping PCM, source-clock mapping, and fractional EOF at 44.1 kHz. The actual scheduler's two EOF windows use an identical normalized suffix.
- [x] Drive the Windows Advanced radio control in light and dark, enabling and disabling it by keyboard. A controlled native on/off comparison returned the same 80 approved reference words with sample-exact PCM and no replay.
- [x] Independently review the preprocessing boundary. Kept the scheduler unchanged, enforced compatible source rates, bypassed conversion when it does not shrink the PCM payload, and verified the scheduler's two-window EOF case.
- [ ] Run the offline suite on the integrated and versioned candidate, inspect outgoing history, and push `origin/main`.
