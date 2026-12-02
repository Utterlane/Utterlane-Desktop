# Mobile Speaker Labeling Implementation Plan

> **For agentic workers:** Use `executing-plans`. Keep the native witness and the application integration separately verifiable.

**Goal:** Port Mobile's incremental speaker labeling and catch-up batching while preserving Desktop's independent plain-text result.

**Architecture:** Keep the existing ASR and overlap reconciliation. Run a second CrispASR worker for Sortformer, feed only unseen PCM, and align its probabilities to committed word timings.

**Tech stack:** Rust, C++17, pinned CrispASR Sortformer, PCM16LE worker protocol.

**Spec:** [Mobile speaker labeling](../specs/2026-12-02-mobile-speaker-labeling-design.md).

## Global constraints

Use the existing model, Mobile's 16-step catch-up cap and 192/192/160 profile, and local public test audio. Preserve plain text, the original source, recovery, cancellation and retention. Keep the optional model off the capture path.

## Review focus

Check short PCM pushes, a queue with more than 16 ready steps, native error versus buffering, short EOF, invalid worker output, ambiguous overlap, transcript fallback and replay, and the behavior of older engines and receipts.

- [x] Prove the existing bundle lacks the streaming interface. Build a checked native worker and compare batch 1/16 at identical input and EOF; [record the native witness](../../../native/speaker-stream/README.md#protocol-and-witness).
- [ ] Route only acknowledged new PCM to the optional speaker worker and preserve one authoritative word clock across speech seams and final fallback.
- [ ] Port Mobile's timeline and association rules. Publish only verified spans for still-retained text; preserve the plain result when no reliable attribution exists.
- [ ] Exercise the production Meeting path with the speaker model, compare plain/label latency, and measure speaker accuracy independently on matched reference words and overlapping turns.
