# Mobile Live Pipeline Implementation Plan

> **For agentic workers:** Use `executing-plans` to work through the commits and acceptance checks.

**Goal:** Keep the same CrispASR model and preserve Desktop capture behavior while making continuous single-speaker audio finish from the live work already done.

**Architecture:** Add bounded timestamp ownership to the decoder protocol, implement Mobile's rolling window contract, and drive it from the capture store's committed PCM rather than a second unbounded queue.

**Tech stack:** Rust, CrispASR C session ABI, Desktop capture store.

**Spec:** [Mobile live pipeline port](../specs/2026-12-01-mobile-live-pipeline-port-design.md).

## Global constraints

Keep the original audio, live cancellation, the 500 ms Stop tail, and independent optional speaker labels. Use only a capability-verified CrispASR route. Test with existing tools and approved public or synthetic inputs; no physical input, downloads of models or tools, or publication.

## Review focus

Check invalid timestamps, old workers and manifests, incomplete or silent last chunks, simultaneous archival readers, Stop/Quit races, and preserving words around hard joins when a window is delayed.

## Steps

- [x] Prove the pinned CrispASR ABI exposes native complete words and bounded half-open window selection; keep ordinary decoding compatible with older worker protocols.
- [x] Connect overlapped ownership to the opt-in live route and verify that Stop can reuse it without trusting drafts or noncontiguous ranges.
- [x] Reuse acknowledged PCM followers for backlog and EOF; test two independent readers, complete saved-audio coverage and cancellation before final recognition.
- [x] Run paced comparisons through the production journal and decoder, build a local preview, then [audit remaining Mobile optimizations](../specs/2026-12-01-mobile-live-optimization-audit.md).

The two independent timestamp comparisons at a hard join duplicated words on the continuous fixture. Require one shared, matched join, and corroborate a word with different timestamps using a neighboring word. Use normal saved-audio decoding when the adjacent hypotheses cannot support the join. The initial preview was opt-in; the later approval below supersedes that launch arrangement.

## Approved promotion to the normal app

The maintainer approved both optimizations and requested a single normal application. There are no launch profiles: use timestamp-owned saved audio when the selected worker can return native words, otherwise use the validated short-pause scheduler. A missing timing capability preserves live captions where the ordinary decoder works; if a timed result becomes untrustworthy after recognition starts, final decoding uses the complete saved audio. Preserve old proofs and the per-take full-decode preference. A capability check runs off the capture path.

- [x] In `crates/desktop/tests/live.rs`, assert that a normal bundled launch enters the timed route with no profile flags. In `crates/desktop/src/live.rs`, assert that the ordinary fallback recognizes a 150 ms quiet cut after at least 3 s of audio. Observe both assertions fail on the trial build.
- [x] Remove the runtime trial controls, negotiate timing on the recognition worker, and keep the same monitor if a missing capability requires switching to the existing short-pause scheduler. Exercise with both matching and older workers.
- [x] Run affected Desktop, controller and Iced checks, plus approved PCM with the ordinary launch path. Stage a single Windows executable with the matching worker, without comparison launchers or optional FFmpeg. Verify the archive and record the precise platform limits.

## Standard archival benchmark and source integration

The maintainer approved committing a short, archive-sourced JFK fixture and integrating the optimized build with a two-parent merge on `main`. Identify the exact archive asset and cut, document its rights separately from the code license, and retain only the excerpt. The existing opt-in benchmark supplies the five-minute duration by repetition, checks the original PCM and spoken words, and reports whether Stop reused recognition. Compare a fresh baseline against the same final fixture; preserve the historical Sherpa results as a separate experiment. Update affected package versions and lockfiles, verify the integrated tree, then push only `main`.

- [x] Add the [archival clip and rights record](../../../crates/desktop/tests/fixtures/README.md); verify the default paced route and the old reference on the same input. Record the results in the [performance recap](../../live-transcription-performance.md).

Record the versioned candidate, outgoing-history review and publication evidence in the merge commit, following the [milestone procedure](../../../TODO.md#publishing-each-milestone).
