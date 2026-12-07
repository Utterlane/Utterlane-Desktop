# How Desktop reduced the work left at Stop

The bottleneck was replay. In the [original five-minute Windows trace](superpowers/specs/2026-12-01-live-inference-trial-design.md), 288 of 299.92 seconds had already been transcribed when the input ended, but none qualified for reuse. Finalization started again at frame zero and took 57.33 seconds. The optimization kept the same local CrispASR runtime and Moondream Parakeet Ultra Q8_0 model.

1. **Keep the model resident and separate preview from durable work.** Desktop already had a resident model and independent tentative captions. The comparison showed that decoding a fresh draft every second could compete with durable recognition and make Stop slower. The short-pause trial used three-second drafts, a small bounded queue, and 150 ms quiet cuts after at least three seconds of audio. The quiet boundary had to be verified against the saved PCM before reusing a prefix. It became the automatic fallback for decoders without native word timing.
2. **Follow the saved PCM instead of building a second audio backlog.** Recognition and archival have separate read cursors over the capture store’s acknowledged WAV parts. Once capture ends, the recognition reader receives EOF, finishes its remaining windows, and checkpoints their text before sealing. Stop can finish in the background; Discard and Quit cancel recognition. A failed trial, stale decoder, or delayed reader does not alter the original samples.
3. **Decode overlaps and join complete words once.** The timed route uses 3–10-second windows with up to one second of context on each side and a 600 ms quiet-cut rule. The resident worker supplies native word starts on the source frame clock. Neighboring windows agree on a single shared word join; an isolated match at different times is insufficient. Independent cuts at the same timestamp duplicated words in an early experiment. Unreliable timing or a disputed join triggers complete-source fallback.
4. **Reuse only a complete, verified result.** Stop proof binds contiguous checkpointed frames to the sealed journal and the selected engine/model. Tentative captions use an already decoded window and never count as completed work. The app negotiates the worker protocol off the capture path, then validates timing for each decoded window. If the worker cannot supply usable timing before the first checkpoint, the short-pause route takes over. A later timing or seam failure requires final recognition from the saved original. Stop progress uses committed frames; older builds safely fall back to decoding the source when they cannot read the proof.

The recording clock and the 500 ms capture tail improve visibility and protect the final word; neither accounts for the reduction in decoding work. The full-decode preference, recoverability, optional independent speaker labels, and file-free captions-only Lecture remain available.

## What the measurements establish

The [historical comparisons and native worker details](superpowers/specs/2026-12-01-mobile-live-pipeline-port-design.md) record 57.33 s before the port and 1.79 s after the port on a repeated 299.92 s English fixture, with no replay, all 1,326 words in order, and sample-identical saved audio. The same normal build finished the 50.90 s bilingual fixture in 1.55 s and had seven word errors out of 140, versus eight for the old reference. These are individual Windows CPU runs timed from the end of the PCM feed; they exclude the 500 ms native Stop tail. The maintainer subsequently confirmed the optimized app is very fast in ordinary use and leaves almost no backlog at Stop. That observation is separate from the instrumented measurements.

The [standard archived English input](../crates/desktop/tests/fixtures/README.md) repeats a rights-documented three-second JFK excerpt 100 times without inserted silence. On the same Windows CPU, CrispASR binary and speech GGUF, the pre-port reference replayed it and published the final result **74.01 s** after the feed ended. The default timed route finished in **2.85 s**; a fresh run after hardening timing validation finished in **1.75 s**. Both optimized runs had 280 s already reusable at feed end, all 800 expected words in order, and sample-identical recovered PCM. The fresh run reported the first tentative text at 13.44 s and the first committed text at 23.04 s. These are individual controlled-feed runs, not a latency distribution; some overlapped with build or test activity. A longer alternate cut from the archive took the full-source fallback and recovered all expected words. The repeated clip does not represent a conversation or establish that arbitrary continuous speech will never need fallback.

## An earlier first window

