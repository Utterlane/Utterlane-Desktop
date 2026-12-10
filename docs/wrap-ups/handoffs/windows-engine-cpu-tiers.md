# Handoff: Windows engine CPU tiers

Status: implemented and verified end to end from a package produced by the release workflow. The merge commit is recorded on pull request [#6](https://github.com/Utterlane/Utterlane-Desktop/pull/6) rather than inside this file, so the record does not need a post-merge edit.
Branch: `fix/engine-cpu-dispatch` (base `main` 2e2c037).
Scope: Windows x64 engine packaging and launch for Utterlane Desktop.

## Verdict

The 0.31.0-0.31.2 Windows regression is reproduced and root-caused, and the adaptive engine is
shipped by the release workflow. On the reported host, a package built by that workflow selects the
AVX2 engine and transcribes correctly; the AVX-512 engine is present in the same package, selected
when the CPU reports AVX-512F, and cannot be executed on that host. Neither the reported host nor
the GitHub runner reports AVX512F, so AVX-512 execution remains unverified in both environments and
is recorded as a limit rather than claimed.

## Journey / failure matrix

| ID | Journey or failure | Required | Start → action | Expected | Observed | Evidence | Status |
| --- | --- | --- | --- | --- | --- | --- | --- |
| J1 | Published 0.31.2 failure | yes | Retained extract → `crispasr.exe --no-prints --dry-run-resolve --model parakeet-ultra-q8_0.gguf` on i7-12700H | Failure reproduced with the reported message | Exit 1; `this build was compiled for AVX512F/AVX2/FMA/F16C/AVX, but this CPU lacks: AVX512F` | `%TEMP%\utterlane-v0.31.2-extract\...\crispasr\crispasr.exe` | pass |
| J2 | Tier selection at startup | yes | `utterlane-desktop engine` from a tiered package | Most capable executable engine is chosen | `Engine CPU tier: AVX2`; `crispasr\avx2\crispasr.exe`; sets `AVX, AVX2, FMA, F16C, BMI2` | local package `Utterlane-Desktop-0.31.2-tiers-windows-x64` | pass |
| J3 | Real dictation through the app path | yes | `utterlane-desktop import jfk-inaugural-1961-ask-what.wav` with the packaged engine and Parakeet Ultra Q8_0 | Correct text, exit 0 | `Ask what you can do for your country.` exit 0 in 1.9 s | same package, data dir `%TEMP%\utterlane-tier-data-20261210-060942` | pass |
| J4 | Baseline compatibility | yes | `crispasr.exe` in `crispasr/` on the AVX-512-less host | Starts and resolves the model | Exit 0 | local tier probe | pass |
| J5 | AVX2 compatibility | yes | `crispasr/avx2/crispasr.exe` on the same host | Starts and resolves the model | Exit 0 | local tier probe | pass |
| J6 | AVX-512 build is genuinely AVX-512 | yes | `crispasr/avx512/crispasr.exe` on the same host | Refuses with the AVX512F message instead of crashing | Exit 1, `this CPU lacks: AVX512F` | local tier probe | pass |
| J7 | Downward probe fallback | no | Harness whose `avx2/` holds the refusing AVX-512 engine, root holds the AVX2 engine | Recognition still succeeds through the lower tier | `Ask what you can do for your country.` exit 0 | harness `%TEMP%\utterlane-fallback-harness-20261210` | pass |
| J8 | Accurate failure text | yes | `transcription_failure_notice` unit tests and the app/headless suite | No "choose a model or retry" for an instruction-set refusal | Message names required/missing sets and keeps "Source retained" | `crates/app/src/service.rs` tests | pass |
| J9 | Package integrity with tiers | yes | `package_windows.py --verify-only` on the assembled folder | Every file hashed, no extras, distinct tier modules | 57 files, 1000.8 MiB, exit 0 | local package | pass |
| J10 | Release workflow builds and ships the tiers | yes | `desktop-release.yml` dispatch on this branch | Three engines staged, probed, packaged and verified; ZIP artifact | Success in 1h4m21s; 57 manifest entries; ZIP 858,259,820 bytes; folder and ZIP-extract verify; baseline and avx2 execute on the runner, avx512 reported as not executable there | [run 48485649503](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48485649503) on `86ca55e` | pass |
| J11 | Desktop CI | yes | `desktop-ci.yml` on the pull request | All suites green | `Windows build and test` success in 11m34s | [run 48485649189](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48485649189) on `86ca55e`; earlier `9ebb5fb` run 48477964936 also green | pass |
| J12 | AVX-512 execution | no | A CPU with AVX512F | AVX-512 engine decodes | Not executable on this host or the CI runner; only the build switch and the engine's own self-report exist | none | not run (limit) |
| J13 | App path from the workflow package | yes | `utterlane-desktop engine` and `import` inside the extracted workflow ZIP | AVX2 engine selected; correct text; exit 0 | `Engine CPU tier: AVX2`; `crispasr\avx2\crispasr.exe`; `Ask what you can do for your country.` exit 0 in 1.6 s | `%TEMP%\utterlane-ci-48485649503-20261210-081845` | pass |

## Run history

- First dispatch (`48477988065`, head `9ebb5fb`): all tests passed; the three engines built and
  staged; the tier probe step executed the baseline and AVX-2 engines and reported the AVX-512 tier
  as not executable on that runner, then the step still failed because PowerShell ended the session
  with the handled probe's non-zero status. No package was produced, nothing was published. Fixed in
  `86ca55e` (clear the probe status, state the step's own result) and replayed locally.
- **That runner has no AVX-512** either (`this CPU lacks: AVX512F`), which is why the AVX-512 tier
  cannot be executed in CI. The workflow reports the limitation and verifies the compile switch
  instead of failing.
- Second dispatch (`48485649503`, head `86ca55e`): success in 1h4m21s; build job green, publish job
  skipped because the ref is a branch. Package `Utterlane-Desktop-0.31.2-windows-x64`, 57 manifest
  entries, 858,259,820 ZIP bytes, SHA-256 `181b0b6cb43b9942b3c49bc592b22435a02051b7aef2d6c6c3b1005f0bc002dc`.
  The ZIP was downloaded to this host, its SHA-256 matched, and both the folder and the extracted
  copy passed `--verify-only` (57 files, 1000.2 MiB).

## Root cause (verified, not assumed)

- `ggml/CMakeLists.txt` defaults `GGML_NATIVE` to `ON` unless cross-compiling or `SOURCE_DATE_EPOCH`
  is set.
- With MSVC, `ggml/src/ggml-cpu/CMakeLists.txt` includes `FindSIMD.cmake` when `GGML_NATIVE` is on.
  That file compiles and runs probes **on the build host** and then forces `GGML_AVX`,
  `GGML_AVX2`/FMA and `GGML_AVX512`.
- The 0.31.2 release command passed no instruction-set option, so the runner's AVX-512 became the
  package floor: one `ggml-cpu.dll` compiled with `/arch:AVX512`.
- CrispASR's own guard (`src/crispasr_cpu_isa.cpp`, called from `examples/cli/cli.cpp`) exits 1 with
  the message the user reported. That is why the failure appeared at the model probe rather than as
  an illegal instruction later.
- Evidence for the switch itself: on this host the same command generated
  `EnableEnhancedInstructionSet=AdvancedVectorExtensions2` in `ggml-cpu.vcxproj`; the shipped
  AVX-512 package's guard names `AVX512F`, which is what `FindSIMD` sets on an AVX-512 build host.
  The `CMakeCache.txt` is *not* evidence here: under `GGML_NATIVE=ON` the switches are ordinary
  variables, so the cache reads `OFF` while `/arch:AVX512` is compiled.

Before / after flags:

| | Configure | `ggml-cpu` compiler switch |
| --- | --- | --- |
| 0.31.2 (before) | `cmake -S <crispasr> -B <build> -A x64 -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=ON -DCRISPASR_BUILD_TESTS=OFF -DCRISPASR_BUILD_SERVER=OFF` | host-dependent; `/arch:AVX512` on the release runner |
| baseline (after) | `cmake -C native/tiers/baseline.cmake ...` | default x64 (SSE2) |
| avx2 (after) | `cmake -C native/tiers/avx2.cmake ...` | `/arch:AVX2` + BMI2 |
| avx512 (after) | `cmake -C native/tiers/avx512.cmake ...` | `/arch:AVX512` + the AVX2 set |

## What works and what remains uncertain

Works, verified: tier selection, the three tier binaries on an AVX-512-less host, the workflow package
on that host (AVX2 selected, real recording transcribed, exit 0), the downward fallback, the accurate
failure text, the packager's tier checks, and the Rust unit and controller suites. The release
workflow builds, probes, packages and verifies all three tiers, and Desktop CI is green.

Uncertain or unverified: AVX-512 execution (neither this host nor the CI runner has AVX512F); a CPU
below the generic x86-64 floor (no shipped engine can run, now reported accurately).

## Known defects

None identified in the changed paths beyond the limits above.

## Untested paths

- AVX-512 engine inference on capable hardware. Neither the reported host nor the CI runner reports
  AVX512F, so only the AVX-512 build's own self-check (`this build was compiled for
  AVX512F/AVX2/FMA/F16C/BMI2/AVX`) and the generated `/arch:AVX512` switch are evidence today.
  Return trigger: a Windows machine with AVX512F. Cost: one packaged import.
- A package copied without one tier directory: the selector skips it and falls back, which unit
  tests cover with synthetic trees; no signed package has demonstrated it.

## Residual risks and trade-offs

- Package growth: each tier is a full engine closure (approximately 80 MiB uncompressed extra) beside
  about 780 MiB of models. The tiers are not shared because Windows resolves `ggml-cpu.dll` beside
  the loading executable.
- Measurement scripts: `measure_meeting.py` now needs `--engine-tier avx2|avx512` to describe an
  optimized engine; the default deliberately names and hashes the generic baseline.
  `measure_speaker_worker.py` and `measure_speaker_witness.py` still default to the root paths and
  accept `UTTERLANE_SPEAKER_WORKER` / `UTTERLANE_TEST_CRISPASR` overrides.
- No deliberate Desktop–Mobile difference was introduced: both platforms adapt to the device CPU;
  only the packaging mechanism differs (Desktop ships parallel engine directories, Mobile builds
  per ABI inside its APK). `deliberate-differences.md` is therefore unchanged.
- The runtime fallback covers a capability-check disagreement, not a corrupt engine or model; those
  still fail with their own error.

## Artifacts and receipts

- PR: https://github.com/Utterlane/Utterlane-Desktop/pull/6
- Local engine build receipt: `%LOCALAPPDATA%\UtterlaneDesktop\build-scratch\engine-tiers\RECEIPT.md`
  (three Release builds, 328.5/337.6/343.2 s, distinct `ggml-cpu.dll` hashes, volume admission).
- Local tiered package (before CI): `%TEMP%\utterlane-tier-release-20261210-060942` (57 files, ZIP
  SHA-256 `09ca2f041f0195691504efc57250e3534d86e429bb4902638b5eaa706acceeab`). Evidence, not scratch.
- Workflow package: [run 48485649503](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48485649503)
  (head `86ca55e`), artifact `Utterlane-Desktop-0.31.2-windows-x64`, 57 manifest entries, ZIP
  858,259,820 bytes, SHA-256 `181b0b6cb43b9942b3c49bc592b22435a02051b7aef2d6c6c3b1005f0bc002dc`;
  downloaded and re-verified on this host at `%TEMP%\utterlane-ci-48485649503-20261210-081845`.
- `ggml-cpu.dll` per tier in the workflow package (three distinct builds, matching the CI log):
  `crispasr/` 884,736 bytes `564c547b07ca171d5b8018a3965e2d7e418d91aeddc3e2b51f03f781012a0e1a`;
  `crispasr/avx2/` 1,182,208 bytes `c953ffefb5507ddb8288ebf99ef40ca94c5a5cc7e35498d65be383b750155e07`;
  `crispasr/avx512/` 1,313,280 bytes `f085ee7a54ca5edd2ca4ef161b6e521aed0243c8f8e75fbf11bb7b5e7fdea764`.
- Retained published 0.31.2 package: `%TEMP%\utterlane-v0.31.2-extract` (not modified).
- Desktop CI: [run 48485649189](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48485649189), success,
  `Windows build and test` 11m34s, head `86ca55e`; the earlier `9ebb5fb` run
  [48477964936](https://github.com/Utterlane/Utterlane-Desktop/actions/runs/48477964936) was also green.

## Next step

The workflow package and both CI runs are verified; the branch merges with the project's `--no-ff`
merge once the documentation-only head passes Desktop CI. AVX-512 execution still needs a machine with
AVX512F; that is the only remaining gap in this scope.
