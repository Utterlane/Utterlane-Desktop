# Archived English speech benchmark fixture

[`jfk-inaugural-1961-ask-what.wav`](jfk-inaugural-1961-ask-what.wav) is John F. Kennedy saying “Ask what you can do for your country” in his January 20, 1961 inaugural address. It is an audio-only excerpt of the [Wikimedia Commons copy](https://commons.wikimedia.org/wiki/File:John_F._Kennedy_Inauguration_Speech.ogv) of the [JFK Library motion picture USG-17](https://www.jfklibrary.org/asset-viewer/archives/usg-17), sourced from National Archives record group 274.6, Records of the Joint Inaugural Committee 1961.

**Rights:** The [Commons file’s rights statement](https://commons.wikimedia.org/wiki/File:John_F._Kennedy_Inauguration_Speech.ogv#Licensing) identifies the source as a U.S. federal government work in the U.S. public domain under [17 U.S.C. § 105](https://www.law.cornell.edu/uscode/text/17/105) and applies the [Public Domain Mark 1.0](https://creativecommons.org/publicdomain/mark/1.0/). The JFK Library identifies the government collection and explains the status of works made in official duties. This fixture carries that provenance and rights statement separately from Utterlane’s code license. The captions are not included.

**Exact source and changes:** Use Commons’ [240p VP9/Opus WebM transcode](https://upload.wikimedia.org/wikipedia/commons/transcoded/7/74/John_F._Kennedy_Inauguration_Speech.ogv/John_F._Kennedy_Inauguration_Speech.ogv.240p.vp9.webm), SHA-256 `f67e097905489641d2392651b3022cc150fb6dd2fc620b6e726b7f6d4ca0fec1`. Decode its audio with Utterlane’s [FFmpeg 8.1 codec worker](../../../../native/audio-codec/README.md#build-and-exercise) using the `decode` command and a seekable stdin. Its output is 16 kHz mono signed PCM16LE. From that stream, take the half-open interval `[13_472_320, 13_520_320)` on the sample clock (14:02.020 through 14:05.020), then wrap those bytes in a standard mono PCM WAV header. No other editing was applied. The fixture is 96,044 bytes, 48,000 frames (3 seconds), SHA-256 `5cbd82f9d584fbdd22d7ef9ad6d308dcb28228e5c05ecd571dce3fc75b248945`.

The [opt-in live benchmark](../live.rs) repeats this short file 100 times with no inserted silence, resamples to 48 kHz, and sends 40 ms blocks at recording speed. It checks all 800 expected words in order, sample-exact recovery, and no restart from saved audio after Stop. The WAV and the expected words are checked into Git; the model, engine, and generated five-minute PCM are not.

On Windows, build the test from the repository root:

```shell
cargo test --release --locked --manifest-path crates/desktop/Cargo.toml --test live --no-run
```

In a scratch directory, copy the reported `live-*.exe` to `live-benchmark.exe` and place the matching timed-worker bundle in `crispasr/` beside it. The resident worker is discovered relative to the test executable. Set `UTTERLANE_TEST_CRISPASR` to the absolute path of that `crispasr/crispasr.exe` and `UTTERLANE_TEST_GGUF` to the local Moondream Parakeet Ultra Q8_0 GGUF. Keep the checkout in place so the executable can find the built-in fixture path. Leave `UTTERLANE_TEST_JFK_WAV` and `UTTERLANE_BENCH_*` unset and run from the scratch directory:

```powershell
.\live-benchmark.exe --ignored --exact measure_live_backlog_and_stop_replay --nocapture
```
