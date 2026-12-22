# Utterlane Desktop — agent guide

## Mandatory: Read and Apply the Core Values

Before starting any task, agents **must read [CORE_VALUES.md](CORE_VALUES.md) in full and apply it** when planning, implementing, reviewing, and verifying changes. It is the shared guide for human contributors and AI agents to Utterlane's future direction, covering product decisions, architecture, UI/UX, and optimization.

- Treat the values as requirements that guide decisions, not optional background reading. Apply their intent beyond the listed examples; the examples are not an exhaustive checklist or a claim that every behavior is already implemented.
- Evaluate changes against the complete user workflow and the relevant values. Protect user input, correctness, privacy, and recoverability when values compete; prefer removing redundant work to removing information.
- Explain material trade-offs or conflicts with these values when proposing or reviewing a change, and seek an approach that preserves them. Existing behavior is not a reason to perpetuate a conflict with the intended direction.

## Mandatory: Read and maintain deliberate differences

Before starting any task, read [deliberate-differences.md](deliberate-differences.md) in full alongside the core values. Apply the recorded decisions when planning, implementing and reviewing Desktop behavior.

Whenever a human maintainer explicitly makes or approves a strategic decision that introduces, changes or retires a Desktop–Mobile difference, update the list in the same change. State the behavior on each platform and the reason for the difference, when known. At each relevant milestone review, check that the list still reflects those decisions. A proposal, bug or temporary implementation gap is not a deliberate difference; if human approval is unclear, seek confirmation before recording it as policy.

## Mandatory: Read and apply known pitfalls

Before starting any work in this repository, **read [COMMON_PITFALLS.md](COMMON_PITFALLS.md) in full** alongside the core values and deliberate differences. Apply the relevant prevention and verification steps when planning, implementing, reviewing, and testing. Record newly verified recurring pitfalls with their symptoms, cause, prevention, and a way to check for regressions.

## Benchmark gate for pipeline changes

Every change to the transcription pipeline or the speaker-labeling pipeline must be benchmarked for accuracy and speed against the previous path using the standard template in [docs/qa/benchmark-template.md](docs/qa/benchmark-template.md). Include transcription errors (WER, substitutions/deletions/insertions, repeats, punctuation/casing) and speaker-labeling errors (attribution accuracy, different-speaker errors, unknown/unlabeled rate, SER/DER components, boundary offsets, overlap behavior) as applicable, together with interference-resistant speed metrics (process or worker CPU time and, where available, hardware CPU cycles or retired instructions, with the counter tool and scope recorded) and separately labelled wall-clock inference time, latency and resources. Do not rank computational speed from bare wall-clock elapsed time on a shared host; repeat measurements and treat differences within run-to-run variance or host interference as no demonstrated speed difference. Make the accuracy-versus-speed trade-off explicit and present the benchmark table to the user for validation before merge or enablement. A change without meaningful accuracy or reliability gain is not justified merely by a small speed cost; a measured speed cost can be accepted when it buys a material accuracy or user-experience gain. If required models, fixtures or devices are unavailable, record the untested path and keep the change opt-in or disabled rather than enabling it on assumption. Unit tests and synthetic fixtures do not replace model-backed accuracy and speed evidence.

## Interface changes

The production desktop application uses Rust and Iced on Windows, Linux and macOS. Use only CrispASR for local speech recognition, including the intended default Parakeet Ultra. Retain speaker labeling as an independent optional stage that produces progressive labels while recording; imported audio without the required metadata may be transcribed from scratch and then labeled. Do not add an alternative transcription runtime for individual Parakeet variants. Select features by the loaded model's capabilities; the approved browser mockup remains a design reference.

Before designing, implementing, or reviewing any interface change, read the [Desktop design kit](docs/design-kit/README.md) and consult the [approved interactive mockup](docs/mockup-design/index.html). Apply them to the main window, dialogs, onboarding, settings, keyboard behavior, tray and floating HUD. Check both system color schemes and the affected end-to-end journey. If a new UI pattern is necessary, document it in the kit; keep the approved reference identifiable rather than silently changing the baseline.

## Bundled native engines and pin changes

CrispASR, ggml and every other bundled native engine are part of the product: each release package compiles them from the pinned source revisions and bundles the binaries. A change to a bundled engine pin (the CrispASR/ggml revisions in the release workflow, the Unix packager pins or their successors) must not be merged on source review, fixture tests or pin/documentation edits alone. Before merge, build the newly pinned engine from those exact revisions on the primary native host lane (Windows x64: all three packaged CPU tiers and the speaker worker), verify the built binaries, license notices and pin identity, and keep the receipt or evidence bound to the exact revision. Builds on platforms unavailable to the current host are deferred untested paths; the release build must compile, bundle and verify the same pins for every published target before publication, and the release receipt must show the built engine came from those pins. Never treat the new engine build as optional post-merge qualification, and never claim its model support while the engine is unbuilt. If the required build cannot be run, keep the pin change unmerged or explicitly blocked.