The timed live scheduler uses at most five owned seconds in the first window during capture and the usual ten seconds thereafter. It keeps the usual quiet-cut rule and up to one second of right context. If capture ends before a cut scheduled solely for earlier text has that context, the buffered take is decoded once in full. The first caption comes from an authoritative window; the app does not run a separate draft decode. The same shared word join and replay checks still apply.

On two paced 30-second runs of the archived English phrase on Windows, the first tentative caption appeared **7.48–7.56 s** into the feed versus **13.72–17.16 s** for the released baseline. Feed-end to final took **1.42–2.74 s** versus **2.17–5.44 s**. All four runs preserved the 80 expected words, sample-exact PCM, and no replay. These are individual controlled runs; the Stop timings do not establish a general speedup.

The combined candidate repeated that check at **7.00 s** to first text and **1.89 s** from feed end to final, again with all 80 words and exact PCM without replay. At the resident decoder boundary, an active disk-backed recording takes the next available call; an in-flight call finishes, and the previous recording retains its queue position after the capture tail closes. Quiet finalization windows wait for that same decoder without launching another model on ordinary contention. A completed-work progress report extends the response deadline only if its counter advances. A short native call that exposes no intermediate progress retains an opaque response timeout; it cannot be identified as a computational stall from silence alone.

The final short-Stop check used a 5.5-second feed and kept all eight words and exact PCM without replay; a scheduler regression test confirms one decode at this boundary. The 30-second confirmation reached first text at **8.44 s** and final text **1.52 s** after feed end, again with all 80 words and no replay.

## Priority: multiple speakers

The main cost was a redundant speech decode. The legacy speaker pass ran recognition again after plain text was ready, then rejected the labels if the second transcript differed. The optimized Meeting path keeps the existing speech and speaker models, gets speaker activity from Mobile's incremental Sortformer stream, and attaches it to the words from the decode that produced the plain transcript.

### What changed

1. **Run speaker inference while recording.** A [companion worker built from pinned CrispASR source](../native/speaker-stream/README.md) runs only Sortformer for automatic Meeting speaker activity. It follows fresh, saved PCM from the primary track independently of the overlapping speech windows. An audio-only Meeting can still show activity. The speaker worker keeps its own history and uses a bounded queue so backpressure cannot make speech recognition wait.
2. **Batch only work that is already ready.** Use Mobile's `low_latency` profile: four CPU threads, 192 speaker-cache frames, 192 FIFO frames, and a 160-frame cache update interval. One model forward can process up to 16 complete buffered steps when inference falls behind. With little backlog, a single ready step runs immediately; batching adds no wait to fill a batch.
3. **Attribute the words that will actually be published.** Combine Sortformer's 10 ms probabilities over the committed word intervals on the same audio clock. Validate the worker's clock and match the spans to the retained plain transcript before saving labels. Ambiguous words can remain unlabeled. Plain text is published independently, and labels do not change the words or the original audio.
4. **Preserve the savings on full-source WAV replay.** If the live speech joins cannot be reused, the resident speech worker can return optional word timings from the same finalized WAV decode that supplies the text. Once that text is published, rerun only Sortformer over the verified journal using those timings. This avoids keeping an unbounded history of live probabilities.
5. **Reuse timing from quiet-join final windows.** When final recognition uses the sealed journal’s quiet PCM joins, Desktop offsets the word intervals on the original clock and verifies the journal and PCM parts before speaker-only replay. When a requested label pass has no usable timing, whether the source is an import or a recorded take, queue a separate fresh recognition and label its own result. Use the original import in place, or read the eligible recording or retained primary audio under its existing retention policy. The earlier words and source are unchanged. If the fresh decoder still provides no verified timing, preserve its plain result and report the label failure once. The [legacy CLI oracle](../native/speaker-stream/README.md) is test-only.
6. **Keep requests across interruption.** Record the label intent before starting an attempt. A restarted controller can resume fresh recognition or label its already completed result. A new Meeting can preempt a reproducible final label request and retry it after capture. If the attempt depended on the old live stream, explicitly retire it without another speech decode. Quit bounds the controller's wait, and the native process has independent cancellation supervision.

### What the speaker measurements establish

