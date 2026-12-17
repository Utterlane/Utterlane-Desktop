# Common pitfalls

Keep this list focused on verified, recurring mistakes. For each entry, record what users see, the mechanism, what to avoid, and how to verify the affected workflow.

## Iced Tiny-Skia: repeated painting on GUI updates

**Symptoms.** On Windows, Utterlane Desktop 0.12.1 showed stepwise waveform motion and slow visible updates when scrolling Home and text fields. Large windows and high display scaling increase the number of pixels the software renderer must paint. Similar software-renderer slowdowns were reported in [Iced #2603](https://github.com/iced-rs/iced/issues/2603) and [Iced #3556](https://github.com/iced-rs/iced/issues/3556); the latter report was on Linux.

**Cause measured in Utterlane.** Tiny-Skia traverses and clips its layer stack for each separate redraw region. On Home it was also painting an opaque window-size background over the identical themed compositor clear. Fragmented redraws and the duplicate background added CPU raster work on the UI thread. The private-desktop probe measured drawing time; it did not reproduce the full reported ⅓–½ second wheel-to-display delay or measure live waveform cadence.

**Prevent recurrence.**

- Set the uniform workspace background through the window theme, as in [`workspace::theme`](crates/iced-app/src/workspace/style.rs). In the [workspace layout](crates/iced-app/src/workspace/chrome.rs), leave that background unpainted. Keep intentional cards, artwork, and overlays; check their redraw cost before introducing another window-size layer.
- Preserve the [Tiny-Skia compositor patch](crates/iced-app/vendor/iced_tiny_skia/src/window/compositor.rs) through Iced updates until an upstream or replacement renderer passes the same checks. The patch keeps normal region grouping and uses one bounding rectangle when more than four groups remain. A bounding rectangle can cover unchanged pixels, so measure before applying this policy to another renderer or changing the cutoff.
- Keep waveform sampling and animation scheduling independent of rendering. When scrolling and animation both stutter, measure layout, rasterization, presentation, and visible frame pacing before changing timers.

**Verify GUI changes.** Compare optimized builds on the same display and scaling, in both themes and with a large window. Exercise Home scrolling and a scrollable text field. Where the Iced HUD is available, also exercise its live waveform using approved audio; the macOS AppKit HUD uses a separate renderer. Check for stale pixels or color changes after scrolling, resizing, and changing themes. Measure median and 95th-percentile frame times and check real input on the normal desktop; a private-desktop probe only verifies the rendering portion.

**Reference result.** At a 2274 × 1079 physical-pixel client size, the Windows probe moved Home through 30 controlled offsets per theme and build configuration. Median / p95 raster time changed from **34.2 / 52.3 ms to 22.7 / 35.4 ms** in light mode and **42.7 / 66.9 ms to 23.0 / 35.6 ms** in dark mode. Sampled screenshots were pixel-identical and the maintainer confirmed the test build felt responsive on the normal Windows desktop.

## Fixed-height Iced text editors can jitter when scrolling

The original Home fix gave wheel input to one clipped viewport. History still used a fixed-height editor whose own wheel handler sent internal scroll actions and invalidated text layout. Diagnostic logs used the raw editor too. Use the [shared multiline module](crates/iced-app/src/workspace/multiline.rs) for selectable multiline text. Only the viewport should scroll; the wrapped editor takes its full content height, and keyboard focus reveals the viewport rather than the whole document. Keep Home's follow-live and resize behavior outside the shared editor.

To check a new field, use enough wrapped text to overflow. Verify that one wheel event changes only the viewport offset, that the scrollbar and wheel agree, and that Tab and Select All/Copy work without losing the reading position. Check both themes and narrow widths, and append text to Home while scrolled away from the latest caption. This is separate from measuring Tiny-Skia redraw cost.

## Iced can deliver a complete gesture before rebuilding its view

A HUD press and release (or touch cancellation) can be processed in one native event batch. A widget that waits for the application’s next view before recognizing the release can mistake a tap for a hold. Track the gesture owner and the last mouse position in the widget tree, in event order, even while the dot morphs into a panel. Test a complete batch against one tree and include an outside release followed by re-entry. A Windows non-input QA desktop can exercise resizing and keyboard routing but cannot sustain native hover or pointer capture.

In the Windows smoke driver, Tab can move away from a control that regained focus after a dialog closed. The old ring disappearing can satisfy a pixel-difference test even though focus is now elsewhere. Keep a snapshot of the verified focused control before opening the dialog and compare its region after dismissal. Activate it without Tab only after its original focus ring is visible again.

## A completion sound can swallow the next start beep

The [cue player](crates/audio-input/src/cue.rs) allows only one output stream at a time. When a previous take's ready cue owns it, keep the new start request briefly rather than dropping it or opening a second stream. Request the start cue after the first successful audio write, preserve its original deadline across attempts, and clear a pending request on Stop. Never make microphone capture wait for playback. The cue unit tests exercise the busy slot and deadline without sounding an actual device; also listen to consecutive real takes before qualifying a package.

A ready cue can also arrive while a start cue owns the output. Retry the ready cue briefly after that slot is released. Budget opening a cold endpoint separately from waiting behind another cue, and do not treat successful stream setup as evidence of audible playback.

## The HUD looks nearly caught up, but Stop decodes from the beginning

The HUD may display replaceable drafts. Only ordered segments committed in the sealed journal qualify as completed recognition. Measure live decoder time per input frame and use it immediately at Stop. When reuse fails, reset the completed share and estimate the full pass using that same live measurement until final progress refines it. Reuse a verified contiguous prefix only through a quiet join and reprocess the original suffix beyond it. Keep journal-release scans off the path to final recognition. A native text callback can arrive only when a whole decode finishes; verify that real words arrive before completion on safely sectioned recordings, and keep the continuous-context pass for audio without safe joins. Pending live/final work prevents the Windows resident decoder’s idle unload; cancellation of a stalled request can still tear down the worker. Check frames passed to the decoder and the words around Stop and around each join, not just the caption or progress bar.

A model can keep up and even commit nearly the whole take while no committed prefix qualifies for reuse. The five-minute [live inference trial](docs/superpowers/specs/2026-12-01-live-inference-trial-design.md) reproduced this with Utterlane Mobile’s public JFK fixture and the same Ultra Q8_0 artifact. Record both **committed** and **reusable** duration and whether final recognition reset to frame zero before attributing the delay to draft captions, the renderer, CPU threads, or speaker labeling. A shorter-pause trial must prove the selected boundary against the original sealed PCM and preserve the full-context fallback for speech without qualified joins.

Contiguous frame ranges do not prove that overlapping decodes retained each boundary word once. In the [timestamp ownership trial](docs/superpowers/specs/2026-12-01-mobile-live-pipeline-port-design.md#windows-preview-evidence), independently applying the same timestamp threshold to neighboring windows inserted five duplicate words in a 50-second fixture. Use native complete words and one shared join between neighboring hypotheses; when the match is untrustworthy, use the saved-audio fallback. Verify the ordered transcript against known speech on both sides of hard cuts, including repeated words. A no-replay assertion by itself misses this regression.

A worker can negotiate timed requests even when the loaded model returns a placeholder start for every word. An overlap then looks empty and can silently discard text. Reject collapsed multi-word timing at the worker and the receiving parser, while permitting bounded ties among otherwise distinct positions. If timing is unavailable before the first checkpoint, keep live captions through the untimed scheduler; after a checkpoint, use the saved source at Stop. Exercise both cases and keep the exact final word order and PCM in the benchmark oracle.

An earlier first cut helps only if there is enough input to emit it during capture. At EOF before its lookahead completes, a cut made solely to show text sooner can decode the full buffer and then decode its suffix again. Keep the ordinary quiet and size cuts, and check both the request count and the last words for a take ending inside the first cut’s lookahead.

## Live captions can precede the accepted word clock

A useful draft is not yet a checkpoint: the timed Meeting scheduler keeps the first hypothesis replaceable until the next decode establishes a shared seam, or until input closes. The `accepted_clock_meeting_feasibility` test runs the real scheduler with instant, deterministic timed words. In a short take the draft arrived at 6 s, Stop was at 8.5 s, and the first checkpoint candidate arrived only at the 9 s input close. A quiet-cut control handed off its first segment at 7 s; sustained input needed 16 s at 16 kHz mono and about 14.93 s at 48 kHz stereo. These are input-clock observations before journal acknowledgment, not native ASR or label latency.

Do not treat a visible draft, a recognizer send, or a helper with usable probabilities as proof that an accepted-word label can appear during recording. Verify short, sustained and quiet-cut takes against distinct draft, Stop, input-close and checkpoint events. Report a missed live label even when finalization later produces complete text.

## A second speech decode can reject otherwise usable speaker labels

The legacy speaker job identified voices but rejected the labels when its speech decode differed from the retained transcript. Even equal text cannot prove that two decodes chose the same word times, especially in repeated speech. Use the word clock from the decode that actually published the transcript, including on finalized WAV replay. Check the original PCM and label receipt, and run both a timed live recording and a disputed-join replay with the legacy path unavailable. An unsupported timing protocol or incomplete timing must still return plain text.

Import timing is optional, even when it exists. Keep it in a separate retention-managed asset so a timing-write failure or truncated timing cannot make the plain transcript unreadable. Bind labels to the verified decoding clock and reject a collapsed multi-word clock. Test by corrupting only timing, reopening the result, and checking that the words are readable but labels are withheld; deleting the transcript must remove both assets. Keep resumable words from one recognition route: when an unavailable resident worker forces CLI fallback, restart from the verified original rather than appending to that worker's old prefix.

## Copy succeeds but shortcut paste never arrives

The old Win32 path accepted only native `Edit` controls and rejected browser and RichEdit fields before delivery. The approved behavior on every desktop platform is to copy the transcript and send the usual paste shortcut to whatever has focus at delivery time. Do not query, compare, or restore a destination. A prior Windows dictation implementation demonstrates clipboard delivery with a batched `Ctrl+V`. Verify text in several real editors, including after switching focus. A successful input submission only confirms the shortcut was sent, and a failed clipboard write must never paste the previous clipboard contents.

Use the shared `platform_actions::paste_text` operation and route other programmatic copies through `platform_actions::copy_text`. Both use the same lock through clipboard write and input submission, so a second app-owned command cannot replace the first command’s text midway through submission. The receiving application reads the system clipboard on its own schedule; the lock cannot guarantee when it takes the value. Treat a successful clipboard write as clipboard delivery only, and never retry an uncertain input submission automatically.

## Bundling FFmpeg DLLs can turn a small release into gigabytes of source assets

The Windows 0.13.3 prerelease bundled four FFmpeg DLLs from a general-purpose upstream build. Its five FFmpeg build-input archives totaled 2.13 GB because the build cache included broad dependency snapshots and Git metadata. End users did not need those archives to run the app.

The maintainer approved shipping the pinned Windows codec worker and its four FFmpeg DLLs with the LGPL notice set. Keep the SDK archive and build cache out of the repository and the release; ship only the qualified runtime files. Record the versioned upstream download URL, archive size and hash, and each required library hash in a repo pin such as [the Windows x64 FFmpeg pin](native/audio-codec/ffmpeg-windows-x64.toml). Do not attach the SDK, its build cache, or a local codec test staging directory to a release. Never ship the worker without its four DLLs and the complete licence, notice, source-record and inventory set: a worker file that exists but cannot launch can bypass the WAV-only fallback. Document source-build setup for optional codec features.

Before publishing, inspect the actual release archive for the expected worker and four DLLs and for absent build caches, verify the pinned upstream download, library hashes and notice set, and exercise the default WAV path as well as one compressed import. For separately qualified local codec setups, run the [native protocol suite](native/audio-codec/README.md#build-and-exercise) with the matching libraries. Keep corresponding source available for the distributed binaries; a binary download link is not a replacement for their source.

The [source manifest generator](native/audio-codec/README.md#generate-the-ffmpeg-source-manifest) verifies the shipped DLLs and indexes the original snapshots. A matching cache name only proves the same download command was used: the upstream cache key hashes that command, and later build steps can resolve additional inputs. Before retiring a source attachment, verify the actual input revisions and give recipients a durable way to obtain them. The five 0.13.3 cache attachments were removed at the maintainer's direction; the manifest records the remaining coverage gap.

## A batched waveform snapshot can freeze the scroll for one frame

**Symptoms.** The live HUD waveform looked stepped or jittery even after the redraw rate was raised to the display refresh rate, especially while live transcription was running. After Stop the interface became responsive again. The frame painted immediately after a meter batch barely moved, and the next frame jumped.

**Cause measured in Utterlane.** Three separate mistakes stacked up:

- The service publishes four 25 ms RMS measurements about every 100 ms. Targeting the newest sample made the scroll catch up and stand still before the next batch; frequent HUD rebuilds never let it acquire a reserve. A 120 ms transition that restarted at every snapshot also produced a standstill frame at each observe.
- The 16.7 ms app-level pulse rebuilt every window about 60 times per second, including caption layout and the main workspace. That extra work was visible while live transcription competed for the machine and disappeared after Stop; it also beat against a 60 Hz panel.
- One display bar per measured sample changed the whole pattern in sample steps. `NextFrame` alone is not a cap: where the compositor does not throttle, it free-ran at several hundred frames per second.

**Prevent recurrence.** Advance the painted position from a wall-clock anchor at the meter’s 25 ms rate (40 samples per second), keep a six-sample reserve ahead of it, and re-anchor only after a backlog larger than the reserve. Never target the newest sample directly and never restart a transition at each batch. Sample the envelope at several display columns per measured sample and interpolate between adjacent levels. Schedule the next HUD-only frame from the widget on a fixed 16.7 ms grid; do not add an app-level animation timer, and do not rely on `NextFrame` as the only rate limit.

**Verify.** `batched_snapshots_keep_an_even_scroll` samples 60 frames across 100 ms batches and requires every step to stay within 0.01 of the 0.667-sample frame step. `the_lead_keeps_moving_when_the_next_batch_is_late` proves the reserve keeps the scroll alive without new data. The HUD pixel tests cover the interpolated envelope in both themes. For a live check, record with the HUD expanded and confirm that the bars move through a delayed batch and that CPU use does not spike while the rest of the interface stays responsive. This is separate from raster time and from the HUD window’s redraw period.

The maintainer's Windows A/B isolated another cause: the same preview stuttered with **Animation effects** off and scrolled smoothly with it on, because the old OS check bypassed interpolation entirely. During the half-second Stop tail, the service polls every 20 ms instead of its normal 100 ms timeout, so even a snapshot-only waveform can appear smoother while the microphone still records. Keep app-owned motion independent of OS effects. Check the live waveform before pressing Stop; the native HUD motion smoke test only verifies intermediate sizes during expansion and collapse.

## A shared Cargo target can return the previous worktree's tests

The [Windows W4 check](TODO.md#w4--linux-x11-hud-adapter) initially returned the pre-W4 tests from a shared target; scoped profile changes avoided that collision. Keep writable targets outside disposable checkouts and isolate each worktree and build configuration with the [batch wrapper](docs/build-scratch.md). For acceptance, match the checkout and receipt to the exact executable hash and the expected new tests; a successful Cargo exit alone does not establish that the candidate ran.

On Windows, the default scratch root can put intermediate MSVC link inputs past 260 characters, even when the file exists. Batch 4 reproduced `LNK1104` on existing paths of 265 and 283 characters. Retry with the wrapper's `--scratch` option and a short local root outside the checkout; keep admission, lane isolation, and `--locked --offline`. Verify the original invocation links and runs in the shorter lane.

## A native engine built on a CI runner only runs on that runner's CPU

**Symptoms.** On Windows, every transcription failed at the model probe with `CrispASR model probe failed (exit code: 1): error: this build was compiled for AVX512F/AVX2/FMA/F16C/AVX, but this CPU lacks: AVX512F ...` on an Intel i7-12700H, which has AVX2/FMA/F16C and no AVX-512. The 0.30.0 app-only ZIP worked; the 0.31.0-0.31.2 engine-bundled ZIPs did not. The application then added "choose a model or retry", advice that cannot fix a missing instruction set.

**Cause.** ggml bakes the *build host* instruction set into `ggml-cpu`. `GGML_NATIVE` defaults to `ON` (`ggml/CMakeLists.txt`), and with MSVC `ggml/src/ggml-cpu/CMakeLists.txt` includes `FindSIMD.cmake`, which compiles and runs small probes and then forces `/arch:AVX2` or `/arch:AVX512`. The release workflow passed no instruction-set option at all, so the `windows-latest` runner's AVX-512 became the floor of the shipped engine. CrispASR's own guard (`src/crispasr_cpu_isa.cpp`) refuses to start instead of dying with an illegal instruction later, which is why the failure appeared at the probe.

**Prevent recurrence.**
- Build every distributed engine with `-C native/tiers/<tier>.cmake` and ship a complete engine per tier (`crispasr/`, `crispasr/avx2/`, `crispasr/avx512/`). The definitions live only in [`native/crispasr-windows-tier.cmake`](native/crispasr-windows-tier.cmake); the speaker worker includes the same file so it cannot drift from its engine. That file also pins the CPU-only build options shared with Mobile/Desktop Unix: OpenMP off and package discovery disabled, `GGML_BACKEND_DL=OFF`, `GGML_CPU_KLEIDIAI=OFF`, `GGML_LLAMAFILE=ON`, accelerators off and `CRISPASR_MEL_BLAS=OFF`. Do not re-add `vcomp140.dll` or OpenMP redistributable staging to the workflow/packager; no tier expects that runtime, and the configure test plus workflow cache assertions keep the options pinned.
- Never select the tier with `-DUTTERLANE_CPU_TIER=<tier>` next to `-C`; CMake applies `-C` before `-D`, which leaves one tier's compiler switches in place under another tier's name. This was observed with CMake 4.4 and is why `native/tiers/avx2.cmake` exists.
- Do not trust `CMakeCache.txt` alone as proof of the compiler switch: with `GGML_NATIVE=ON` ggml overrides the same names as ordinary variables, so the cache reads `GGML_AVX512=OFF` while `/arch:AVX512` is compiled. Assert the switch in the generated `ggml-cpu.vcxproj`, and assert the three packaged `ggml-cpu.dll` files are three distinct builds.
- Keep the application's failure text accurate: an instruction-set refusal must not suggest changing the model or retrying. `local_asr::cpu_isa_refusal` recognises both the named-features and the dynamic-backend forms.

**Verify.** `utterlane-desktop engine` prints the detected instruction sets and the engine actually chosen. Run each tier's `crispasr.exe --no-prints --dry-run-resolve --model <speech.gguf>`: the generic and AVX2 tiers must exit 0 on any modern x64 host, and the AVX-512 tier must exit 1 with `this CPU lacks: AVX512F` on a host without AVX-512. Transcribe a known clip through the packaged path and compare the text. AVX-512 execution cannot be verified on a host without AVX-512: record that limit instead of claiming coverage.

## Inserting an Iced notice can invalidate the next widget's state

Iced 0.14's keyed column can hand a newly inserted notice the tree state of the following workspace body. This can panic during text layout or lose the user's focus. Give the notice a fixed slot with a zero-height placeholder when absent, and reset the document scroll explicitly on navigation. Verify by inserting a notice into a laid-out, focused Guide, reconciling the same widget tree and confirming that its heading is still focused.

## Antivirus can quarantine a locally built build script

**Symptom.** A build script or artifact named `build.exe`, or Cargo's `build-script-build.exe`, is flagged, quarantined, or becomes inaccessible; a build reports access denied, or a file that existed disappears.

**Cause.** Unsigned locally compiled build scripts and executables can trigger heuristic antivirus detection. Real-time scanning can lock, quarantine, or remove the file. This is an environment event, not proof of a product defect.

**Prevent recurrence.** Never execute or redistribute a flagged binary. Identify it by exact path and SHA-256. Rebuild from source in a fresh target directory. Do not disable the antivirus. If a trusted build output is quarantined, ask the maintainer to add a narrow exclusion or restore it, and record the decision. Check quarantine and file locks before deleting a target or treating a missing artifact as a source failure. Keep build targets outside source and use the [batch wrapper](docs/build-scratch.md).

**Verify.** Hash the artifact, confirm the same source build produces it, and confirm a fresh target build succeeds with the antivirus enabled.

## Repeated full iced-app app boots can abort a Windows CI test

**Symptoms.** On `windows-latest`, the full iced-app unit suite exited 1 with `STATUS_ACCESS_VIOLATION` (`0xc0000005`). The serial run exposed the crash point as `app::hud::tests::ordinary_and_login_launches_both_follow_the_saved_hud_preference`; the parallel run aborted before printing a test name. That test performed four `App::boot`/shutdown cycles in one function. It passed 10/10 alone on one run and 50/50 locally, then crashed once in its own process during a later per-test run. Five repeated full parallel runs with `--nocapture` and each top-level module with capture passed, while the combined captured suite failed. A Windows Error Reporting local-dump configuration did not produce a dump on the runner.

**Cause and limits.** The evidence points to process-global state left by an earlier `App::boot` runtime, not to an assertion in the named test. The exact underlying service, window-task or runtime state is not yet attributed. A single-process suite must not be treated as parallel-safe or serial-safe on `windows-latest` until that state is isolated.

**Prevent recurrence.** Keep one app boot per test case: the launch-preference test is split into four one-boot tests. Run each iced-app test case in its own process in the Windows workflow; all listed cases still run, including the existing ignored network test, and none is skipped. Do not add an `#[ignore]` or relax the other suites. Remove this isolation only after repeated `App::boot` calls in one process pass the full suite on `windows-latest`; verify with the single-process command and record the run. The four one-boot launch tests remain the first stress cases for that return condition.

## A label-worker setup wait is load-sensitive in app/headless

**Symptoms.** The full `app/headless` suite failed once in `service::shutdown_tests::quitting_reaps_the_native_label_child_even_when_its_caller_cannot_unwind` at `shutdown_tests.rs:341` with `Timeout` from a 3 s `recv_timeout`. The same test passed 20/20 alone with a 2.37 s maximum; the full suite passed serially (121 passed, 8 ignored) in 65 s.

**Cause and limits.** The suite runs 129 lib tests in parallel. The fixture speaker stream opens and pushes before signalling entry; under parallel CPU and process load, the 3 s setup bound is too tight. This is not a failure of the reaping assertion. The original `app/headless` omission was a separate settings-save access-denied flake that has not reproduced; per-test process isolation also closes settings and child handles between tests, but that specific flake is not root-caused.

**Prevent recurrence.** Run each `app/headless` lib test in its own process in the Windows workflows, keep the 15 s entry bound (the reaping assertion is unchanged), and run the `public_protocol` integration test once. Update `crates/app/headless/Cargo.lock` whenever the desktop package version changes; the 0.31.1 bump initially left it at 0.31.0, so `--locked` failed before any test. Return to a single-process suite only after repeated clean `windows-latest` runs; record the run.

## A one-shot top-most hint is not always on top

**Symptoms.** After Utterlane stays open for a long time, the floating controls go behind other applications even though the preference and window were never changed. Selecting Show HUD, on Home or in the tray, does not bring them back.

**Cause measured in Utterlane.** The platforms applied their top-most hint only while creating the HUD window. An already visible HUD took the Show HUD early return in `App::open_hud` and only restarted its linger; no platform call ran. On Windows a real HUD sampled with `WS_EX_TOPMOST` set stayed in that state after launch, and after an external `SetWindowPos(HWND_NOTOPMOST)` its style remained without `WS_EX_TOPMOST` for at least eight seconds while the app ran. The app's three-second HUD poll re-clamped the monitor work area but never re-asserted the band. The event that clears top-most varies with the shell, another top-most utility, a full-screen or display transition or resume; a permanent loss needs no such event once the app never repairs it. The same one-call pattern existed in the X11 `_NET_WM_STATE_ABOVE` setup, the AppKit panel level and the GNOME chrome actor, where an explicit show only refreshed content.

**Prevent recurrence.**

- Route every show and raise through the shared `hud_core::ensure_visible_on_top` operation, then through one platform adapter each: Windows `HWND_TOPMOST` plus `WS_EX_TOPMOST` verification, X11 `_NET_WM_STATE_ADD` for `_NET_WM_STATE_ABOVE` plus `_NET_RESTACK_WINDOW`, AppKit floating level plus `orderFrontRegardless` and all-space collection behavior, and the GNOME raise counter.
- Keep the platform audit on the existing three-second HUD poll. Read the band each time; write only after an actual loss. This catches resume, monitor hotplug and shell or compositor restarts without adding a timer or a tight loop.
- When a platform cannot re-assert, close and recreate once from the owner, preserving anchor, bar sizes, scale, expansion intent and the live take. Never create a second HUD or let display recovery touch capture.
- Recreate only from an explicit show. A periodic audit that keeps failing records a visible notice instead of looping through window recreation.

**Verify.** `hud-core` unit tests cover missing, hidden, visible, visible-but-not-top-most and recreation with preserved payload. The ignored Windows private-desktop test creates a real window, clears the band with `HWND_NOTOPMOST`, calls `ensure_hud_visible_on_top`, and asserts `WS_EX_TOPMOST` returns without activation. On a normal desktop, open the HUD, clear its top-most flag with a test harness, then select Show HUD from Home and from the tray and observe it above a normal window. Repeat after a monitor or DPI change and after resume. Linux, macOS, GNOME and KDE still need their native witnesses.

## KDE HUD can be enabled in the installer and still be refused by Desktop

The original KDE lifecycle CLI created `installed.json`, `trusted-host.sha256` and `enabled` at `0664` under umask `0002`. Copying package file modes also let group-writable payloads survive installation. CLI status could report `enabled` while the Desktop launcher correctly refused them. The installer now writes control files privately and normalizes verified copies inside its private stage before publishing. Keep the launcher guard and the independent host digest; the installer must not rewrite the source package or require a special umask.

Verify with a fresh workspace and a pinned helper on direct Plasma Wayland. Check file mode and ownership, then use workspace **Show HUD** and require a verified child and mapped view. CLI status by itself is insufficient. See the [native Linux HUD handoff](docs/wrap-ups/handoffs/linux-native-hud.md).

## Wayland layer-shell keyboard mode and seat focus are separate

Changing the interactivity enum is a double-buffered request. On direct Plasma 6.6.7 an idle Qt Quick HUD sent `OnDemand` without a surface commit until it timed out. Scheduling a view update exposed the commit and actual `wl_keyboard.enter`. On the same build, committing `None` after Escape still held seat focus; unmapping and showing the passive surface returned the original editor caret. The initial single-click sway 1.11 trace had a committed `OnDemand` request without `wl_keyboard.enter`. Verify the protocol request and commit, actual enter and leave, and an editor marker typed without refocusing. Do not equate any interactivity request or timeout with focus, and keep passive HUD commands independent of explicit keyboard entry.

On the final sway helper, deliberately moving over the HUD meter and clicking after the `OnDemand` commit did yield actual entry, followed by leave on Escape and a saved caret marker. Entry preceded the second button press; do not attribute focus to that click or infer that motion alone is sufficient from the combined gesture. Keep the pointer events in the same trace as the commit and focus events.

A rejected Plasma workspace action can leave the HUD in that same retained-focus state while it reports `inactive`. Correlate the actual command and terminal reply before attributing caret loss to compositor entry or a transport timeout. Reuse the passive remap for the still-active visit on rejection, protecting newer focus requests and rechecking component admission. An accepted workspace action can acquire its own focus; verify that separately with the real publisher. The [native rejection regression](native/kde-hud/TEST_MATRIX.md#rejected-workspace-handoff-regression) uses the existing synthetic publisher for a repeatable rejected reply.

## GNOME stage capture can miss the end of a HUD grip drag

On GNOME Shell 50.1, the HUD's stage handler received an inside release from the same mouse that pressed the grip. During an outside drag it stopped receiving motion and never saw button-up, although the guest mouse device recorded it. The HUD kept reporting held after the pointer moved away. A stage-wide `grab()` restored the pointer events in a synthetic fixture, but the editor missed text typed while the grab was active. A post-release marker alone would have missed that regression.

Check the native button-up, the owning device's stage/actor delivery, the reported held and hover flags, settled collapse and reopen, and editor text typed both during and after the drag. Keep passive gestures free of keyboard grabs, and test the grip separately from the idle dot's hold. See the [native Linux HUD handoff](docs/wrap-ups/handoffs/linux-native-hud.md).

On the same Shell, a grip-local `Clutter.PanGesture` recognized the press and one inside motion, then canceled about 1.8 seconds before physical button-up. The editor's saved marker preceded button-up but followed cancellation. Correlate gesture ownership, native button state, and the saved editor marker: typing during a physical hold does not establish keyboard delivery throughout an active drag. Treat `cancel` as termination and check the settled hover/collapse state separately.

On GNOME 50.1, `global.get_pointer()` returns default-seat coordinates and modifiers without a physical input device or sequence. Even when `BUTTON1_MASK` is available, a seat snapshot is not the owning mouse's release event. Do not treat a transient hover change as lost ownership or replace a missing release with a guessed timeout.

## GNOME focus styling does not prove HUD keyboard traversal

The GNOME 50.1 HUD could report focused and paint the Keyboard button's focus ring while Tab and Escape went unhandled. The button handled Return itself, but Clutter excluded the nonreactive layout root from its event chain, so the HUD's root-level key handler never received those presses. Keep the root nonreactive and route deliberate key presses through the reactive panel's capture phase. Check forward and reverse traversal, a harmless grip action, an Escape leave, and a saved editor marker without refocusing. Check that the ordinary hover and editor typing still work before entering the visit.

On GNOME 50.1, hiding a submenu while one of its controls owns stage focus can trigger the HUD's genuine focus-loss handler. That ended the entire keyboard visit on the first Escape from the focused scale control. Give focus back to the grip before hiding the submenu; retain genuine loss handling elsewhere. To check the order, move focus into the menu before pressing Escape, prove continuing HUD keys with an arrow on the grip, then press Escape again and save a marker at the original editor caret.

## A release package must never bundle model weights

**Symptoms.** Utterlane Desktop 0.31.1 through 0.32.2 published a Windows ZIP of 810,945,526 bytes and a Linux tarball of 847,034,996 bytes; the two GGUFs were 781,354,528 bytes, 96.35% of the ZIP and 92.25% of the Linux archive. The macOS tarballs were 95.5% and 96.1% weights. The same release train's model-less engine bundle was 77,046,261 bytes (0.31.0) and the app-only 0.22.0 ZIP was 25,172,841 bytes. The weights bought no automatic first run: `models_directory` in [the model catalog](crates/iced-app/src/models.rs) resolves `<app data>/models` (with no workspace and no macOS `Contents/Resources` fallback), so the recipient still selected the bundled files in Settings, exactly as with a downloaded model.

**Cause.** Commit `2524444` (2026-12-09) added an optional bundled mode, and [the Windows workflow](.github/workflows/desktop-release.yml) plus the Unix recipe then always supplied both GGUFs, so an optional path became the only path. The only recorded approval claim is inside merge commit `6397711` ("The approved 0.31.1 outcome is a portable Windows package that contains ... both pinned models"), written by the same merge that delivered the change, which makes it self-referential rather than independent evidence. It also contradicts records that stayed in the repository: the [2026-11-29 independent speech configuration design](docs/superpowers/specs/2026-11-29-independent-speech-configuration-design.md) says "Do not ship model weights or switch recognition runtimes", and its [plan](docs/superpowers/plans/2026-11-29-independent-speech-configuration.md) says "No bundled model weights, implicit model download, or alternative recognizer". Commit `2524444` itself noted that "the model-less packaging mode is unchanged", which shows the product never depended on bundling. The maintainer's 2026-12-13 decision is the first authoritative record that weights must not ship.

**Prevent recurrence.** No platform release path may obtain, stage, manifest, zip or attach a model weight. `scripts/package_windows.py` refuses a `.gguf` source destination, a `.gguf` in the assembled tree and a `.gguf` manifest or folder entry; `scripts/package_unix.py` refuses one in the payload and the archive and rejects a build receipt that claims a `*_model` input; the Windows workflow fails on a `.gguf` manifest entry and again on a `.gguf` ZIP entry; `scripts/release_asset_set.py` refuses a staged `.gguf`. Do not reintroduce `--speech-model`, `--speaker-model` or a release model pin: the runtime catalog pin in [the catalog](crates/local-asr/src/catalog.rs) is the only authority, and `native/models/windows-x64-release-models.toml` was deleted rather than kept as a dormant path. When adding a packaging option, add the negative test that proves what the package must never contain; an option that "can" omit weights is not a guard.

**Verify.** `python -B -m unittest tests.test_package_windows tests.test_package_unix tests.test_release_asset_set` covers the folder, the ZIP, both verifiers, the receipt and the removed arguments. Inspect the workflow for any model download or `--*-model` flag. Assemble a package from accepted binaries and check that the folder and ZIP contain no `.gguf` and that the ZIP is tens of megabytes, not hundreds. Finally exercise the runtime path: choose a catalog model in Settings, confirm the pinned Hugging Face revision and SHA-256 check, and transcribe offline afterwards. Removing the automated engine probe and the Unix recognition witnesses is a deliberate coverage reduction; repeat those probes as manual release gates with a model the app downloaded.
