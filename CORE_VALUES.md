# Utterlane core values

This document defines Utterlane's enduring product values and added value: turning
speech into accurate, usable text with exceptional responsiveness, real speed,
reliability, and privacy on the user's own device. It is a shared guide for human
contributors and AI agents to the app's future direction, guiding product,
interface, architecture, and optimization decisions. Each value states its purpose,
followed by practical examples; the examples illustrate the principle rather than exhaust
it. These are requirements to work toward and preserve, not a claim that every
example is already implemented in every release.

## 1. Extreme responsiveness: keep the user's flow uninterrupted

**Intent:** The app should feel immediately available. Users should be able to act
when a thought occurs, without arranging their speech around internal loading or
processing. Use engineering optimizations and thoughtful UI/UX together to make
waiting unnecessary wherever possible. When a wait cannot be eliminated, make it understandable, visibly progressing, and compatible with doing something else without significantly
slowing down the processing.

**In practice:**

- Starting a recording should start listening immediately, once required
  microphone access is available. Model loading, including reloading an unloaded
  model, must happen in the background rather than gate audio capture. Show both
  facts clearly: **recording is active** and **the model is still loading**.
- Aim for the transcript to be finished, or almost finished, when the user stops
  recording. Deliver usable completed segments while the user continues speaking
  instead of withholding everything until the end.
- When work remains, provide meaningful, frequently updated, near-real-time
  feedback: the current stage, completed and remaining work, a progress bar where
  measurable, and an estimated remaining time where reasonably estimable. Update
  estimates as conditions change; make uncertainty clear rather than inventing
  precision or presenting animation as evidence of actual progress.
- Let users continue other activities while processing runs and make completion
  easy to notice and return to. The second-best experience after an instant result
  is a comprehensible wait with a useful sense of its remaining duration, not an
  unexplained spinner that demands attention.
- **Reduce the time a person must wait, as well as the time the device must compute.** When processing cannot be instantaneous, let the user leave as soon as their participation is no longer needed, show meaningful progress, and provide a direct route back to each result. For example, transcribe incrementally during recording; once the microphone stops, finish the remaining transcription in the background. Let users queue several audio files in one action, dictate while the queue is running, and review each result independently.

## 2. Intrinsic speed and efficiency: do less work, overlap what can run independently

**Intent:** Responsiveness must be supported by genuinely fast processing. Minimize end-to-end latency, CPU use, RAM use, disk activity, and disk footprint at all times so that local transcription remains practical on the devices people already own, including during long recordings and resource contention. Resource consumption should be negligible when Utterlane is idle.

**In practice:**

- Minimize synchronous blocking, unnecessary dependencies, repeated computation,
  and data copying. Overlap capture, model preparation, transcription, and other
  independent work; keep expensive operations off the interactive path.
- **Make idle resource use negligible.** With no work running, aim for under 0.01% CPU across Utterlane and its helpers, keep their combined RAM footprint negligible apart from a speech model deliberately kept resident, and avoid recurring disk reads or writes and idle disk growth. Unload the model when its configured idle timeout expires, if enabled. Keep the disk footprint limited to necessary application files, selected models, and data required by the user's retention and recovery choices.
- Protect timely microphone capture and interface interaction when background
  inference competes for CPU or memory. More concurrency is useful only if it
  improves the overall experience without starving essential work.
- Process incrementally and keep working memory and queues bounded. Long sessions
  should not require holding the entire recording or transcript in RAM.
- Offer suitable smaller models and sensible defaults for constrained devices,
  alongside more capable models when resources permit. Explain speed, memory, and
  accuracy trade-offs rather than assuming one model suits every phone.
- Backpressure principle of shedding work before data: When the system falls behind, reduce redundant or optional work before discarding information: coalesce obsolete processing, reduce preview frequency, or disable enhancements before allowing queues to grow without bound and always avoid dropping user input at all cost, the user input is always to be saved.

