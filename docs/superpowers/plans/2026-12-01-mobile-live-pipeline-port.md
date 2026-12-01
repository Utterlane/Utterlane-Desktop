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

The two independent timestamp comparisons at a hard join duplicated words on the continuous fixture. The trial requires one shared, matched join, and a word with different timestamps needs corroboration from a neighboring word. Use normal saved-audio decoding when the adjacent hypotheses cannot support the join. Retain the default caption behavior and the separate short-pause comparison until representative speech and actual Stop/Discard/Quit journeys qualify the trial.
