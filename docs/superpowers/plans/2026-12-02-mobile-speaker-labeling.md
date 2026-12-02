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
- [x] Route only acknowledged new PCM and the committed timed words to the optional worker; use native word ends where the speech bundle supplies them.
- [x] Port the default automatic-speaker attribution rules. Publish only spans that match the authoritative retained text; preserve the plain result when the optional stage fails.
- [x] Exercise the capture-to-publication path on a paced controlled input with two known voices; record time to plain text, time to labels, placement of the two voices, and exact recovered audio.
- [ ] Extend the same-word timing path to full-source speech fallback, then compare on the uncut source. Qualify native capture and representative reference meetings with overlap and returning speakers.

The Windows app checkpoint ran 400 non-ignored local-ASR, Desktop, headless-controller and Iced checks plus the worker-backed paced Meeting witness. The independent review identified two further limits: the optional stream still receives fresh audio at ASR window dispatch, and a failed requested label job leaves the original journal recoverable. Keep those conditions visible in longer and failure-path qualification.
