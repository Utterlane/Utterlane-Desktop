# Remaining Desktop Transcription Optimizations Implementation Plan

> **For agentic workers:** Use `executing-plans` and track each independently verifiable milestone in this ledger.

**Goal:** Close the applicable Desktop optimizations that remain after the 0.23.0 transcription changes.

**Architecture:** Keep recognition on the existing CrispASR paths; bind all reused text/timing to verified audio and publish plain text independently of speaker processing.

**Tech stack:** Rust, existing CrispASR worker and optional Sortformer worker, versioned job and recovery stores.

**Spec:** [Remaining Desktop transcription optimizations](../specs/2026-12-02-remaining-transcription-optimizations.md).

## Global constraints

Keep the assigned worktree, original input bytes and source clock, 500 ms Stop tail, cancellation and retention behavior. Do not copy imported audio into History. Use capability-based fallbacks. Verify locally without installing tools, provisioning guests or publishing changes.

## Milestones

- [x] Integrate the existing codec checkpoint candidate (`46aa257`, `12e3a6b`, `07315c7`). The native 33-second witness kept all 88 words and source bytes, skipped 30 seconds of recognition and completed its retry in 1.08 s. The import suite checks stale, changed and corrupt progress and the exact expiry boundary; a real idle controller wake should still be exercised.
- [x] Extend bounded resumable recognition to WAV-only installations at verified quiet joins. The new test failed on the original full pass, then passed with one 18-second prefix decode and a suffix-only retry, preserving the original WAV. Short and continuous audio retain the original full-pass fallback. The full Desktop, headless-controller and local-ASR default suites passed on Windows.
- [x] Carry same-decode import timing through the optional labeling path. Windows relabeled after reopen with the speech model unavailable. Truncated and collapsed word clocks rejected labels while retaining plain text; explicit transcript deletion removed the timing. The 33-second codec witness still resumed only the three-second suffix, in 0.96 s. Journal recovery now bounds saved state and binds reuse to a single recognition route. The long-duration and WAV-only timed labeling witnesses remain separate.
- [x] Extend protocol-6 loading, selection and lifecycle to Linux and macOS. Windows local-ASR tests and the deliberately blocked PCM writer passed; the matching native worker also supplied the codec witness's timed words. Linux and macOS package and inference verification remain open in [TODO.md](../../../TODO.md).
- [ ] Implement and verify live speaker-label display and explicit one-speaker bypass. Check independence of plain text, delayed/ambiguous labels and no speaker-worker load for the single-speaker selection. Compare to a longer independently labeled reference.
- [ ] Recheck active-take priority under contention and the published watchdog behavior. Promotion of a different normalized live PCM path requires a paired end-to-end improvement with equivalent word timing, safe joins and unchanged saved PCM; record any negative result.

Review checkpoint: verify the normal app/controller entry point for each integrated milestone, run relevant Windows suites and native witnesses, and record any native platform or fixture limitation separately. The first course check follows bringing up the codec recovery candidate; recheck after each milestone or material blocker.

Ruling: Publish optional word timing in its own retention-managed file — an optional write failure or malformed timing must not damage the plain result. A failure between the two publications costs only the timing optimization. Ruling: Reject reuse across resident and CLI routes, even with the same model — otherwise unchanged PCM can join hypotheses produced by different workers. A failed resident request may require a full retry from the original.