A Windows bench fed CrispASR’s [31.5-second multi-voice sample](https://github.com/CrispStrobe/CrispASR/blob/1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2/samples/multispeaker.wav) through the production capture and job stores with Ultra Q8_0 and Nemotron-3-Diarization Q8_0. The direct engine smoke identified multiple speakers. The full job on the optimized route replayed the saved audio and published plain text in **4.62–5.77 s**; the diagnostic run traced replay to a disputed seam. The label stage rejected its result at **10.50–12.33 s** because its second speech decode disagreed with the retained text. The same test on the pre-port `main` attributed four spans to two speakers in one run (9.81 s after feed end) and failed the exact-text check in another (12.23 s); in the diagnostic pair the two versions published identical plain text. Both preserved the plain result and exact recorded PCM. This is a reproduced limitation of the second-pass contract, with no established change in failure rate. The same words read by different voices are a smoke test, not a representative meeting or a speaker-accuracy reference.

The bundled DLL’s [`crispasr_diarize_segments_turns_abi`](https://github.com/CrispStrobe/CrispASR/blob/1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2/include/crispasr_session.h#L310-L337) returned eight turns for two speakers in **1.28 s** on that sample with one thread and no ASR call. In a separate comparison of the streaming worker against itself on that same sample, batching reduced the backlogged run from 44 forwards to four and from **15.19 s to 2.36 s**. With 40 ms input blocks, the 16-step cap still resulted in 44 forwards. All three runs returned 3,149 probability rows. These are native worker timings, including model startup; the paced Meeting and replay tests below measure the app path.

A separate **10.2 s** paced Windows recording-to-labels witness used two excerpts from that sample and a quiet join. In the final verification run it published plain text in **1.22 s** and both expected speaker spans in **1.40 s** after feed end, using the same words and sample-exact recovered PCM. Earlier runs measured **1.25–2.01 s** to text and **1.51–2.22 s** to labels. On that same input, the prior timed transcription with the legacy label stage delivered plain text in **3.14 s** and rejected mismatched labels at **6.76 s**. These are controlled runs, not a latency distribution; feed end does not include physical microphone Stop behavior.

The **31.5 s** uncut source exercised the full-source replay path. With the timing-capable speech worker and a backlogged input, the historical run delivered plain text in **8.05 s** and four spans for two speakers in **9.97 s** after feed end. It placed distinct speakers in the two known source intervals, preserved the exact PCM, and passed without the legacy CLI. These historical figures do not qualify the V2 branch. Ambiguous or failed timed attribution never changes the plain text.

A [35.7-second quiet-join witness](../crates/desktop/tests/quiet_meeting.rs) used three repetitions of two approved voice excerpts without live reuse. Two windows published plain text in **5.64 s** and Sortformer alone published six spans **2.62 s** later, with both voices checked after the join and all 571,200 saved PCM frames unchanged. The plain-only control returned identical text and took **6.78 s**. The released host still passed the paced and replay Meeting checks with the new worker; the new host with the released worker still published the two-window plain result without restarting recognition. These checks cover protocol compatibility and attribution on this fixture, not a general Meeting speedup.

On a [controlled 52-second reference mix](../native/speaker-stream/README.md#protocol-and-witness), batching reduced native worker time, including model startup, from **34.82 s to 6.16 s** (72 to eight forwards). Both settings matched the exact active-speaker set on 43/43 frames of a short isolated utterance, 143/161 isolated return frames, and 46/46 overlap frames. Other isolated speech differed by one frame out of 1,536. These are stem-based activity scores. Native microphone timing and representative meeting accuracy remain open in the [Mobile audit](superpowers/specs/2026-12-01-mobile-live-optimization-audit.md).

The [70.8-second paced Meeting witness](../crates/desktop/tests/live.rs) repeated two independently identified excerpts from the same public source six times. The final Windows CPU run showed its first plain caption at **7.28 s** and its first directly supported, journal-committed speaker label at **13.80 s**. It published plain text **2.80 s** after the feed ended and the twelve speaker spans **3.11 s** after feed end, without speech replay or changed samples. The two speaker IDs stayed distinct on every return and matched their expected turn interiors for **18.6 s** and **16.2 s**, respectively. The reference does not score transition regions, overlap, or novel voices. Separate attribution tests with unequal overlap cover both sustained overlap and overlap over most of a short word. **One speaker** uses the declared speaker and verified recording duration with no diarization. V2 shows speaker activity independently of text, marks draft excerpts provisional, and settles or retires each excerpt using acknowledged word evidence.

The [Windows import witnesses](../crates/desktop/tests/native_import_resume.rs) kept original file bytes exact. Retry skipped the verified 30-second prefix of a 33-second import and recognized the remaining three seconds in **0.98 s**. With the test-only reference to the speech model removed after plain publication, the WAV-only bundle attributed two voices in **1.15 s**, and a compressed 313.2-second fixture attributed both voices after the five-minute boundary in **28.23 s**. The latter mostly measures streaming Sortformer through silence. The separate timing file can be lost or damaged without preventing the plain transcript from opening.

In the [native admission witness](../crates/local-asr/src/resident.rs), an in-flight call completed in **1.97 s** while two other requests were waiting. After that call released the worker, the active recording returned text in **1.43 s**; the older queued import returned in **3.54 s**. This measures the decoder queue with a trusted audio fixture, not hotkey or microphone latency.

## Why live input still uses the source-rate clock

A 24-second paired handoff experiment compared source-rate windows with one-time conversion to 16 kHz mono. The smaller input reduced request bytes from **5,376,060** to **896,060** and returned identical timed words. Across four observations per variant, median decode time rose from **4.285 s** to **4.510 s**, before counting conversion. The experiment did not establish an end-to-end benefit; source-rate windows remain the default.

**Settings → Advanced → Pre-normalize to 16 kHz** opts compatible timed live recognition into bounded one-pass conversion. In a separate Windows CPU regression using Parakeet Ultra Q8_0 and the repeated 30-second public JFK phrase at 48 kHz, both settings returned identical text with all 80 reference words, no replay, and unchanged recorded PCM. This was a buffered-feed correctness check, not a latency comparison. Native Linux/macOS qualification is pending.

## Why the dynamic cadence was scrapped

Live labels at full rate do not keep up on the pinned 70.8 s Windows fixture: the recorded baseline is **0.7562 audio/wall**, a **22.8 s** Stop-to-final-label tail, and about **2 CPU-seconds per audio-second**. The speaker worker is slower than realtime while ASR also occupies the machine. The coverage experiment asked whether processing less audio could buy back that gap without changing who spoke.

The answer is no. At **75% stride coverage** (6 s processed, 2 s skipped), the run saved about **11% wall** and **26% CPU** while attributing **1 of 92 reference-labeled words** to the wrong speaker in one segment; 17 words in six segments also had no label. At **75% duty** (1.5 s on / 0.5 s off), it saved about **10% wall** and **24% CPU**, but **5 of 92 words** were attributed to the wrong speaker in one segment and 18 words in ten segments had no label.

The performance gain is not proportionate to the accuracy loss. A tenth of the wall time does not justify losing a correct speaker on any word, and the requirement is zero different-speaker segments and every segment labeled. The screen stopped at 75%; lower coverage was not run because the first point already failed, and removing more evidence can only increase the loss.

**The dynamic cadence is scrapped. No settings control for it will ship.** The final-pass path is not part of the product. The remaining lever is a cheaper identity-preserving model, not a wider skip cap.

### Coverage screening

One run per point against the same full-rate labels-on reference, with the final pass off to isolate live identity. Identity is counted only on words where the reference has a speaker; a different non-null speaker and an unlabeled word are separate outcomes.

| Point | Pattern | Audio/wall | Wall s | CPU s | Identity agreement | Different-speaker words / segments | Unlabeled words / segments | Boundary median / p95 ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Full rate reference | every window | 0.6585 | 107.509 | 183.563 | 100% (92/92) | 0 / 0 | 0 / 0 | 0 / 0 |
| 75% duty | 1.5 s on / 0.5 s off | 0.7295 | 97.051 | 140.234 | 75.0% (69/92) | 5 / 1 | 18 / 10 | 480 / 2560 |
| 75% stride-style control | 6 s on / 2 s off | 0.7371 | 96.048 | 135.312 | 80.435% (74/92) | 1 / 1 | 17 / 6 | 0 / 2000 |

The reference and both 75% runs were measured on the same host; the control's pre-run check recorded concurrent `cargo` and `utterlane_desktop` test processes, so wall and CPU are contended. The identity counts are the schedule result. The lower coverage points were not run after the 75% failures.

The mobile measurement is **3.586 wall/audio**; speaker labeling cost **93 s** of ASR contention, and overlap alone saved only **3.2%**. That is the same conclusion: concurrency is not a substitute for less identity-preserving work.

## What the speaker stage still costs

The current model, Nemotron-3-Diarization Q8_0, is **102.1 MiB** and consumes about **2.0 CPU-seconds per audio-second** on the pinned desktop fixture. On the ARM emulator, speaker labeling adds about **93 s** of work to **93.7 s** of audio and takes CPU time away from ASR. These are measured costs, not estimates from model size.

Three levers exist for that cost: process less audio, use a cheaper model, or use a smaller quantization of the same model. The adaptive cadence was evaluated and scrapped above. A cheaper model is the remaining lever; the Q5_K result follows.

Quantization is not a simple size-for-speed trade here. Speaker embeddings can degrade differently from ASR output under quantization because the model must keep voices separable rather than choose the next token. A smaller file is a candidate to be measured, not an assumed saving.

Any replacement is evaluated on identity accuracy on multilingual speech, CPU seconds per audio-second on ARM64, a license compatible with distribution, Android support, streaming behaviour, and integration effort against the existing replaceable speaker backend. The app already ships sherpa-onnx, so reuse of that runtime is evaluated first.

**Status:** Q5_K passed the pinned-fixture gate and is available as an optional, non-default speaker model. Q8_0 remains the default and Q6_K the documented fallback. Wider multilingual and ARM64 qualification plus a license review are still required before treating Q5_K as a general replacement.

### Q5_K trial

The Q5_K artifact was converted locally from the pinned Q8_0 with no network access:

```bash
crispasr-quantize Nemotron-3-Diarization.q8_0.gguf Nemotron-3-Diarization.q5_k.gguf q5_k \
  --tensor-type '^encoder\.pre_encode\.proj\.weight$=f32' \
  --tensor-type '^head\.=f32' \
  --tensor-type '^subpixel_upsample\.=f32' \
  --tensor-type '^preprocessor\.=f32'
```

The output is **73,715,776 bytes** (31.11% smaller than the 107,012,128-byte Q8_0), SHA-256 `28ab2ef94b80c694099952a7eed70a21682f5362c4399d97886b2d8d5e4235aa`. The pre-encode projection, all eight head tensors, both subpixel-upsample tensors and the mel filterbank are F32; the other 125 weight tensors are Q5_K.

The native worker loaded the file on the full 70.8 s fixture and returned **7,079 rows** in **9 forwards**, the same row count as Q8_0. Across three alternating worker repeats, Q5_K used **0.1627 CPU-s per audio-s** versus **0.2538** for Q8_0 (**35.9% lower**), took **3.793 s** versus **5.504 s** median wall (**31.1% lower**) and held **95.4 MiB** versus **125.5 MiB** peak RSS (**24.0% lower**).

Two paired word-level witness runs with final labels off and full-rate fixed labeling gave **92/92 reference-labeled words the same speaker**, **zero different-speaker segments**, **zero unlabeled segments**, and **0 ms boundary offset**. The full process used **1.691** versus **2.329 CPU-s per audio-s** (**27.4% lower**), **89.48 s** versus **99.27 s** wall (**9.9% lower**) and **1,044.2 MiB** versus **1,074.8 MiB** peak RSS (**2.8% lower**).

The gate passes: identity is not worse than Q8_0 on this fixture and CPU is meaningfully lower. Q5_K is an optional catalog speaker model, not the default; its catalog entry is local-only because no published download exists, so the user selects the local Q5_K file. Q6_K remains the documented fallback.

### Quantization ladder

The Q5_K result invited the full ladder from the same upstream file. Twelve quantizations were produced with `crispasr-quantize` under the same four F32 carve-outs, each measured once on the pinned 70.8 s fixture and compared word by word against the upstream Q8_0.

| Quant | Bytes | Identity on the fixture | Gate |
|---|---:|---|---|
| q2_k | 38,635,072 | 72.727% of 132 words; 36 wrong-speaker words in 4 segments | fail |
| q3_k | 48,549,184 | 100%; no wrong or unlabeled word | pass |
| iq4_xs | 58,463,296 | 100% | pass |
| iq4_nl | 61,513,792 | 100% | pass |
| q4_0 | 61,513,792 | 100% | pass |
| q4_k | 61,513,792 | 100% | pass |
| q4_1 | 67,614,784 | 100% | pass |
| q5_k | 73,715,776 | 100% | pass |
| q5_0 | 73,715,776 | 100% | pass |
| q5_1 | 79,816,768 | 100% | pass |
| q6_k | 86,680,384 | 100% | pass |
| q8_0, re-quantized | 110,321,728 | 100% | pass |
| q8_0, upstream | 107,012,128 | reference | reference |

The cliff is between two and three bits, not between four and five: **q3_k at 48,549,184 bytes, 55% below the upstream file, still returned every reference word with its original speaker**, while q2_k moved 36 words to the wrong speaker in four segments. Eleven of twelve quantizations pass.

The identity column is the stable result; the timing columns are not. In the ladder pass the same Q8_0 bytes measured 0.1604 and 0.2734 CPU-seconds per audio-second, so the CPU figures carry up to roughly 70% run-to-run noise and are recorded as indicative only. Every row is a single run on one English, two-voice, clean and repeated fixture. It is not a multilingual evaluation, and every number is from this Windows x64 host and the CrispASR CPU backend: Android, ARM64, CUDA and Vulkan were not exercised. The IQ4 files are unweighted because `nemotron3_diar.cpp` does not install an importance-matrix collector. Whole-process peak RSS is ASR-dominated at about 1.9 GiB; the speaker worker alone peaks at 62-128 MiB, which is the figure that scales with the diarization file.

The ladder is published at <https://huggingface.co/lrq3000/Nemotron-3-Diarization-GGUF> with the per-file SHA-256 values, the exact conversion commands, the F32 carve-outs and the OpenMDW-1.1 attribution to NVIDIA's base model.

In the app, the incremental speaker path resolves the selected file against its catalog by size and then verifies SHA-256, so only catalogued files run there. The ladder rows above were measured through the runtime's offline Sortformer CLI, which accepts any GGUF; adding catalog entries is a model-selection change, not a quantization result.

**Other evaluated candidates, not adopted:** before this ladder, no smaller Nemotron GGUF was published; Q6_K and Q5_K were first produced locally from the official Q8_0, keeping the four F32 carve-outs, and the full ladder is now published as recorded above. LiteRT FP32 streaming Nemotron was evaluated and set aside: it removes the CPU cost rather than reducing it, at 0.238 RTF on a Galaxy S26 GPU with 100% frame agreement, but it needs a new runtime, a 199 MB model and device-dependent GPU support, and its FP16 variant changed speaker-cache frames and segment boundaries, so FP32 was the only parity-safe setting. The adopted route is the quantization ladder, which reuses the existing CPU runtime. pyannote plus CAM++ is about 31 MB and fast offline, but its meeting DER is roughly double Nemotron's (AMI 18.8 versus 9.25, DIHARD 21.4 versus 12.73) and it has no streaming path, so it is a fallback at best. The sherpa-onnx build already shipped by the mobile app compiles diarization out (SHERPA_ONNX_ENABLE_SPEAKER_DIARIZATION=OFF), so it is not a drop-in reuse.
