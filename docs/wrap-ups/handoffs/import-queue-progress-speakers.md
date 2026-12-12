# Import progress and per-file Meeting

**Status:** Progress source is committed at `1a5cc11fbb28626959750a49f80c3d6d513f4700`. The Meeting groundwork covers the per-file choice from queue to worker and tests the accepted word clock guard. The Meeting action remains unavailable. The Desktop branch has no integrated controller or Iced result for these changes. The [design kit](../../design-kit/README.md#imports-and-history) describes the native queue rows.

## What is connected

- [Import progress](../../../crates/desktop/src/transcription/import_progress.rs) measures verified audio windows, distinguishes absent totals and yields from a reliable estimate, and keeps decoded audio separate from saving.
- [Queue admission](../../../crates/app/src/service/queue.rs) hands the same file's attempt from waiting to recognition. The only production seed for the choice is the saved model of an existing explicit relabel job. [Import attempt control](../../../crates/desktop/src/transcription/import_attempt.rs) accepts a per-attempt model choice until cancellation or publication wins and leaves the recognition cancellation token alone on choice changes. There is no user request that changes this choice yet.
- [Imports and History](../../../crates/iced-app/src/surfaces/library.rs) render one active-import state. Result retention and the verified original file reference still belong to the existing store.

## Remaining Meeting integration

The [import decoder](../../../crates/desktop/src/transcription/import_recovery.rs) collects and passes full same-decode timing only on some routes. Text retention off skips the timing-collecting branches. In parallel mode an ordinary import can start on an untimed CLI route before the person enables Meeting, leaving no accepted timing for that prefix. The existing [speaker replay](../../../crates/desktop/src/transcription.rs) validates its clock against the retained plain transcript and opens the verified original in place. It cannot attach labels to a session-only result. The existing fresh relabel action creates a separate retained job and explicitly requires text retention; it is not an in-place fallback for this control.

Connect the per-file action once the selected route can validate whole-file timing and PCM against the exact accepted transcript, including the already-transcribed prefix and the retention-off path. Preserve the authoritative words when timing suffices. Where timing is absent, any fresh recognition must use the existing verified-source policy and preserve the usable plain result if a timed pass or speaker model fails. Keep speaker cancellation separate from recognition, discard stale speaker work when the person switches Meeting off, and guard its publication against Cancel and a newer choice. When accepted timed windows are available during recognition, the supervised speaker stage can start and must yield to live work; it must never accept only a suffix as the complete file.

## Evidence and return condition

On 2026-12-12, two standalone Meeting state tests failed against the missing behavior. The final Windows standalone run passed 19 tests, including the queued-to-active choice, cancellation and publication boundaries, and a complete-versus-suffix word clock fixture. It compiled the production queue and attempt modules and exercised the existing word-clock validator and aligner in isolation. It did not compile the controller or Iced crates or run the codec or speaker backend.

| Journey | Observation | Remaining check |
| --- | --- | --- |
| Queue one file for Meeting, start it alongside another, and change its choice during recognition | The standalone Windows witness exercises real queue admission and the shared attempt state. A change targets one attempt; Cancel and Saving reject later changes without cancelling recognition on a Meeting change. | Exercise both UI surfaces with two files through the actual controller. |
| Enable Meeting after a prefix was accepted | The word-clock guard accepts the fixture's original words and frame starts and refuses its suffix when presented as the whole file. No audio decoding or labeling ran in that witness. | Drive the real import with the existing synthetic decoder and supervised speaker fixture; verify the prefix and tail labels against unchanged words, clock and source. Include retention off and an untimed prefix. |
| Turn Meeting off, cancel, or lose the speaker backend mid-attempt | The standalone tests cover the recognition/save decision only. Speaker-specific cancellation, stale-label discard and failure isolation have not run. | Verify that Off invalidates only the label attempt, Cancel retains the current job semantics, and a failed worker leaves the plain result usable. |

The next eligible integrated check is the two-file controller fixture with a timed prefix and a failing speaker backend, in a fresh managed batch in this lane after allocator and build-slot clearance. Run the existing import-resume and Iced parity checks there. The native Save As dialog and actual model remain separate unrun checks.

**Confirmed defects:** No new runtime defect was established by the available tests. The missing Meeting action and label integration are open scope.

**Open unknowns:** Full native compile and behavior of the progress rows, measured ETAs with real decoder workloads, and progressive optional speaker work during an actual import. Resume verification on an admitted isolated build; do not infer it from the standalone state tests.