## Live processing and pre-release compatibility

Every user-facing processing stage that can produce useful output while recording must run live and update progressively. The transcription-first priority is a scheduling rule, not permission to compute speaker labels only after Stop; labels must appear during capture while yielding CPU, memory and I/O to transcription. Verify live behavior by observing labels before Stop and updates as committed words arrive; a final-only test is insufficient.

Speaker labeling must sit behind a replaceable backend interface in the shared core, integrated in the source rather than an external CLI, so a different model or even a different pipeline can be swapped in without changing capture, transcription or the workspace. A native model runs in a supervised child process; a panic-safe pure-Rust backend may run in a supervised thread. A labeling crash, hang or model failure must leave capture and ASR running, degrade only the labels, and never block the ASR path.

V2, the continuous live speaker backend, is the default product path. The legacy CLI is deprecated as a product path and remains optional and test-only for live and imported comparison until its removal; it must not be the default and must not block the product.

There is no released-version migration or backward-compatibility requirement for the speaker-labeling pipeline or its CLI. The new implementation is the sole product implementation; pre-release CLI or metadata formats do not need compatibility support. When imported or otherwise incomplete audio lacks the timing or provenance needed for labels, transcribe it from scratch and label the new result. The legacy CLI may be retained only when it remains useful for testing, qualification or an independent reference; do not add compatibility shims, migration plans, deprecation warnings or old-format support solely for pre-release versions.

## Distribution licenses

Keep `crates/platform-actions` under its existing GPL-3.0-only grant. Other original production source retains its Apache-2.0 grant. Distribute the executable that links the adapter under GPL-3.0-only, with the corresponding source and applicable notices; do not describe that executable as Apache-only. Check third-party components and model terms separately.

## Local build and QA batches

Use the [build-scratch workflow](docs/build-scratch.md) for material Cargo build or test batches. Keep the target outside disposable checkouts and isolated by lane. Admit the batch against the target volume's measured peak plus reserve, and keep Cargo locked and offline. Preserve required receipts, evidence, and exact accepted binaries before closing the batch. Verify the registered target and pins, exclude consumers, and record `clean`, `retained intentionally`, or `unresolved`; only remove the exact target with authorization.

## Delegated cleanup

Use the `post-merge-cleanup-review` skill after every confirmed merge and when storage, shared-volume pressure or a user request calls for a cleanup review. The default is report-only. Only the delegated cleanup mode may delete under this skill, and only under an explicit, unexpired grant; ordinary build-scratch teardown and Git worktree or branch removal keep their own approvals. Do not infer a grant from a merge, a disk warning or a request to review.

The grant must name the assignment, responsible operator and expiry; the trigger (merge closeout, disk blocker or shared-volume pressure) and intended benefit; Level 1 and/or Level 2; the exact paths or a registered runner-owned boundary; the allowed classes (disposable temp and staging, build intermediates, generated binaries and bundles, inactive build-source downloads, inactive dependency caches); an explicit byte or action cap; the surviving evidence store; the peer, unknown and out-of-scope exclusions; and what may run again without asking. A class selection or "clean whatever" is an invitation to prepare a plan, not an executable grant.

Prefer delegated Level 1/2 cleanup for project-owned, retired, receipt-backed build output. Hold the [build-scratch](docs/build-scratch.md) allocator or a dated owner-confirmed window through deletion and readback; a sampled idle handle is not clearance. If no lock or window covers the target, stop and ask. Once a grant covers a target and its identity, ownership, activity, classification and evidence still qualify, execute it without asking again; ask only for a missing material decision, a changed target or work outside the grant.

Follow the skill's report contract: the content-class table, an exact evidence manifest for every keep and every owned footprint at or above 1 GiB or of unknown size, and the bundled validator. A build tree is not evidence; a receipt or accepted payload protects only its exact bytes and lookup.

Keep peer-owned roots at Level 3: shallow, report-only and referred to their owner. A separate peer cleanup needs an owner-approved shared-scratch annex for the exact target and an allocator lock through verification; it cannot inherit this project's grant. Unknown ownership is not deletable.

Warm caches, generated binaries, build-source archives and dependency caches are separate opt-ins: include them only when the grant names that class. Git worktree or branch removal always needs its own exact plan. Never use force, a prefix or a glob as a removal target, and never delete the accepted executables, Cargo offline inputs, evidence receipts or a worktree or ref without its own exact approval.

## Source releases

Commit coherent milestones regularly. Bump the affected packages according to SemVer for functional releases and update consuming lockfiles; initialize an unversioned package at `0.1.0`. Publish verified source on `main` only, following the [milestone review and integration procedure](TODO.md#publishing-each-milestone). Desktop testing covers Windows, Linux and macOS.