* **Progressive parallel background processes for failure isolation, minimizing performance degradation of core processes, and immediate reactivity and being user attention release / being non-blocking to the user asap:** for all processes, we always need to extend our thinking to extreme conditions, such as importing and processing very very long audio files, how can we do that without overloading the device resources and without boring and blocking the user? The goals being to isolate failure between processes, minimizing performance degradation on other processes and especially core processes, and immediate visual reactivity to the user or at least be non blocking to the user so they can go do something else as soon as possible. Solutions include but are not limited to: progressive encoding/decoding, parallel background processing, ranking priority of processes depending on the immediate utility for users (eg, transcription is much more urgent because that's the primary and necessary deliverable the user expects from the app ; whereas audio data archival is a much lower priority since it's for potentialy later access but not even necessarily consumed by the user), rolling windows (bounded memory and CPU usage), queuing and batching, etc.
  - **Example — Rolling streaming throughout:** Design capture, decoding, transcription, visualization, export, and archival as incremental flows with bounded working memory. Retain only the required windows and backlog; reclaim chunks only after their consumers have advanced and authoritative input and committed results remain recoverable according to retention choices.
  - **Example — Live audio archival:** Encode microphone audio concurrently from a rolling recovery/backlog spool, independently of transcription, rather than waiting for a complete uncompressed recording. Encoding failure or cancellation must preserve capture, transcription, and recoverable audio.

## 3. Reliability through isolation: degrade gracefully, not all at once

**Intent:** Components should operate as independently as practical so that one
component's failure does not cascade into unrelated components or destroy the
overall workflow. The app should progressively lose only the capabilities that
actually depend on the failed component, retaining all useful functioning parts.

**In practice:**

- Model-loading or transcription failure must not stop audio recording. Audio
  capture has value independently of whether recognition is currently available.
- Optional speaker labeling (diarization) failing should leave plain transcription
  and audio capture working. A failure to insert text into another app should
  leave the transcript available for copying or export.
- Separate component lifecycles, failure handling, and recovery paths so that a
  failed processing task does not automatically cancel healthy tasks. Optional
  enhancements must not become prerequisites for the core workflow.
- **Continuity through fallback:** When a preferred component becomes unavailable,
  automatically continue through a functioning alternative whenever possible,
  preserving accumulated work and clearly indicating degraded operation without
  requiring immediate user attention. A fallback must not claim success until the
  alternative is actually functioning, and it must respect an explicit Stop or
  Cancel rather than restart an operation the user has ended.
  - For example, if a Bluetooth microphone disconnects during a meeting or lecture,
    continue recording through the phone microphone and show a persistent, clear
    warning. The user may not be watching the screen and should not lose the rest
    of the event because the preferred microphone failed. Preserve already captured
    audio; if the fallback also fails, explain the actual capture failure and retain
    recoverable work rather than silently pretending recording continues.
- Distinguish an unavailable enhancement from an actual capture failure. If a
  genuine microphone or storage constraint prevents continued capture, explain
  what stopped and preserve what was successfully captured or processed.
- Sustained device performance: Optimize for sustained responsiveness, not benchmark peaks. Calculate median or average and 95% quantile metrics to know how long it takes half or most of the time. Heat, battery use, memory pressure, and thermal throttling are part of performance, but do not be over precautious, these aspects should not stiffle innovation.

## 4. Preserve the user's work: recovery is part of the normal experience

**Intent:** A person's words and time are more valuable than a successful run of
any particular model. Save useful progress incrementally and make failures
recoverable, with clear next actions, so users do not have to repeat themselves or
reconstruct work unnecessarily.

**In practice:**

- Do not interrupt capture to repair a processing failure. Preserve the recording, explain the failure at an appropriate moment, and offer actionable recovery—such as retrying or choosing another compatible model—without requiring the user to repeat the recording.
- Authoritative data vs speculative work: Keep authoritative user input and committed results distinct from speculative or best-effort processing. Derived work may be recomputed, coalesced, or discarded for efficiency; source material and already-committed progress must never be silently lost.
- explicit dismissal discards temporary work; unexpected interruption preserves it for recovery.

