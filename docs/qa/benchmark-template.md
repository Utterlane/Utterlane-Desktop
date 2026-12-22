# Standard transcription and speaker-labeling benchmark record

Every change to the transcription pipeline or the speaker-labeling pipeline must be benchmarked against the established previous path for **both accuracy and speed** before it is merged or enabled. Deterministic unit, JVM and Python tests protect ownership, bounds, cancellation, fallback and lifecycle, but they do not establish model accuracy or user-visible speed. Present the completed benchmark table and trade-off decision to the user for validation before merge or enablement.

Report computational speed with interference-resistant metrics: process or worker CPU time and, where available, hardware CPU cycles or retired instructions. Wall-clock inference and user-visible latency remain required, but report them separately because other applications, agents or virtual-machine guests sharing the host can distort wall-clock time without changing the work performed.

This template is the standard structure for every new pipeline benchmark and QA record. Copy it into the dated QA report for the change, keep the same columns and units, and do not omit a metric because it is inconvenient. Report missing measurements as `not measured` with the reason and return trigger.

## 1. Candidate and decision

| Field | Value |
| --- | --- |
| Date and author | |
| Change summary / hypothesis | |
| Candidate branch and full commit SHA | |
| Base branch and full commit SHA | |
| Files or feature areas affected | |
| Decision question | Does this change improve accuracy or reliability enough to justify its speed, latency, memory or complexity cost? |
| Pre-agreed trade-off threshold or expected gain | For example: accept up to a 5% CPU-time cost for a 50% reduction in errors; reject a 1% CPU-time cost with no measurable accuracy gain |
| Required user validation | Pending / accepted / rejected / deferred, with date and rationale |

## 2. Reproducible setup

| Field | Value |
| --- | --- |
| Platform and host/device | OS, architecture, CPU/GPU, ABI, physical device or emulator, power/thermal state |
| Measurement conditions | Host/device load, plugged/battery, screen state, thermal state, run repetition count, and shared-host activity from other applications, agents or virtual-machine guests |
| Speed measurement method | Process/worker CPU-time clock and scope (for example `GetProcessTimes`, `clock_gettime(CLOCK_PROCESS_CPUTIME_ID)`, Python `time.process_time()`, or Android process/thread CPU time) and whether helper processes are included; hardware CPU-counter command and scope (`cycles`, `task-clock`, retired instructions, kernel included or not) when available, otherwise `not measured` with reason |
| Model(s) | Catalog id, file name, file size, SHA-256, quantization, backend/runtime revision |
| Engine and decoding settings | Engine commit, CPU kernels/tier, thread count, local-attention span, chunk and overlap, beam/greedy, hotword settings |
| Audio corpus | File name, SHA-256, duration, sample rate, channels, language, speaker/noise/style notes |
| Reference data | Transcript SHA-256 and provenance; speaker reference/intervals SHA-256 and provenance; edit policy |
| Command(s) | Exact reproducible command or script path |
| Raw outputs | Directory and transcript/result hashes; keep private audio out of Git |

## 3. Transcription accuracy and speed results

Use one row per variant measured on the same audio, model and conditions. Include the previous path and each candidate. For streaming or live features include first-text latency and stable-frontier evidence.

| Variant | Change description | Edits | WER % | Sub / Del / Ins | Adjacent repeats | Lowercase after stop | Punctuation errors or F1 | New / total calls | New inference CPU s | Schedule inference CPU s | New inference CPU cycles | Model load CPU s | Assembly ms | Time to first text wall s | Stop-to-final wall ms | Wall inference s / RTF | Peak RAM | Verdict |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| baseline | Previous path | | | | | | | | | | | | | | | | | |
| candidate | New path | | | | | | | | | | | | | | | | | |

**Speed metric rules:** The primary speed comparison uses process or worker CPU time (user plus system CPU time across all participating threads and helper processes) and, where available, hardware CPU cycles or retired instructions with the exact counter tool and scope recorded. Repeat each variant, report the median and spread (min-max or p95) for the primary metric, and treat differences within run-to-run variance or shared-host interference as no demonstrated speed difference. Wall-clock inference seconds, real-time factor, time to first useful text, stop-to-final latency and streaming cadence are separate user-visible latency observations and must not be used alone to rank computational speed on a shared host. Do not compare absolute wall-clock runs from different host-load conditions; base the speed verdict on the process CPU time or cycle metric.

