# Utterlane Desktop

Utterlane is a local-first desktop transcription application under development. Its accepted interaction design covers Dictation, Markdown Notes, speaker-labelled Meetings, Lecture captions from computer audio and optional microphones, and a reserved Agentic mode that currently follows the Dictation path.

- [Run the approved desktop mockup](docs/mockup-design/README.md#run-the-mockup). Open `docs/mockup-design/index.html` locally to try the Blue Harmony workspace, floating controls and searchable transcript history. No build is required.
- [Desktop design kit](docs/design-kit/README.md). Use this reference when building a screen, a dialog or an overlay.
- [Core values](CORE_VALUES.md). These are requirements, including preserving recoverable audio and text after interruption.
- [Utterlane for Android](https://github.com/lrq3000/Utterlane) is a separate implementation with shared product values. See [deliberate differences](deliberate-differences.md) for the behaviors that intentionally differ and why.

The mockup is a design reference. Its recording, model, import, clipboard and operating-system interactions are demonstrations; they do not establish native capability or crash durability.

## Run the desktop app

From the repository root, run `cargo run --locked --manifest-path crates/iced-app/Cargo.toml`. This opens the native Rust + Iced workspace. To use a separate local workspace without registering global shortcuts or a tray item, append `-- --data-dir "PATH/TO/WORKSPACE" --no-shortcuts --no-tray`.

Open **Settings → Models** to select an installed CrispASR executable and compatible speech model. A model is not required to start recording with retention enabled. Completed text, pending imports, and interrupted recordings are accessible separately. With both retention choices off in Lecture, captions are temporary: stopping or closing the process leaves no recording to recover. Meeting speaker labels are optional.

**First dictation:** Select **Dictation** on **Home**, choose **Show HUD** to open the floating controls, then choose **Start recording** on Home. Speak and press **Stop** on the HUD. The first take still belongs to Home: when its transcript is ready, it appears in **Live dictation**, even if you have already started a second take from the HUD. Home also attempts to copy the finished text; if the clipboard is unavailable, the words remain visible. A take started from the HUD has its own result and does not overwrite Home. Look for it in **History** if text retention is enabled, or in **Session results** while the app is open if only audio is retained. If the HUD is unavailable on your desktop, use Home’s Stop button.

Floating controls and global shortcuts depend on the window system. The app keeps recording and exposes Stop in the workspace if desktop integration is unavailable. See the [native acceptance record](docs/superpowers/plans/2026-11-29-iced-desktop.md#native-recovery-checkpoint) for what has been exercised on each desktop.

If you kept audio but not text and closed the app before reading a HUD result, open the take in **History** and choose **Transcribe retained audio for this session**. Then choose **Open session transcript** to read the words. This requires an unexpired primary audio track and a configured local model. It does not save text to History or send it to a previous destination.

## Source and distribution licenses

The platform adapter in `crates/platform-actions` is licensed under [GPL-3.0-only](licenses/GPL-3.0-only.txt). Other original production code, including the Rust + Iced interface, is available separately under [Apache-2.0](crates/LICENSE-APACHE). The linked Utterlane graphical application is distributed under GPL-3.0-only. When distributing that executable, provide the corresponding source for that build under the GPL and preserve the applicable license and attribution notices. This distinction does not change the licenses of independent dependencies, artwork, CrispASR, or model weights.

## Running the native command-line build

With Rust and Cargo installed, run `cargo run --locked --manifest-path crates/desktop/Cargo.toml -- --help`. This executable is a companion to the graphical workspace in `crates/iced-app`; it does not open the tray or register shortcuts. Without a command it lists saved takes and pending jobs without opening the microphone or starting a model. Use `--data-dir DIR` **before** a command to select an isolated workspace. The default is under the current user's local application data.

| Action | Command after Cargo’s `--` |
| --- | --- |
| Choose an installed local engine and speech model | `configure "PATH/TO/crispasr" "PATH/TO/model.gguf"` (use `crispasr.exe` on Windows) |
| Start a take without a model | `record` (press Enter to stop); `microphones` lists device names |
| Reopen and inspect an interrupted take | `list`, then `segments TAKE_ID` for text already committed |
| Transcribe or keep the recording | `transcribe TAKE_ID` starts local recognition; closing the command keeps the recording and does not start a job |
| Save recoverable audio elsewhere | `export TAKE_ID "NEW.wav"` (never overwrites an existing file) |
| Import WAV files and read committed text | `import "FILE_OR_FOLDER"`, `jobs`, `result JOB_ID` |
| Set the Markdown Notes destination | `notes configure notebook "EXISTING.md" [PREFIX [SEPARATOR]]` or `notes configure folder "DIR" [PREFIX]`; `{date}` and `{time}` refer to capture start |
| Record a Markdown note | `notes record`; `notes text TAKE_ID` reads the prepared note if the destination rejects delivery |
| Abandon a Notes retry | `notes skip TAKE_ID --confirm` releases its place in notebook order and keeps staged text. `notes discard TAKE_ID --confirm` also removes its private retry copies. Neither edits the destination Markdown. |

The graphical app can release its own recovery journals after a clean Stop, confirmed text delivery and completion of the requested archival and speaker work. Uncertain or interrupted journals remain available. `discard TAKE_ID --confirm` removes that journal, including its committed segments; it does not remove previously exported files or a separate transcription result. An imported file must remain available until its job succeeds. A retry of the same saved take reuses its job and any committed result. With transcript History off, explicit CLI transcription is available only for a verified nonempty versioned capture originally retained as audio only. Its transcript is printed to stdout without saving text in History.

For older recordings with neither a job nor a capture-time retention receipt, current preferences do not authorize new History copies. With History enabled, `transcribe TAKE_ID` prints the legacy result for this invocation. On first submission, `transcribe TAKE_ID --keep-text-one-hour` explicitly retains text for later retrieval or delivery of a prepared Note. The graphical workspace instead exposes temporary text in **Session results**, with explicit Open, Copy and Save actions. Confirmed Markdown deliveries keep a receipt for safe retries and remove the extra private text copies.

## What has been exercised

Windows tests killed the writer of an accelerated one-hour, 16 kHz mono recording before Stop and recovered all 57,600,000 committed frames and the committed text. A separate test killed the command-line application during recovery of a public speech clip; on relaunch an explicit retry with a local CrispASR/Parakeet model produced one result without changing the journal. A synthetic input test stalled the writer at 48 kHz stereo: 131,072 frames (2.731 seconds) were queued but unacknowledged before overrun. This is the application queue under forced saturation; the device’s own buffers are not included. These tests do not establish physical microphone performance, power-loss durability, or graphical behavior.

Run the ordinary recovery suite with `cargo test --locked --manifest-path crates/desktop/Cargo.toml`. The real-engine recovery test is opt-in: set `UTTERLANE_TEST_CRISPASR`, `UTTERLANE_TEST_GGUF`, and `UTTERLANE_TEST_JFK_WAV` to the installed executable, compatible GGUF and public CrispASR `samples/jfk.wav`, then run `cargo test --locked --manifest-path crates/desktop/Cargo.toml --test launch killing_recovery_then_retrying_from_the_cli_commits_one_result -- --exact --ignored`.

To repeat the one-hour journal measurement, run `cargo test --release --locked --manifest-path crates/capture-store/Cargo.toml --test recovery recover_every_sample_of_one_hour_after_process_death -- --exact --ignored --nocapture`. One Windows run wrote 115,232,455 bytes; committing a one-second PCM block took 0.89 ms at the median and 1.23 ms at the 95th percentile. Reopening and validating the journal took 378 ms. Peak working sets were about 4.9 MiB for the writer and 5.1 MiB for the reader. These are storage-process measurements on one host, without ASR or a microphone.