**Assume a crash can happen after any input.** On Desktop and Mobile, protect a person's original input independently of recognition, export, history indexing, or a clean shutdown. Start a private, recoverable on-disk recording as capture begins; persist audio progressively and checkpoint committed transcript segments separately. A complete recording header, a final rename, a Stop event, or the speech model having started must never be prerequisites for finding previously captured speech. Apply the same principle to other irreplaceable input, including edits and notes.

On relaunch, detect interrupted sessions, identify the recoverable audio and any committed text, and let the person **recover and transcribe now**, **keep for later**, or **explicitly discard**. Leaving the notice, a failed retry, or another crash during recovery must preserve the source. Retrying must not duplicate a transcript or Markdown addition. Distinguish temporary crash recovery from permanent History: keep recovery private, explain its lifetime, and honor explicit deletion or a deliberate non-retention mode.

**How to check:** Terminate the recorder without running its shutdown handlers: before recognition, during a long capture, during finalization, and again during recovery. Reopen the ordinary app and compare the recovered audio and committed text with the known input. Check incomplete writes, storage failure, retry, deferral, and explicit discard. Measure and report the largest uncommitted tail; do not claim that samples still in device or process buffers are safely on disk. If storage cannot keep up or becomes unavailable, report the failure promptly and keep every recoverable prefix.

**Examples:**
- Preserve completed transcript segments as work advances. Keep saved audio
  available for replay and retranscription, subject to the user's retention and
  deletion choices; changing models or retrying must not discard usable results.
- Do not interrupt the user's speech with a model-recovery dialog. If the model
  fails to load while recording, continue recording. After the user taps Stop,
  explain that **the transcription model failed to load**, say what audio was
  retained, and present a button beneath the message that opens **Settings
  directly at model selection**. Let the user choose a smaller model that is more
  likely to fit available memory, or retry loading, and transcribe the retained
  audio without recording it again.
- Keep loading, recording, processing, and failure states distinguishable. Never
  report that audio is saved or transcription is complete unless it actually is.
- Make recovery compatible with privacy: respect disabled history, retention
  limits, and explicit deletion. Explain any resulting recovery limitation;
  recovery is not permission to retain recordings secretly or indefinitely.

## 5. Privacy and offline independence: keep the user's words on their device

**Intent:** Turning speech into text should not require surrendering private
thoughts or depending on a remote service. Local processing provides both privacy
and independence from network availability, service outages, and remote access
requirements.

**In practice:**

- Run speech recognition and speaker labeling on-device, without uploading audio
  or transcripts to a speech service. Recognition must remain usable offline after
  model setup, including in airplane mode.
- Support local model import as well as user-requested downloads. A download may
  require connectivity; ordinary recognition must not.
- Require no account and include no analytics or automatic remote reporting. Keep
  optional diagnostics local and under the user's control.
- Keep recording history private, with understandable retention, deletion, and
  export controls. Sharing or exporting must be intentional, with a clear boundary
  between Utterlane's local handling and the receiving app's handling of the data.

## 6. Faithful transcription: preserve meaning, language, and useful context

**Intent:** Speed is valuable when the resulting text represents what the person
actually said. Pursue accurate recognition in everyday conditions, including noisy ones,
preserving the speaker's meaning and language rather than making users adapt their
thoughts to the tool.

**In practice:**

- Use capable modern models and validate practical accuracy across ordinary
  voices, environments, and recordings. Do not trade away speech or usable context
  merely to make processing look faster.
- Capability-driven behavior and replaceability: Prefer capability-driven behavior over assumptions tied to model names, runtimes, or device models. Treat models and processing engines as replaceable components.
- Support natural multilingual speech and language changes within a recording
  without forcing restarts or unwanted translation.
