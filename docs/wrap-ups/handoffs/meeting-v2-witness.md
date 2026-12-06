# Matched Meeting V2 witness

The existing native Meeting witness is the reference for this test-only change. The two arms use its capture, journal/reuse, and final speech job with the same pinned fixture. Only the V2 speaker attachment and publication differ. A separate process runner measures CPU and working set for the host and its workers. The alternative of timing the GUI would require new product entry points to feed controlled PCM and observe precise timestamps; the legacy paired executable cannot test V2.

## Correctness verification on Windows

| Journey | Observed result |
|---|---|
| Runner unit checks | `python -B -m unittest discover -s tests -p test_measure_meeting.py -v`: 4 passed. Covers exchange percentiles, missing and out-of-capture accepted attribution, and rejection of mismatched fixture/workload, frame ranges or speaker mode. |
| Isolated test build | `python -B scripts/build_scratch.py --scratch %USERPROFILE%/ul-v2w run --toolchain 1.91.1 --variant meeting-v2-witness --peak-bytes 4294967296 -- test --release --manifest-path crates/desktop/Cargo.toml --test live --features meeting-bench --no-run`: passed with `--locked --offline`. The default `cargo tree -e features -i local-asr` does not enable `meeting-bench`. |
| Existing `live` integration tests | Staged executable with `--test-threads=1`: 1 passed, 0 failed, 7 ignored (native fixtures opt in). |
| Labels off → labels on, 10.2 s smoke | Both native runs used four ASR threads and passed sample-exact PCM, journal reuse, and raw-transcript equality. Each issued two resident exchanges of 96,000 and 99,200 frames. The off arm had no speaker worker or labels. The on arm observed V2 activity and provisional attribution before scripted Stop and published two verified spans without the legacy model. Before Stop, no accepted-word attribution was visible in the short case, so that metric was `null`. |
| Timed 70.8 s pair and thread sweep | Deferred until the host is quiet. Smoke timings are diagnostics only and cannot estimate label overhead. No independent product/UI or physical capture performance claim. |

The smoke receipt and both logs are under `%LOCALAPPDATA%/Temp/opencode/utterlane-meeting-v2-witness-smoke-review-20261206`. To repeat the smoke, replace `--quiet-watch "$base/phase1-long-run.py" --pairs 1` in the command below with `--smoke` and use a new output directory. The staged executable SHA-256 is `0b3c1bad128252d67c110089b260965331dcce72aeff13332212fc59f9bb3c78`.

The scratch batch `b50b213b542348d69dc4a06398b3684c` is **retained intentionally** for the quiet follow-up, with the staged executable and smoke receipt pinned. The batch wrapper measured a 344,641,536-byte peak volume draw on the initial build. This test harness does not require either accepted production executable to change.

**Open verification:** There are no known blocking defects in the smoke paths. A quiet six-period pair is still needed to see whether accepted attribution is visible during the longer feed and to obtain interpretable comparative timings. The optional thread sweep remains a separate follow-up after the pair.

## Quiet-run command

Run from the `meeting-v2-witness` checkout after the host is reserved for the test. The staged executable is a new test build of the current V2 source, separate from the retained production app binaries. It needs the local CrispASR bundle in `crispasr/` beside it, the two Q8_0 models, the approved CrispASR fixture, Python with `psutil`, and the retained Phase 1 `HostWatch` (the runner imports its gate without invoking the old benchmark). No installation or network is needed with those inputs. Use an unused output path. `--pairs 1` is an initial paired witness; for a balanced repeat, use additional pairs later in a fresh output directory.

```powershell
$base = Join-Path $env:LOCALAPPDATA 'Temp/opencode'
$models = Join-Path $env:LOCALAPPDATA 'Utterlane Desktop/models'
python -B scripts/measure_meeting.py --exe "$base/utterlane-meeting-v2-witness-stage-review-20261206/meeting-v2-witness.exe" --fixture C:/git/crispasr/samples/multispeaker.wav --speech-model "$models/parakeet-ultra-q8_0.gguf" --speaker-model "$models/Nemotron-3-Diarization.q8_0.gguf" --quiet-watch "$base/phase1-long-run.py" --out "$base/utterlane-meeting-v2-quiet-01" --threads 4 --pairs 1
```

The runner records exact arguments, input SHA-256 hashes, host identity, load checks, per-arm logs and `metrics.json`. It admits each arm after 12 quiet seconds under the existing gate and aborts on detected contention during or at the end of a trial. A quiet receipt means no contention was detected at the sample points. Each arm starts a fresh test process; with more than one pair the order alternates to reduce warm-cache bias. `--smoke` replaces the quiet gate and six-period fixture with a single 10.2 s correctness pair.

### Metric boundaries

- First plain, speaker activity, provisional attribution, and first non-provisional attributed excerpt are sampled during paced feed, once per 640-frame block (~40 ms). An absent accepted excerpt is `null`, even if final labels are published. The accepted observation uses the same public caption returned to consumers after the journal boundary; it is not an internal activity event. The scripted Stop is feed end and excludes the microphone controller's physical Stop tail.
- Stop-to-plain and Stop-to-labels are separate. Witness wall is capture setup through plain or label publication; process wall includes fixture loading, correctness checks and worker shutdown. CPU is sampled cumulative user+system time across the test process and its descendants; peak RSS sums sampled working sets and can count shared pages more than once. Sampling can miss transient peaks or the last CPU interval before a worker exits.
- `crates/local-asr/src/resident.rs` has the only library instrumentation. The explicit `meeting-bench` feature makes observation available; the collector stays dormant until the Meeting witness starts it. Each admitted result requires timed journal reuse through EOF, no reset, and successful timed resident exchanges, including the Stop work. The runner compares both request frame counts and owned ranges. The p50 (median) and p95 (nearest rank) are exchange wall times: they include PCM transport and worker response handling, exclude scheduler admission and model load, and do not claim model-only compute time. There is no product switch or timestamp hook.
