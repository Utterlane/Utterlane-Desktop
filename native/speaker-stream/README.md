# Incremental CrispASR speaker worker

The worker runs the same Sortformer `low_latency` stream as [Utterlane Mobile](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/app/src/main/cpp/crisp_session_jni.cpp#L158-L209). It uses four CPU threads, 192 cache frames, 192 FIFO frames, a 160-frame update interval, and batches at most 16 **already buffered** steps. The build-local adaptation follows [Mobile's checked source changes](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/tools/native_stream_options.py); CrispASR owns the model implementation. The worker does not load a speech recognition model, download files, or use FFmpeg.

## Build and stage

Use the [Desktop CrispASR source pin `1e244ee`](https://github.com/lrq3000/CrispASR/tree/1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2) with the `ggml` submodule at `7c0a9284329b168cf29642b5c6b4b47abf6094b2`. Preserve CrispASR's and ggml's license and attribution notices when distributing the worker. From the Desktop repository, with the existing C/C++ toolchain and Python:

```shell
cmake -S native/speaker-stream -B <build-directory> -DCMAKE_BUILD_TYPE=Release -DCRISPASR_SOURCE=<crispasr-source>
cmake --build <build-directory> --config Release --target utterlane-speaker-stream
```

In the app bundle, stage `utterlane-speaker-stream` (`utterlane-speaker-stream.exe` on Windows) beside `crispasr`. No model weights are embedded.

On Desktop, this speeds up new Meetings with speaker labeling and retained text enabled, when the speech worker can prove timed coverage. The legacy labeling job remains available for existing transcripts, imports, and recordings that need speech fallback. Linux and macOS can build the speaker helper from the same source; the application needs a native timed speech worker on those platforms before it can consume its probabilities.

## Protocol and witness

The worker takes the explicit local speaker model and batch cap (`1`–`16`). After the eight-byte `ULSP` version-one marker, send a little-endian `u32` sample count followed by that many mono PCM16LE samples at 16 kHz. A push accepts at most 192,000 samples; a zero-count request means EOF. Each reply has three little-endian `u32` values (status, row count, transformer forwards completed this request), followed by up to 1,400 rows of eight IEEE 754 little-endian probabilities. The rows continue on the same 10 ms clock. A successful zero-row response means buffering. A nonzero status is terminal.

```shell
python native/speaker-stream/tests/protocol.py <worker> <speaker-gguf> <public-multispeaker.wav>
```

With the 31.5 s CrispASR [multi-voice smoke clip](https://github.com/CrispStrobe/CrispASR/blob/1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2/samples/multispeaker.wav) and the catalog Nemotron-3-Diarization Q8_0 on Windows x64, 12-second feed blocks produced 3,149 probability rows. Batch 1 ran 44 forwards in 15.19 s; batch 16 ran four forwards in 2.36 s. With 40 ms blocks, batch 16 still ran 44 forwards: it did not delay ready steps to manufacture a batch. All modes detected multiple active voices. These are native worker timings, including model startup, and do not establish end-to-end label accuracy or Stop latency.

For the [recording-to-published-labels witness](../../crates/desktop/tests/live.rs), follow the [live benchmark staging instructions](../../crates/desktop/tests/fixtures/README.md) with both workers in the bundle. Set `UTTERLANE_TEST_SPEAKER_GGUF` to the verified Nemotron-3-Diarization Q8_0 model and `UTTERLANE_TEST_MULTISPEAKER_WAV` to the pinned CrispASR sample, then run `live-benchmark.exe --ignored --exact streaming_speakers_attach_to_the_committed_meeting_without_another_decode --nocapture`.