- Allow personal vocabulary corrections for names and recurring errors. Offer
  speaker labels when they help follow a conversation, while making uncertainty
  explicit rather than confidently assigning an unsupported speaker.
- Communicate model and device limitations honestly. Near-real-time segment output
  is useful without promising instantaneous word-by-word text or perfect accuracy.

## 7. Fit into everyday life: reduce friction from speech to usable text

**Intent:** The app should fit the user's existing activities, language, and
preferred interaction methods. Capturing an idea, replying to a message, reading
a voice memo, or following a meeting should take little setup or context
switching, and should not require understanding speech-recognition internals.
The number of user actions (eg, taps) required for them to access the feature they
want or need should be as short as possible (eg, starting a transcript should be
one or two actions at most, sharing should be one, etc).

**In practice:**

- Expose transcription through the interaction surfaces users already work in, and minimize the number of deliberate actions required for common journeys.
- Use clear setup guidance, sensible defaults, understandable status messages, and
  accessible, localized controls. Keep advanced tuning available without making
  it a prerequisite for ordinary use.
- **Make Utterlane processes recognizable.** Give every process Utterlane launches its icon, including `utterlane-speech-worker.exe`, so users can identify it in graphical process managers. Omit the icon only if it materially increases resource use at launch or while running.
- Base user interface and user experience decisions on typical and common user journeys,
  apply the pareto rule: aim to fulfill with minimal burden/user actions 80% of the
  users' common needs, but implement options to support the more advanced/customized
  needs of the remaining 20%.

**Examples:**
- Make voice input available through compatible keyboard microphones,
  accessibility controls, and a floating microphone. Deliver text where the user
  is working, with copying or export as practical fallbacks.
- Accept shared or opened audio and offer optional folder monitoring so existing
  recordings can enter the same useful transcription workflow.
- Keep optional features and their permissions optional. File transcription should
  not require configuring live microphone shortcuts, and basic dictation should
  not require setting up meeting speaker labels.

## 8. Ownership and openness: a tool that remains the user's

**Intent:** People should control the tool, their data, and how they use it.
Utterlane's value includes being freely usable, inspectable, and adaptable, without
subscription dependence or artificial scarcity imposed on transcription. This is
not just ideological but implies technical objectives: the components should be
engineered and optimized to provide virtually unlimited transcripts, both in numbers
and duration, notably via using incremental and bounded processing (eg, streaming, rolling windows in RAM, etc), so resource use does not grow unnecessarily with session length.

**In practice:**

- Regularly reevaluate if better (more accurate, faster, smaller) models are available.
- Regularly monitor if implementations can be optimized further (eg, for speed, lower RAM usage, accuracy, etc).
- Keep the app free and open source, with no required account or subscription,
  per-minute charges, or service-imposed transcription quotas. Physical device
  limits still exist; they should be handled transparently rather than confused
  with artificial usage limits.
- Let users choose compatible models, customize corrections, control optional
  features, and decide what recordings to retain, delete, or export.
- Keep the source available to inspect, build, improve, and redistribute under
  its license. Make contributions and corrections welcome, with verification
  proportionate to their impact.
- Abstraction and portability must earn their complexity. Prefer the simplest architecture that preserves these values on the primary platform; cross-platform reuse is beneficial only when it does not materially weaken performance, reliability, maintainability, or access to platform capabilities.
- Keep the audio, transcription, timing and speaker-labeling pipeline in shared, platform-independent Rust code, separate from the GUI. Put platform-specific code in GUI and host integration and in native packaging, not in the core pipeline. A platform capability that cannot be shared must sit behind a narrow boundary, and the shared path remains the default on every supported target. The core must be buildable and testable without the GUI.

## 9. Evidence-guided adaptation: measure the whole experience

**Intent:** Engineering decisions should follow observed end-to-end behavior rather than assumptions, fashionable techniques, or isolated microbenchmarks. Optimize what materially improves the user's experience while protecting accuracy, reliability, privacy, and recoverability.

**In practice:**

