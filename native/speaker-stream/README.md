# Incremental CrispASR speaker worker

The default Desktop speaker path is the in-source Rust `live_speakers::backend` trait and factory. The bundled Sortformer adapter runs this native helper in a child process. Observations use the take-local audio clock and attach only to accepted word timing. Batch-only factories cannot replace live labeling during capture.

The supervisor exchanges bounded messages with capture. It observes deadlines without joining the backend on capture or ASR threads. A backend failure clears the live estimate and reports that speaker labels are unavailable; plain captions continue. A non-cooperative Rust backend can be detached after its deadline, but retains the speaker slot until it exits. This avoids starting more workers against an already stuck host.

`speaker-cli-oracle` is a **test-only** Cargo feature of `crates/desktop`. It exposes `JobStore::run_legacy_speaker_oracle` for post-hoc qualification on the same saved Meeting or import. The normal label entry points continue to select V2 with the feature enabled; the oracle neither consults nor writes the V2 annotation. To compare in a staged Windows test bundle, build the existing `live` and `native_import_resume` witnesses with `--features speaker-cli-oracle`; run `streaming_speakers_attach_to_the_committed_meeting_without_another_decode` and `fresh_native_import_relabels_from_scratch` with the pinned native helper and fixture inputs. `native_speaker_adapter_processing_cost` compares only the native protocol calls and adapter setup, not whole-app responsiveness or ASR p95.

The worker runs the same Sortformer `low_latency` stream as [Utterlane Mobile](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/app/src/main/cpp/crisp_session_jni.cpp#L158-L209). It uses four CPU threads, 192 cache frames, 192 FIFO frames, a 160-frame update interval, and batches at most 16 **already buffered** steps. The build-local adaptation follows [Mobile's checked source changes](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/tools/native_stream_options.py); CrispASR owns the model implementation. The worker does not load a speech recognition model, download files, or use FFmpeg.

## Build and stage

Use the [Desktop CrispASR source pin `1e244ee`](https://github.com/lrq3000/CrispASR/tree/1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2) with the `ggml` submodule at `7c0a9284329b168cf29642b5c6b4b47abf6094b2`. Preserve CrispASR's and ggml's license and attribution notices when distributing the worker. From the Desktop repository, with the existing C/C++ toolchain and Python:

```shell
cmake -S native/speaker-stream -B <build-directory> -A x64 -DCMAKE_BUILD_TYPE=Release -DCRISPASR_SOURCE=<crispasr-source> -DUTTERLANE_CPU_TIER=baseline
cmake --build <build-directory> --config Release --target utterlane-speaker-stream
```

On Windows, `-DUTTERLANE_CPU_TIER` is required and selects the same instruction-set tier as the engine it will sit beside: `baseline` (generic x86-64), `avx2` (AVX2/FMA/F16C/BMI2) or `avx512` (AVX-512F). The definition lives once in [`native/crispasr-windows-tier.cmake`](../crispasr-windows-tier.cmake), so the worker and the engine cannot drift apart. A release stages three workers, one per `crispasr/`, `crispasr/avx2/` and `crispasr/avx512/` directory. Other platforms keep the historical fixed build and do not accept this option.

In the app bundle, stage `utterlane-speaker-stream` (`utterlane-speaker-stream.exe` on Windows) beside `crispasr`. No model weights are embedded.

On Desktop, this serves new Meetings with automatic speaker labels and retained text enabled when the speech worker provides a verified word clock. A finalized WAV decode can also provide its own word intervals for speaker-only replay of the sealed journal. If an imported result has no usable timing, the label request starts a fresh import. Missing speaker evidence leaves plain text readable. The legacy CLI is an optional test oracle only.

## Protocol and witness

The worker takes the explicit local speaker model and batch cap (`1`–`16`). After the eight-byte `ULSP` version-one marker, send a little-endian `u32` sample count followed by that many mono PCM16LE samples at 16 kHz. A push accepts at most 192,000 samples; a zero-count request means EOF. Each reply has three little-endian `u32` values (status, row count, transformer forwards completed this request), followed by up to 1,400 rows of eight IEEE 754 little-endian probabilities. The rows continue on the same 10 ms clock. A successful zero-row response means buffering. A nonzero status is terminal.

```shell
python native/speaker-stream/tests/protocol.py <worker> <speaker-gguf> <public-multispeaker.wav>
```

With the 31.5 s CrispASR [multi-voice smoke clip](https://github.com/CrispStrobe/CrispASR/blob/1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2/samples/multispeaker.wav) and the catalog Nemotron-3-Diarization Q8_0 on Windows x64, 12-second feed blocks produced 3,149 probability rows. Batch 1 ran 44 forwards in 15.19 s; batch 16 ran four forwards in 2.36 s. With 40 ms blocks, batch 16 still ran 44 forwards: it did not delay ready steps to manufacture a batch. All modes detected multiple active voices. These are native worker timings, including model startup, and do not establish end-to-end label accuracy or Stop latency.

Add `--reference-mix` for a diagnostic comparison on a deterministic 52-second composition of two excerpts from the pinned input. It measures **exact active-speaker sets** on speech frames against the two isolated stems; it assigns IDs on the first two turns and does not remap IDs for the return. In one Windows x64 run, batch 1 took 34.82 s (72 forwards), and batch 16 took 6.16 s (8 forwards). Both matched 43/43 frames of a short isolated utterance, 143/161 isolated return frames after a gap of over 40 seconds, and 46/46 overlap frames. Other isolated speech matched 1,506/1,536 frames at batch 1 and 1,505/1,536 at batch 16. This is a controlled comparison of model rows, with a fixed energy threshold for the stem reference. It does not score false positives during silence or establish real-meeting word attribution.

For the [recording-to-published-labels witnesses](../../crates/desktop/tests/live.rs), follow the [live benchmark staging instructions](../../crates/desktop/tests/fixtures/README.md) with both current workers in the bundle. Set `UTTERLANE_TEST_SPEAKER_GGUF` to the verified Nemotron-3-Diarization Q8_0 model and `UTTERLANE_TEST_MULTISPEAKER_WAV` to the pinned CrispASR sample, then run `live-benchmark.exe --ignored streaming_speakers_attach_to_the_ --test-threads=1 --nocapture` to exercise both the paced live route and a full-source replay.
