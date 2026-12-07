# Remaining Desktop transcription optimizations

> **Consolidated optimization record:** [Utterlane Desktop optimizations](../../live-transcription-performance.md). The optimization items, measured evidence and platform statuses now live there. This file is retained as the dated acceptance record for the 0.23.0 follow-up.

The goal is faster useful text and labels under contention and after interrupted work, with equivalent recognition and recovery. The [Mobile audit](2026-12-01-mobile-live-optimization-audit.md) and [released performance evidence](../../live-transcription-performance.md) define the baseline; the report about 0.22.0 predates 0.23.0’s active-take priority, progress-based deadlines, earlier authoritative window and quiet-join word timing.

## Approach

Extend the existing CrispASR worker and the Desktop import and Meeting paths. This shares the existing word clock and recovery semantics; a second ASR pass cannot establish the same clock, and a parallel recognition runtime would increase resource pressure. For normalized live PCM, compare any changed conversion path against the source-rate baseline before adopting it. A smaller request alone is insufficient.

## Acceptance

- Retry eligible interrupted imports by verifying their source identity, actual audio prefix and engine/model selection before skipping recognition. Cover WAV without FFmpeg as well as codec input. Never rewrite, replace, or delete an imported original. Pending unpublished text remains subject to consent, retention, and idle expiry.
- Persist validated timing from the decode that produced the published text when attaching labels. Run speaker-only inference for eligible imports and replays, with plain text published independently. Existing text without a verified word clock remains usable; a deliberate compatibility retry must not relabel changed wording or unmatched audio.
- Offer live speaker labels only when validated speaker evidence is available, without delaying text. An explicit one-speaker selection must not load or run Sortformer. Unknown or overlapping attribution must not be presented as certainty.
- On Linux and macOS, use the same timed worker protocol where the installed library and loaded model expose usable timing. Keep CLI compatibility for older engines and separate optional speaker labeling. Record native verification by target; lack of a local test host is not a reason to block a working capability.
- Preserve original PCM, the 500 ms microphone Stop tail, bounded work/memory, immediate capture, quiet-join validation, and no-history behavior. An in-flight decode is nonpreemptible; an active recording receives the next ready call. A stage without progress instrumentation may time out but cannot be identified as a measured stall.

Compare first useful text and final text under contention and compare text and label times separately. Use approved public or synthetic inputs, independently authored reference labels for accuracy checks, and exact PCM/source-byte checks. No cloud service, additional ASR runtime, or new model is required.