- Protect transcription latency first. Optional stages such as speaker labeling must yield CPU, memory and I/O to capture and transcription. Never trade time-to-useful-text or stop-to-finish for label parallelism; pause or throttle background labeling when it would degrade them.
- **Priority is not deferral.** A user-facing stage that can produce useful output while recording must run while recording and update progressively. Speaker labels in particular must appear during capture, not only after Stop. Finalization may refine labels already shown, but a post-Stop-only path is not an acceptable substitute for live labeling. Check that labels are visible before Stop and update as committed words arrive; inspecting only the final labels does not verify this.
- Measure latency and correctness together. A change that reduces inference time but increases missing last words is not an optimization. A backend that wins a synthetic benchmark but takes longer to initialize may not improve the user's experience. A lower-latency preview that makes finalization slower can be a regression. Emphasize those metrics without being limited to them: time-to-capture, time-to-useful-text, stop-to-finish, accuracy, resources and failure survival.
- Prefer representative workloads and on-device behavior (eg, in emulator or real device) when deciding what to optimize.
- Use adaptive defaults and detected capabilities where practical instead of hard-coded assumptions. If defaults cannot be adaptively set automatically, offer to add a user-facing option.
- Treat measurements as diagnostic evidence, not as product goals in themselves; an optimization is valuable only when the complete workflow becomes better without violating the other core values.

## 10. One capability-driven transcription pipeline across models

**Intent:** Every speech model should receive the same well-engineered user experience: fast real processing, fast perceived responsiveness, and robust, faithful transcripts. Optimize these together rather than treating model-specific speed tricks as substitutes for a complete workflow.

**In practice:**

- Keep window and span planning, shared seam handling, verified selective repair, capability-driven streaming selection, stable committed-prefix emission, queueing, dictionary corrections, and recovery in one shared transcription pipeline. Model backends plug into that pipeline only through explicit capabilities: usable word timings, overlap-candidate support, maximum live window and context, maximum saved/queue native span and context, local span repair, whole-recording local-attention refinement, native incremental streaming, and memory or thread limits.
- **Window and span planning:** Plan bounded live windows and model-native saved/queue spans from those capabilities, including context within the native input span, while preserving validated user runtime settings and keeping live transport bounded.
- **Shared seam handling:** Use one seam reconciliation contract for every timed overlapping model and input path, preserving append-only delivery, deterministic word ownership, and genuine repetitions instead of duplicating seams per model family.
- **Verified selective repair:** Deliver usable text early from the fast pass and reuse trusted windows only when compact, private, identity-bound receipts prove the same audio, model route and frame coverage; locally re-decode only questionable seams or gaps with bounded local-attention context and strict ordered anchor agreement, and fail closed to full replay whenever proof is absent, corrupt, mismatched, too large or disagrees.
- **Capability-driven streaming selection:** Use native incremental state where the backend exposes it and it is validated for accuracy, latency, memory, and sustained device behavior; otherwise use bounded windows with the shared seam handling. Document streaming limits honestly, including residual seam duplicates or casing errors that streaming cannot eliminate. A model that cannot decode incrementally must still receive the same responsiveness, robustness, append-only delivery, and recovery behavior instead of a separate degraded workflow.
- Reduce redundant work across models: avoid re-encoding or re-decoding accumulated audio, double chunking inside both the app and the engine, unbounded working memory, and work that grows quadratically with recording length. Preserve low time to first useful text and bounded latency alongside final accuracy.
- Propose engine-level improvements, including upstream CrispASR changes, when they benefit a model family or can be exposed as reusable capabilities. Keep model-specific math behind the engine boundary; share the product pipeline across current and future models.

## 11. Prove every transcription or speaker-labeling pipeline change with accuracy and speed evidence

