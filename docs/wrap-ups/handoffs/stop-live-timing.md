# Handoff: verified quiet live joins at Stop

## Verdict and scope

Feature complete for the authorized source integration on `main`. The classic two-parent merge is `41bcb999bd0f65d1fd5405f7b11466ed196b2fd2` (parents `148999ed655ff2a7bde58b5e4756d060de57ceb0` plus `484b5cf48121b8994a89989d77a1bbaf4eb5f4d6`; tree `a47d74bce0cdcaaadb1a96e8e495c60b97112fca`, matching the reviewed branch tip). The test-only fixture accounting correction is `fed045405dd8d03508b108cb55cf4e47596b9998`, the separate 0.51.1 version commit is `a8a34bbb9c9fce827b683e1f87e48d2c53af05c9`, and this handoff is a documentation-only commit following them. No tag, release, package, engine pin change, or publication beyond the separately authorized normal `main` push is part of this integration.

The feature closes a real-model Stop latency failure: on a live seam whose original source PCM is quiet across the full +/-250 ms guard and whose adjacent hypotheses place no word start inside that guard, live recognition now uses the existing boundary fallback and commits both windows instead of raising a shared-word conflict, skipping the right window and falling back to full-source replay. Non-quiet seams and seams with a word start inside the guard keep the strict shared-word join and fail-closed behavior; local receipt validation and independent safe-seam reuse are unchanged. The ignored benchmark test also gains observability controls for join mode, stereo input, synthetic transcript export, and join/finalizer diagnostics.

## Integration SHAs and release bookkeeping

| Item | Value |
| --- | --- |
| Release boundary and starting version | `148999ed655ff2a7bde58b5e4756d060de57ceb0` at `utterlane-desktop` `0.51.0` (version commit `aa0a01c1aff94d9c61fe02af28b6d47b5c9b3667`; last published tag remains `v0.50.0`) |
| Classic merge | `41bcb999bd0f65d1fd5405f7b11466ed196b2fd2` (`148999ed655ff2a7bde58b5e4756d060de57ceb0` + `484b5cf48121b8994a89989d77a1bbaf4eb5f4d6`), tree `a47d74bce0cdcaaadb1a96e8e495c60b97112fca` |
| Test-only harness commit | `dc3fe7868d4286074658970a15d9fc51b08b7a3e` (`crates/desktop/tests/live.rs` only) |
| Product fix commit | `484b5cf48121b8994a89989d77a1bbaf4eb5f4d6` (`crates/desktop/src/live/owned_live.rs`, `owned_seam.rs`; compatible patch) |
| Test fixture accounting fix | `fed045405dd8d03508b108cb55cf4e47596b9998` (`test(live): account for monitor frames in quiet-boundary fixture`) |
| Version bump commit | `a8a34bbb9c9fce827b683e1f87e48d2c53af05c9` (`chore(release): bump Utterlane Desktop to 0.51.1`) |
| Handoff documentation commit | This commit (docs-only, no version bump); its SHA is recorded in the final delivery report and integration evidence |
| SemVer plan | `.utl-build/integrate-stop-live/evidence/semver-plan.json`, SHA-256 `35844A58DC7C501B26AF3081AA3E3068905CE027A6A743EF124CF5F39A70F814`; `semver_bump.py verify --expected 0.51.1` passed |