**Derived trade-off:** report `delta_WER_percent = candidate - baseline`, relative error change, `speed_delta_percent = (candidate_cpu_s - baseline_cpu_s) / baseline_cpu_s * 100` using the primary interference-resistant metric (process CPU time or the recorded hardware-cycle counter), and whether the accuracy gain justifies the cost. Report wall-clock latency deltas separately and label them as wall-clock observations. Report one-off host measurements as host measurements, never as phone latency or memory claims.

**Streaming-specific fields when applicable:** first non-empty update sample and wall time, first committed text sample and wall time, stable frontier at each update, cumulative process CPU time or cycles at each update when available, number of pushes/windows, chunk seconds and overlap, held-back overlap, final tail behavior, maximum encoder frame history or bounded state, and any observed omissions, repeats or casing regressions. State explicitly that streaming still cannot eliminate every duplicate, missing or mis-capitalized boundary word.

## 4. Speaker-labeling accuracy and speed results

Use one row per variant measured on the same multi-speaker audio, model and conditions. Keep plain-text results available in the same record so label failures cannot hide transcription changes.

| Variant | Change description | Matched words | Speaker-attribution accuracy % | Different-speaker words (rate %) | Unknown/unlabeled words (rate %) | Speaker error rate or DER % | DER miss / false alarm / confusion % | Boundary offset median / p95 ms | Speaker turns | Overlap attribution % | First label wall s | Labels-on tail wall ms | Inference CPU s | Inference CPU cycles | Forwards / calls | Peak RAM | Verdict |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| baseline | Previous path | | | | | | | | | | | | | | | | |
| candidate | New path | | | | | | | | | | | | | | | | |

**Speaker-labeling error definitions:**

- **Speaker-attribution accuracy:** matched reference words assigned the expected speaker divided by all matched reference words.
- **Different-speaker words / rate (speaker substitution):** matched words assigned to a different known speaker rather than the expected speaker; report the raw word count and percentage of matched words. This is the speaker-labeling analogue of a transcription substitution.
- **Unknown/unlabeled words / rate:** matched words with an unresolved `Unknown` label or withheld label; report the raw count and percentage. A label system that refuses to guess is safer than a wrong label, but a high rate still reduces usefulness.
- **Speaker error rate (SER) or diarization error rate (DER):** for reference speaker intervals, `(missed speech + false-alarm speech + speaker-confusion time) / total reference speech time`, with the three components reported separately when intervals are available. Do not substitute word-level accuracy for DER when reference intervals exist.
- **Boundary offset:** absolute difference between predicted and reference speaker-change times in milliseconds, reported as median and p95; also report speaker-turn count so over-segmentation is visible.
- **Overlap attribution:** percentage of reference overlapped-speech words or frames assigned to the correct speaker, or `withheld` when the product intentionally leaves overlapped speech unlabeled; report the corresponding unknown rate.
- **First label / labels-on tail:** first definite speaker label relative to audio start for live paths, and additional time from plain-text completion to final labels after Stop. Report label coverage of committed words as well as latency, and label these wall-clock observations separately from inference CPU time.
- **Speed and resources:** native inference process CPU time and hardware CPU cycles when available as the speed comparison, with the counter tool and scope recorded; report wall-clock first-label latency, labels-on tail and real-time factor separately as user-facing latency observations. Report forwards/calls, RTF, peak RSS/PSS and thermal/battery observations on a physical device when available. Label scheduling that yields to transcription must not be reported as label speed unless text latency is also unchanged.

## 5. Trade-off and validation

| Question | Answer |
| --- | --- |
| Accuracy verdict | Improved / unchanged / degraded / mixed, with exact numbers |
| Speed metric and spread | Primary process CPU time or CPU-cycle metric with median and spread; wall-clock latency observations listed separately |
| Speed and resource verdict | Faster / within threshold / slower / mixed, with exact numbers and the primary interference-resistant metric |
| Are all error-type changes within the agreed threshold? | |
| Is the change worth shipping? | Yes / no / defer, with the explicit accuracy-versus-speed rationale |
| User validation outcome | Accepted / rejected / deferred by the user, with date |
| Remaining limits and untested paths | Unavailable model/device/fixture, synthetic-only coverage, broader corpus gaps, thermal or memory gaps, and return triggers |
| Follow-up action | Keep, enable, keep opt-in/disabled, tune, revert or remeasure |
