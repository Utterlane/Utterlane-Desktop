# Standard transcription and speaker-labeling benchmark record

Every change to the transcription pipeline or the speaker-labeling pipeline must be benchmarked against the established previous path for **both accuracy and speed** before it is merged or enabled. Deterministic unit, JVM and Python tests protect ownership, bounds, cancellation, fallback and lifecycle, but they do not establish model accuracy or user-visible speed. Present the completed benchmark table and trade-off decision to the user for validation before merge or enablement.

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
| Pre-agreed trade-off threshold or expected gain | For example: accept up to a 5% speed cost for a 50% reduction in errors; reject a 1% speed cost with no measurable accuracy gain |
| Required user validation | Pending / accepted / rejected / deferred, with date and rationale |

## 2. Reproducible setup

| Field | Value |
| --- | --- |
| Platform and host/device | OS, architecture, CPU/GPU, ABI, physical device or emulator, power/thermal state |
| Measurement conditions | Host/device load, plugged/battery, screen state, thermal state, run repetition count |
| Model(s) | Catalog id, file name, file size, SHA-256, quantization, backend/runtime revision |
| Engine and decoding settings | Engine commit, CPU kernels/tier, thread count, local-attention span, chunk and overlap, beam/greedy, hotword settings |
| Audio corpus | File name, SHA-256, duration, sample rate, channels, language, speaker/noise/style notes |
| Reference data | Transcript SHA-256 and provenance; speaker reference/intervals SHA-256 and provenance; edit policy |
| Command(s) | Exact reproducible command or script path |
| Raw outputs | Directory and transcript/result hashes; keep private audio out of Git |

## 3. Transcription accuracy and speed results

Use one row per variant measured on the same audio, model and conditions. Include the previous path and each candidate. For streaming or live features include first-text latency and stable-frontier evidence.

| Variant | Change description | Edits | WER % | Sub / Del / Ins | Adjacent repeats | Lowercase after stop | Punctuation errors or F1 | New / total calls | New inference s | Schedule inference s | Model load s | Assembly ms | Time to first text s | Stop-to-final ms | Wall/RTF | Peak RAM | Verdict |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| baseline | Previous path | | | | | | | | | | | | | | | | |
| candidate | New path | | | | | | | | | | | | | | | | |

**Derived trade-off:** report `delta_WER_percent = candidate - baseline`, relative error change, `speed_delta_percent = (candidate_time - baseline_time) / baseline_time * 100`, and whether the accuracy gain justifies the cost. Report one-off host measurements as host measurements, never as phone latency or memory claims.

**Streaming-specific fields when applicable:** first non-empty update sample and wall time, first committed text sample and wall time, stable frontier at each update, number of pushes/windows, chunk seconds and overlap, held-back overlap, final tail behavior, maximum encoder frame history or bounded state, and any observed omissions, repeats or casing regressions. State explicitly that streaming still cannot eliminate every duplicate, missing or mis-capitalized boundary word.

## 4. Speaker-labeling accuracy and speed results

Use one row per variant measured on the same multi-speaker audio, model and conditions. Keep plain-text results available in the same record so label failures cannot hide transcription changes.

| Variant | Change description | Matched words | Speaker-attribution accuracy % | Different-speaker words (rate %) | Unknown/unlabeled words (rate %) | Speaker error rate or DER % | DER miss / false alarm / confusion % | Boundary offset median / p95 ms | Speaker turns | Overlap attribution % | First label s | Labels-on tail ms | Inference s | Forwards / calls | Peak RAM | Verdict |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| baseline | Previous path | | | | | | | | | | | | | | | |
| candidate | New path | | | | | | | | | | | | | | | |

**Speaker-labeling error definitions:**

- **Speaker-attribution accuracy:** matched reference words assigned the expected speaker divided by all matched reference words.
- **Different-speaker words / rate (speaker substitution):** matched words assigned to a different known speaker rather than the expected speaker; report the raw word count and percentage of matched words. This is the speaker-labeling analogue of a transcription substitution.
- **Unknown/unlabeled words / rate:** matched words with an unresolved `Unknown` label or withheld label; report the raw count and percentage. A label system that refuses to guess is safer than a wrong label, but a high rate still reduces usefulness.
- **Speaker error rate (SER) or diarization error rate (DER):** for reference speaker intervals, `(missed speech + false-alarm speech + speaker-confusion time) / total reference speech time`, with the three components reported separately when intervals are available. Do not substitute word-level accuracy for DER when reference intervals exist.
- **Boundary offset:** absolute difference between predicted and reference speaker-change times in milliseconds, reported as median and p95; also report speaker-turn count so over-segmentation is visible.
- **Overlap attribution:** percentage of reference overlapped-speech words or frames assigned to the correct speaker, or `withheld` when the product intentionally leaves overlapped speech unlabeled; report the corresponding unknown rate.
- **First label / labels-on tail:** first definite speaker label relative to audio start for live paths, and additional time from plain-text completion to final labels after Stop. Report label coverage of committed words as well as latency.
- **Speed and resources:** native inference time, forwards/calls, RTF, CPU time, peak RSS/PSS and thermal/battery observations on a physical device when available. Label scheduling that yields to transcription must not be reported as label speed unless text latency is also unchanged.

## 5. Trade-off and validation

| Question | Answer |
| --- | --- |
| Accuracy verdict | Improved / unchanged / degraded / mixed, with exact numbers |
| Speed and resource verdict | Faster / within threshold / slower / mixed, with exact numbers |
| Are all error-type changes within the agreed threshold? | |
| Is the change worth shipping? | Yes / no / defer, with the explicit accuracy-versus-speed rationale |
| User validation outcome | Accepted / rejected / deferred by the user, with date |
| Remaining limits and untested paths | Unavailable model/device/fixture, synthetic-only coverage, broader corpus gaps, thermal or memory gaps, and return triggers |
| Follow-up action | Keep, enable, keep opt-in/disabled, tune, revert or remeasure |