**Intent:** Every change to the transcription pipeline or the speaker-labeling pipeline must earn its place through measured accuracy and speed evidence on representative audio. Correctness, latency, resource use and the complete user workflow are optimized together: a change that preserves or improves user-visible quality can justify a measured cost, while a change that consumes speed, memory or complexity without a meaningful accuracy or reliability gain is not worth shipping, even when its cost looks small. Speed evidence must measure work performed inside the tested process or device rather than absolute wall-clock time that other jobs on a shared host can distort. Unit tests and synthetic fixtures guide implementation, but they do not replace model-backed comparison against the previous path.

**In practice:**

- Before implementing or enabling a pipeline change, define the accuracy measure and the speed or resource measure on representative fixtures, and identify the baseline path, model, engine revision, threads, device or host, audio set and scoring rules.
- Measure both sides on the same inputs and conditions. For speech recognition, report word error rate and substitution, deletion and insertion counts, with seam repeats and casing regressions where relevant. For speaker labeling, report speaker-attribution accuracy, different-speaker errors, unlabeled words or diarization error rate and boundary offsets. Report inference time, stop-to-final latency and time to first useful text for live paths, and memory, thermal or battery behavior when the target permits.
- **Use interference-resistant speed metrics.** Compare computational speed with time consumed only by the tested process or worker: process CPU time (user plus system CPU time summed across its threads, and across helper processes when they participate), or the platform's process or thread CPU time on Android. Where a reliable hardware counter is available, record CPU cycles, task-clock cycles or retired instructions for the same workload and state the counter tool, scope and whether kernel time is included. Do not rank candidates by bare wall-clock elapsed time, because other applications, agents or virtual-machine guests sharing the host can slow one run without changing the work performed. Repeat the measurements, report median and spread, and treat differences within run-to-run variance or host interference as no demonstrated speed difference.
- Keep user-visible latency separate from computational speed. Wall-clock inference time, real-time factor, time to first useful text, stop-to-final latency and live streaming cadence remain required for interactive decisions because they include scheduling, input timing and device load, but label them explicitly as wall-clock or device-clock latency and do not use them alone to claim a computational speed gain or regression on a shared host.
- Make the trade-off explicit. For example, a 5% CPU-time cost that halves word errors is worthwhile; a 1% CPU-time saving with no meaningful accuracy gain is not. Record the decision, numbers and limits in the relevant QA or performance record so that it can be revisited.
- Use deterministic model-free tests to guard ownership, cancellation, fallback, bounds and lifecycle, and add model-backed accuracy and speed runs for every behavior change that affects recognition, segmentation, refinement, dictionary, streaming or speaker labeling. Host or emulator evidence must be labelled as such and must not be presented as phone performance.
- When a required model, fixture or device is unavailable, record the untested path, keep the change opt-in or disabled rather than enabling it on assumption, and state the return trigger and cost for closing the gap.

**How to check:** Before merge or enablement, present the completed benchmark table and trade-off to the user for validation, record the accepted or rejected decision, and link the exact candidate revision, model and audio hashes, engine and thread configuration, baseline and candidate accuracy metrics, interference-resistant speed metrics (process CPU time and CPU cycles where available, with metric scope and counter tool) and separately labelled wall-clock latency metrics in the QA record using [the standard benchmark template](docs/qa/benchmark-template.md). A reviewer can reproduce the comparison from the documented command. If the evidence is missing or shows no relevant gain, confirm that the change remains disabled or unmerged and record the pending measurement.

## Applying these values

Evaluate changes by their effect on the complete user journey: time to start
capturing, time to useful text, remaining work after Stop, practical accuracy,
resource use, and what survives a component failure. Optimize these together:
faster-looking UI must not conceal failure, speed must not silently drop words,
recovery must respect retention choices, and an optional feature must not make
the core experience fragile.

When values conflict, protect user input, correctness, privacy, and recoverability before optimizing secondary presentation or convenience. Prefer removing redundant work to removing information.

This file records the enduring intent that should guide their evolution.
See the [Desktop overview](README.md) for this project's status and the [Mobile project](https://github.com/lrq3000/Utterlane) for the independent Android implementation.
