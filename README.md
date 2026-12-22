# Utterlane Desktop

Utterlane Desktop is a public, local-first desktop transcription application. Its accepted interaction design covers Dictation, Markdown Notes, speaker-labelled Meetings, Lecture captions from computer audio and optional microphones, and a reserved Agentic mode that currently follows the Dictation path.

Download the latest packages for Windows, Linux and macOS from [GitHub Releases](https://github.com/Utterlane/Utterlane-Desktop/releases/latest). Windows has the broadest testing. Linux X11, Linux Wayland and macOS remain experimental, with the limits below.

- [Run the native graphical workspace](#run-the-native-graphical-workspace) from an Iced source checkout, or use the separate [recorder CLI](#native-recorder-and-recovery-cli).
- [Local end-to-end release build](docs/release-build.md) and [Windows release packaging](docs/release-packaging.md). Build, stage, package and verify a complete release for the current host from a clean checkout; the packaging page records the folder layout and licensing boundary.
- [Run the approved desktop mockup](docs/mockup-design/README.md#run-the-mockup). Open `docs/mockup-design/index.html` locally to try the Blue Harmony workspace, floating controls and searchable transcript history. No build is required.
- [Desktop design kit](docs/design-kit/README.md). Use this reference when building a screen, a dialog or an overlay.
- [Core values](CORE_VALUES.md). These are requirements, including preserving recoverable audio and text after interruption.
- [Utterlane for Android](https://github.com/Utterlane/Utterlane) is a separate implementation with shared product values. See [deliberate differences](deliberate-differences.md) for the behaviors that intentionally differ and why.

## Platform support

| Platform | Status | What is verified |
| --- | --- | --- |
| Windows x64 | **Packaged, tested** | Windows testing covers capture, transcription and recovery. The 0.32.0 release also records package-level media import and export checks. |
| Linux X11 | **Experimental, packaged** | Linux x86-64 packages were verified on Ubuntu 26.04 (glibc 2.43 required for 0.32.0). The built-in HUD was exercised with picom; a compositor is required for transparency. |
| Linux Wayland | **Experimental, packaged** | The same Linux archive includes optional GNOME Shell, KDE Plasma and wlroots helpers. Selected HUD interactions passed on GNOME, Plasma and sway; full desktop integration and live capture are still being verified. |
| macOS 15+ | **Experimental, packaged** | Apple Silicon and Intel builds passed native command-line runtime checks. The apps are unsigned and not notarized. Interactive launch, microphone access and HUD behavior remain unverified. |

See the [0.32.0 release notes](https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.32.0) for package verification, the [native Linux HUD handoff](docs/wrap-ups/handoffs/linux-native-hud.md) for what was tested on each desktop environment, and the [Unix installation notes](docs/release-packaging-unix.md#artifacts-and-activation) for setup. Include the OS version and, on Linux, the display session and compositor when filing an issue.

The mockup is a design reference. Its recording, model, import, clipboard and operating-system interactions are demonstrations; they do not establish native capability or crash durability.

## Run the native graphical workspace

From the repository root, run:

```sh
cargo run --locked --manifest-path crates/iced-app/Cargo.toml
```

This starts the `utterlane` Iced application. Add `--offline` before Cargo's `--manifest-path` when the pinned dependencies are already cached. To use a separate workspace, append `-- --data-dir "PATH/TO/PRIVATE-DIR"`. The recorder CLI below is a different executable. The [M4 ledger](TODO.md#m4-native-workspace-source-and-validation) records what has been verified through the graphical entry point.

For compressed media imports, explicit M4A recovery exports, or retained live History audio, approved Windows release packages ship the pinned codec worker and its matching shared libraries with the LGPL notice set; a source checkout can [build the audio codec worker](native/audio-codec/README.md#build-and-exercise) and place it and its libraries beside the executable. In the graphical app on Windows, Linux and macOS, **Storage & privacy** offers compression for new live recordings when the local encode/decode check passes. M4A/AAC-LC is the default for new settings; an explicit WAV choice is preserved, and WAV remains the effective format and fallback when the codec is unavailable or encoding fails. The application does not search for a system installation of FFmpeg.

## Native recorder and recovery CLI

Run `cargo run --locked --manifest-path crates/desktop/Cargo.toml -- --help` for recorder commands. With no command, the CLI lists saved takes and pending work without starting a microphone or speech model. Use `--data-dir DIR` before a command to select a private local directory; otherwise the CLI uses the current user's application data.

| Action | Command after Cargo's `--` |
| --- | --- |
| Select a trusted, separately installed CrispASR executable and compatible local speech GGUF | `configure "PATH/TO/crispasr" "PATH/TO/model.gguf"` (use `.exe` on Windows) |
| Record without a model, then stop | `record` (press Enter); `microphones` lists available inputs |
| Inspect an interrupted take or defer it | `list`, then `segments TAKE_ID`; leaving without asking for transcription keeps the source |
| Transcribe or export saved audio | `transcribe TAKE_ID` prints the result. For first submission of a legacy take without recorded consent, add `--keep-text-one-hour` to retrieve the result later or deliver a prepared Note. `export TAKE_ID NEW.wav` exports lossless PCM; `export TAKE_ID NEW.m4a` uses the packaged FFmpeg worker. Neither replaces an existing file. |
| Import local recordings and read text | `import FILE_OR_FOLDER`, `jobs`, `result JOB_ID`. With the codec worker, imports probe WAV, MP3, AAC/M4A, FLAC, Ogg/Vorbis, Ogg/WebM Opus and **3GP as input only**, including supported audio tracks in videos. A video-only file has nothing to transcribe. |
| Deliver a Markdown note | `notes configure notebook EXISTING.md` or `notes configure folder EXISTING_DIR`, then `notes record`; use `notes text TAKE_ID` to read prepared text after a delivery conflict |

**Storage and retention:** Captures are unencrypted progressive journals. Choose a directory private to your OS account. New CLI imports use the configured retention policy. A legacy take without a job or verifiable Start receipt does not inherit today's choices: first CLI recovery prints the text without archiving audio or retaining the result unless the one-hour text option is explicit. For a registered take, first recovery uses its original text and audio choices and recognition language even when there was no model or job at Start. A later managed retry can shorten retention or disable an asset; it cannot expand the original consent.

Once text expires, `result` cannot return it; `jobs` still reports completion. The CLI does not run a physical expiry sweep, create the optional audio archive or automatically remove recovery journals. With `keep_history` off, it refuses new recording, Notes recording, imports and ordinary transcription. Explicit `transcribe TAKE_ID` can recover a verified audio-only controller take without saving its text. A missing or damaged current-format receipt does not grant permission to use today's settings; the journal remains available for explicit export.

`discard TAKE_ID --confirm` removes that capture journal and its committed segments only. Separate job transcripts, damaged-result backups, external notebooks, exports and original imports are not removed. While Notes delivery is unconfirmed, `notes text TAKE_ID` reads staged text; `notes skip TAKE_ID --confirm` releases notebook order but keeps staged text for manual recovery. `notes discard TAKE_ID --confirm` explicitly abandons the delivery and deletes its private retry copies without altering Markdown. Imports reference the original file; it must remain available until transcription succeeds.

A damaged transcript is identified separately from a completed result. Inspecting it does not repair it or hide its recoverable take. For a damaged legacy result, explicit transcription or re-import retries from the source. Failed recognition leaves the damaged bytes in place; successful replacement preserves them under a unique `result.damaged-*.json` name in the private job directory. A damaged managed transcript is reported while eligible and is not overwritten by retry. See the [storage and jobs checkpoint](TODO.md#managed-storage-and-jobs-checkpoint) for how library callers can archive audio, expire payloads and release sealed tracks after delivery.

## Headless workspace controller

The [controller library](crates/app/headless/Cargo.toml) exposes the workspace through requests and updates. A host can defer and recover a take, search full retained text, export audio-only History entries, and deliver a corrected note to its original notebook. The controller schedules managed expiry and optional archival. After restart, it can finish releasing an enrolled group only when the job and its persisted release evidence allow it. The standalone recorder CLI has its own storage behavior, described above.

The [controller checkpoint](TODO.md#production-headless-controller-checkpoint) records the offline Windows tests, including real speech recovery through both the controller and the CLI. Those tests run without a window.

In the graphical workspace, **Session results** lists eligible current-session text by take. Opening a result does not copy it or add it to History. Copy or export it explicitly before quitting if it was not retained. The Iced host selects the controller's `workspace-ui` feature for those events, Stop availability and expanded statistics. Standalone headless clients keep the original request/update shapes with default features.

Stopping a live recording keeps its input open for 500 ms to catch the last word. This applies to every live mode and to Enter in the CLI recorder. Discard, Quit, and input failures close capture without this delay. Imported audio is unaffected.

The app automatically reuses live transcription when it can verify the saved coverage. With a matching timed CrispASR worker, overlapping windows follow the saved audio so recognition can catch up without starting over. Without native word timing, the app uses short quiet boundaries for live captions; when reuse is unsafe it transcribes the saved audio. Captions-only Lecture can still run without saving audio.

With the optional speaker model selected for Meeting, a bundle with the [incremental CrispASR speaker worker](native/speaker-stream/README.md) can label the timed live transcript without a second speech decode. Plain text remains available independently. See the [performance recap](docs/live-transcription-performance.md) for the benchmarks and fallback behavior.

If you kept the audio of a take but turned off text retention, you can still read its words on demand. In **History**, open the audio-only take, choose **Transcribe retained audio for this session**, then **Open session transcript**. This uses the retained primary track even after the original journal has been released. If the journal still exists, you can also transcribe it from Recovery. Neither action inserts text, copies it to the clipboard, or adds it to History. An expired transcript or an auxiliary track alone does not enable this action. Manual speaker labeling is separate; quitting cancels the label worker without removing the plain result.

## Verification and limits

The [milestone ledger](TODO.md) distinguishes the tested source from outstanding native acceptance. On Windows, synthetic tests exercise bounded PCM delivery, interrupted-process recovery, Notes retry and measured level/word timing. The accelerated one-hour journal test verifies all 57,600,000 frames and the committed segment after killing its writer. This is process-death evidence; physical device buffers, power loss, speech accuracy, GUI behavior and other operating systems need their own checks. Final transcription currently accepts a single RIFF/WAVE input and cannot transcribe an arbitrarily long recoverable journal in one job.

Run `cargo test --locked --offline --manifest-path crates/desktop/Cargo.toml` with dependencies already cached. For the controller use `crates/app/headless/Cargo.toml`; the audio input, capture store and local ASR have separate manifests and tests. To repeat the hour case, run `cargo test --locked --offline --manifest-path crates/capture-store/Cargo.toml --test recovery recover_every_sample_of_one_hour_after_process_death -- --exact --ignored`. Real-engine speech tests are opt-in and require a separately supplied engine, compatible model and speech fixture.

## Source and distribution licenses

Original Iced application and controller sources are [Apache-2.0](crates/LICENSE-APACHE). The graphical application and the headless controller link [platform-actions](crates/platform-actions/Cargo.toml), which retains its [GPL-3.0-only](licenses/GPL-3.0-only.txt) grant. The standalone recorder CLI does not link this adapter.

Distribute the linked `utterlane` executable, or a headless executable incorporating the controller and adapter, under GPL-3.0-only with the corresponding source for that build and the applicable license and attribution notices. Other original production sources retain their Apache-2.0 grant. Dependencies, CrispASR, models and [Mobile-derived artwork](docs/mockup-design/README.md#artwork) retain their own terms. The source repository does not store the speech engine, model weights or FFmpeg SDK. Approved release packages ship the pinned codec worker and its four shared FFmpeg libraries with the LGPL v3 text, captured build configuration, third-party notices and source record. The [live-transcription](crates/desktop/tests/fixtures/README.md) and [native codec](native/audio-codec/README.md#build-and-exercise) tests use separately documented JFK speech excerpts. Use [Windows release packaging](docs/release-packaging.md) to assemble and verify a complete runtime folder; that page records the licensing and FFmpeg boundary for a distributed package.
