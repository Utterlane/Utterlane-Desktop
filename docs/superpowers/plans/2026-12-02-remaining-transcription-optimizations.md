# Remaining Desktop Transcription Optimizations Implementation Plan

> **For agentic workers:** Use `executing-plans` and track each independently verifiable milestone in this ledger.

**Goal:** Close the applicable Desktop optimizations that remain after the 0.23.0 transcription changes.

**Architecture:** Keep recognition on the existing CrispASR paths; bind all reused text/timing to verified audio and publish plain text independently of speaker processing.

**Tech stack:** Rust, existing CrispASR worker and optional Sortformer worker, versioned job and recovery stores.

**Spec:** [Remaining Desktop transcription optimizations](../specs/2026-12-02-remaining-transcription-optimizations.md).

## Global constraints

Keep the assigned worktree, original input bytes and source clock, 500 ms Stop tail, cancellation and retention behavior. Do not copy imported audio into History. Use capability-based fallbacks. Verify locally without installing tools, provisioning guests or publishing changes.

## Milestones

- [x] Integrate the existing codec checkpoint candidate (`46aa257`, `12e3a6b`, `07315c7`). The native 33-second witness kept all 88 words and source bytes and skipped the verified 30-second prefix. The import suite checks stale, changed and corrupt progress and the exact expiry boundary. The idle controller woke without a user request and removed pending text even with a damaged publication receipt.
- [x] Extend bounded resumable recognition to WAV-only installations at verified quiet joins. The new test failed on the original full pass, then passed with one 18-second prefix decode and a suffix-only retry, preserving the original WAV. Short and continuous audio retain the original full-pass fallback. The full Desktop, headless-controller and local-ASR default suites passed on Windows.
- [x] Carry same-decode import timing through the optional labeling path. Windows relabeled after reopen with the speech model unavailable, including in the WAV-only bundle with the controller's background gate (1.15 s labeling) and a compressed import with both voices after five minutes (28.23 s labeling, mostly silence). Truncated and collapsed word clocks withheld labels while retaining plain text; explicit transcript deletion removed the timing. The 33-second codec witness still resumed only the three-second suffix, in 0.98 s. Journal recovery bounds saved state and binds reuse to a single recognition route.
- [x] Extend protocol-6 loading, selection and lifecycle to Linux and macOS. Windows local-ASR tests and the deliberately blocked PCM writer passed; the matching native worker also supplied the codec witness's timed words. Linux and macOS package and inference verification remain open in [TODO.md](../../../TODO.md).
- [x] Implement live speaker-label display and explicit one-speaker bypass. Confirmed labels arrive independently of plain captions; unequal overlap stays unclear. The final 70.8-second native Meeting fixture delivered its first label at 13.80 s and matched both voices on every return across 34.8 seconds of independently selected turn interiors. Plain text appeared at 7.28 s. The fixed-speaker storage witness labels a completed take after its audio is gone and without opening Sortformer. The native macOS HUD layout remains unverified.
- [x] Recheck active-take priority under contention and watchdog behavior. With the actual Windows worker holding a running native decode and an older import queued, the active take returned first at 1.43 s and the import at 3.54 s after the decoder became free. The local-ASR suite covered stalled work versus progress-unavailable timeouts and cancellation across progress events. Keep source-rate live PCM: normalized input reduced request bytes and preserved timed words, but the paired trial did not improve decode time.

Review checkpoint: verify the normal app/controller entry point for each integrated milestone, run relevant Windows suites and native witnesses, and record any native platform or fixture limitation separately. The first course check follows bringing up the codec recovery candidate; recheck after each milestone or material blocker.

Ruling: Publish optional word timing in its own retention-managed file — an optional write failure or malformed timing must not damage the plain result. A failure between the two publications costs only the timing optimization. Ruling: Reject reuse across resident and CLI routes, even with the same model — otherwise unchanged PCM can join hypotheses produced by different workers. A failed resident request may require a full retry from the original.

Final review rulings: Schedule pending import expiry from its manifest even when the publication receipt is damaged. Freeze **One speaker** with the capture route so retries and restarts can derive the annotation from retained text and its recorded duration without keeping the audio for Sortformer. Gate automatic live excerpts on their journal acknowledgment; reject both sustained overlap and short words whose activity is mostly overlapping. Validate the installed worker/library and model instances before trusting timed text across windows or Stop. An unverified timed proof can require replay; the source and any already-published text remain available under their retention settings.

Verification after review: 167 Desktop, 86 standalone-controller, 57 local-ASR and 137 Iced default Windows tests passed (`cargo +1.91.1 test --release --locked --offline`, controller unit suite serialized). All five review regressions failed before their fixes and passed afterward. Ten additional opt-in native tests passed: resident priority/residency/Quit, codec and WAV-only imports, and committed/replayed/returning-speaker Meetings.

Deferred evidence: Verify native Linux/macOS bundles and AppKit layout on matching available targets. The native codec witness reports completed suffix windows and checks all expected words and source bytes; the separate synthetic recovery test counts submitted PCM. A broader Windows accuracy trial should use more speakers and independent transition/overlap annotations, and a native WAV-only quiet-join fixture with distinct words on both sides.
