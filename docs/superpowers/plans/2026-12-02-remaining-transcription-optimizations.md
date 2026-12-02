# Remaining Desktop Transcription Optimizations Implementation Plan

> **For agentic workers:** Use `executing-plans` and track each independently verifiable milestone in this ledger.

**Goal:** Close the applicable Desktop optimizations that remain after the 0.23.0 transcription changes.

**Architecture:** Keep recognition on the existing CrispASR paths; bind all reused text/timing to verified audio and publish plain text independently of speaker processing.

**Tech stack:** Rust, existing CrispASR worker and optional Sortformer worker, versioned job and recovery stores.

**Spec:** [Remaining Desktop transcription optimizations](../specs/2026-12-02-remaining-transcription-optimizations.md).

## Global constraints

Keep the assigned worktree, original input bytes and source clock, 500 ms Stop tail, cancellation and retention behavior. Do not copy imported audio into History. Use capability-based fallbacks. Verify locally without installing tools, provisioning guests or publishing changes.

## Milestones

- [ ] Integrate and verify the existing codec checkpoint candidate (`cc13404`, `35bdc88`, `83db335`). The native 33-second witness is expected to retain all 88 words, skip the first 30 seconds after cancellation, and keep source bytes exact. Exercise idle expiry and stale/corrupt source or preferences.
- [ ] Extend bounded resumable recognition to WAV-only installations. Share the checkpoint journal contract without changing ordinary fallback where joins are unsafe. Pin retry offsets, original-rate source identity, continuous speech, silent windows, short tail and cancellation.
- [ ] Carry same-decode import timing through the production result and optional labeling paths. Exercise withheld or corrupt timing, changed source, older results, label failure, and long-duration inputs without ASR replay where supported.
- [ ] Finish portable timed worker loading/selection and lifecycle on Linux and macOS from the existing portable branch. Exercise compatible and missing symbols, teardown on cancel, and worker fallback; report real target runs separately from compile checks.
- [ ] Implement and verify live speaker-label display and explicit one-speaker bypass. Check independence of plain text, delayed/ambiguous labels and no speaker-worker load for the single-speaker selection. Compare to a longer independently labeled reference.
- [ ] Recheck active-take priority under contention and the published watchdog behavior. Promotion of a different normalized live PCM path requires a paired end-to-end improvement with equivalent word timing, safe joins and unchanged saved PCM; record any negative result.

Review checkpoint: verify the normal app/controller entry point for each integrated milestone, run relevant Windows suites and native witnesses, and record any native platform or fixture limitation separately. The first course check follows bringing up the codec recovery candidate; recheck after each milestone or material blocker.