Chronological per-commit SemVer on `148999e..fed0454`: `dc3fe78` tests-only = none; `484b5cf` compatible fix/performance = patch (`0.51.0 -> 0.51.1`); merge `41bcb99` mechanical = none; `fed0454` tests-only inside `#[cfg(test)] mod tests` = none, with reviewed calculator override `fed0454=none` because the calculator initially keyed on the `src/` path even though the diff changes no production code (it updates the direct test fixture's monitor accounting and asserts zero pending frames). No major increment was present or approved. Final version is `0.51.1`. The bump commit changes only `crates/desktop/Cargo.toml` and the `utterlane-desktop` entries in `crates/desktop/Cargo.lock`, `crates/iced-app/Cargo.lock` and `crates/app/headless/Cargo.lock`, regenerated with offline `cargo metadata`; `update` and `updater` remain at `0.1.0`, and `native/release-update.json` keeps its `engine_min_app_version` floor at `0.51.0`. Existing fixture and historical `0.51.0` literals were not rewritten.

## Benchmark validation and evidence

The standard benchmark report at `.utl-build/stop-speed/evidence/benchmark-report-2026-12-23.md` (SHA-256 `2B707703D932DAC716BE11135E833DCF8A470FE0421194CA8A8317B0A6D0B3E4`) was explicitly validated by the user on 2026-12-23 with the answer **"Valider et fusionner (Recommended)"**. The machine-readable summary is `.utl-build/stop-speed/evidence/benchmark-summary.json` (SHA-256 `DAD6988F4EF2FB28A3CDD401024CF117684DD3BA61B47DA1F073B2E12B6F8D70`); the report's captured "Pending" row predates that answer and the accepted decision is recorded in the merge commit and this handoff.

On the affected Windows x64 AVX2 boundary paths, the report measured process-tree CPU median `40.75 s -> 16.52 s` (-59.5%) for the 68.4 s paused TTS fixture and `41.19 s -> 15.91 s` (-61.4%) for the 60.2 s continuous fixture; Stop-to-final wall median fell `16,740 ms -> 1,690 ms` and `22,180 ms -> 1,960 ms`; normalized transcription errors stayed zero (0 substitutions/deletions/insertions, 0.0% WER on 149 tokens) with no adjacent repeats; full replay fell from 3/3 to 0/3 on both fixtures; median peak RSS fell about 10-11%. Mobile-style opt-in rows stayed on their unchanged path and retained the known pre-existing duplicate-word trade-off. These are synthetic English TTS plus repeated public JFK results on one Windows AVX2 host; the report itself records the limits below.

## Deterministic verification

All commands below ran on exact `main` content with locked, offline Cargo in isolated `CARGO_TARGET_DIR=C:\git\Utterlane-Desktop\.utl-build\integrate-stop-live\scratch\target` and `TEMP/TMP` under `.utl-build\integrate-stop-live\tmp`, using Rust/Cargo `1.100.1`. Logs are retained under `.utl-build\integrate-stop-live\evidence`.

| Check | Exact result | Evidence |
| --- | --- | --- |
| Pre-fix debug Desktop lib (blocked first attempt) | Exit 101: 230 passed, 2 failed, 9 ignored; both failures were the new conflict tests panicking at `live.rs:206` in `LiveMonitor::snapshot` (`attempt to subtract with overflow`) because the direct fixture skipped monitor frame accounting | `.utl-build/integrate-stop-live/evidence/test-desktop-lib-before-fixture-fix-debug-fail.log` (SHA-256 `0CE320A36C5317E42CFA0A8A66965F5E5F19B84771E1FC49823BCBB63077D8B2`) |
| Debug Desktop lib after `fed0454` | Exit 0: **232 passed, 0 failed, 9 ignored** (61.25 s) | `.utl-build/integrate-stop-live/evidence/test-desktop-lib-debug.log` (SHA-256 `0E816F95D7AF6565F0CA2123D775076DD8F040F43795FCC0860AA49EC6786858`) |
| Debug focused `live::` | Exit 0: **81 passed, 0 failed**, 160 filtered out (21.76 s) | `.utl-build/integrate-stop-live/evidence/test-desktop-live-focused-debug.log` (SHA-256 `A2074803F92F74CED5B189DAA3AD770EEF0B6514E41A93B6BD6BC43E8C3A088E`) |
| Debug `final_decode_job` | Exit 0: **2 passed, 0 failed** | `.utl-build/integrate-stop-live/evidence/test-final-decode-job-debug.log` (SHA-256 `9C159DDD8440A18C959C0A508BFAA76DB62DD6C57B91A503C058D61C24E0E00C`) |
| Debug non-ignored `live` integration | Exit 0: **1 passed, 0 failed, 6 ignored** | `.utl-build/integrate-stop-live/evidence/test-live-integration-debug.log` (SHA-256 `3ACAD6D2824CCB03517E56910FB700BDC357B79E6D640E3EB55EC702087153DD`) |
| Release focused `live::` | Exit 0: **81 passed, 0 failed**, 160 filtered out (16.78 s) | `.utl-build/integrate-stop-live/evidence/test-desktop-live-focused-release.log` (SHA-256 `0D1ECF5FD090495DC6584175BE094019B33F68EDF8ADD9F914E903A89013FC39`) |
| Locked `cargo check` after version commit | Exit 0 for `cargo check --locked --offline -j 2 --manifest-path crates/desktop/Cargo.toml` | `.utl-build/integrate-stop-live/evidence/check-desktop-locked.log` |
| Locked metadata after version commit | Exit 0 for desktop, iced-app, app/headless, update and updater; resolved `utterlane-desktop` `0.51.1` in all three consuming manifests and `update`/`utterlane-updater` `0.1.0` | `.utl-build/integrate-stop-live/evidence/metadata-*.json` and `version-verification.txt` |
| Diff and cleanliness | `git diff --check` passed; version commit changed exactly four version lines; exact-target worktree was clean before removal | Integration evidence and Git history |

Commands: debug `cargo test --locked --offline -j 2 --manifest-path crates/desktop/Cargo.toml --lib -- --test-threads=1`, `--lib live::`, `--test final_decode_job`, `--test live`; release `cargo test --release --locked --offline -j 2 --manifest-path crates/desktop/Cargo.toml --lib live:: -- --test-threads=1`; post-commit `cargo check --locked --offline -j 2 --manifest-path crates/desktop/Cargo.toml` and `cargo metadata --locked --offline --format-version 1 --filter-platform x86_64-pc-windows-msvc` for the five manifests.

## Journey and failure matrix

| ID | Scope | Start to action | Expected outcome | Observed | Status and limits |
| --- | --- | --- | --- | --- | --- |
| Q1 | Feature | Real timed recording reaches a quiet pause whose original PCM has +/-250 ms quiet and neither hypothesis places a word start inside the guard | Both windows commit via existing boundary fallback; no skipped frames, conflict or full replay | `quiet_boundary_without_a_shared_word...` and `hard_cut_inside_a_short_quiet_run...` pass in debug and release; benchmark shows 0/3 replay and 1.6-2.0 s Stop-to-final | Pass on Windows AVX2 synthetic/public fixtures and deterministic unit tests |
| Q2 | Fallback | Word start lies inside the guard, seam is non-quiet, or shared-word join is otherwise required | Strict shared-word conflict remains and both windows are not silently merged | `quiet_boundary_with_a_word_start_inside_the_guard...`, `non_quiet_boundary_with_clear_word_starts...`, endpoint/offset tests pass; benchmark JFK rejects all six non-quiet seams | Pass, fail-closed behavior unchanged |
| Q3 | Observability | Real-model benchmark selects Mobile-style join, stereo input or synthetic transcript export | Test-only controls print monitor/join and speech-pass diagnostics without production changes | Harness commit `dc3fe78`; release benchmark evidence logs retained | Pass at test-only scope; Mobile full replay was not reproduced |
| Q4 | Release | Apply 0.51.1 to every coupled version source and build locked/offline | Manifest and all consuming lockfiles agree; locked tests/check and metadata pass | `a8a34bb`; 232 lib + 81 focused + 2 finalizer + 1 live-debug tests pass; 81 release focused pass; locked check/metadata exit 0 | Pass on Windows debug/release test and metadata scope |
| Q5 | Compatibility | Existing non-timed, Mobile-style, speaker-labeling, UI and engine pins remain untouched | No production surface outside the live quiet-seam path changes; no pin or model weight changes | Diff limited to three live files plus tests/docs/version metadata; no `.gguf` or pin change | Pass by diff inspection; native Linux/macOS runtime not executed |

## Known limits and deferred paths

- Benchmark accuracy and speed evidence is limited to Windows x64 AVX2, one synthetic English TTS corpus (pauses and continuous), and a repeated public JFK phrase; broader human/noisy/multilingual audio, baseline/AVX-512 CPU tiers, other hardware, power/thermal state, and hardware CPU-cycle/retired-instruction counters were not measured.
- Speaker labeling was not exercised by the benchmark or these deterministic tests; no speaker-attribution, SER/DER, unknown/unlabeled, overlap, or boundary-offset claims are made. The product speaker path remains the existing single verified timed pass.
- Mobile-style full replay reported by the user was not reproduced. Mobile-style rows remain on their unchanged path and show the known pre-existing duplicate-word trade-off on JFK.
- A residual start-timestamp disagreement larger than the 300 ms jitter allowance outside the +/-250 ms guard could still duplicate or drop a boundary word; non-quiet seams and seams with a word start inside the guard remain strict and fail closed, and independent receipt reuse still requires its wider +/-500 ms word/end proof.
- Linux and macOS builds, native HUDs, and manual native GUI journeys were not run on this Windows host; release packaging, signing, tag creation and publication were not performed.
- The benchmark report file retains its pre-validation "Pending" row as captured evidence; the accepted validation decision is recorded in merge `41bcb99` and this handoff.

## Post-merge cleanup status

The merged source worktree `C:\git\Utterlane-Desktop\.worktrees\fix-stop-live-timing` was verified clean (tracked, untracked and ignored state) and its branch `fix/stop-live-timing` is merged into `main`. The exact-target removal is to run with `git worktree remove` only after the normal push and `origin/main` readback are verified; the local branch `fix/stop-live-timing` is retained, and removal must never use `--force`. Integration scratch and evidence remain at `C:\git\Utterlane-Desktop\.utl-build\integrate-stop-live`; benchmark evidence remains at `C:\git\Utterlane-Desktop\.utl-build\stop-speed\evidence`. Other worktrees and owned roots (including `.worktrees\docs-stop-live-timing`, the `docs/stop-live-timing-optimization` branch, `.worktrees\fix-engine-version-probe`, `.utl-build\engine-probe`, and the running user process/workspace) were left untouched. The post-merge cleanup review is report-only beyond that exact worktree removal; no other deletions or cache cleanup were performed.

## Proposed COMMON_PITFALLS entry (report-only, not applied)

**Debug-profile test fixtures must mirror monitor frame accounting.** A direct fixture that calls a production recognition routine without the owning wrapper must set captured frames and update committed frames/segments wherever it commits or skips synthetic windows; otherwise `LiveMonitor::snapshot` can subtract committed plus skipped frames from zero and panic on overflow in debug, while a release build wraps the subtraction silently and hides the gap. Verify by running the fixture/suite in debug as well as release and asserting `pending_frames == 0` after direct fixture execution. The existing `COMMON_PITFALLS.md` was not edited by this integration.

## Related records

- [Live transcription performance](../../live-transcription-performance.md), [Stop reuse and local seam repair handoff](stop-reuse-repair.md), [benchmark template](../../qa/benchmark-template.md).
- [Quiet-boundary fixture and live path](../../../crates/desktop/src/live/owned_live.rs), [seam ownership helpers](../../../crates/desktop/src/live/owned_seam.rs), [ignored real-model harness](../../../crates/desktop/tests/live.rs).
- Benchmark evidence: `.utl-build/stop-speed/evidence/benchmark-report-2026-12-23.md`, `benchmark-summary.json`, and candidate/baseline logs in that directory. Integration evidence: `.utl-build/integrate-stop-live/evidence/`.

Attribution: OpenCode / DeepSeek V4.1 Flash 1214 / opencode-go/deepseek-v4.1-flash
