# Desktop audio formats implementation plan

> **For agentic workers:** Use `subagent-driven-development` or `executing-plans` to implement and verify these milestones separately.

**Goal:** Import common audio files, including 3GP, by reference. Write recoverable live PCM as WAV parts and optionally retain live History as M4A/AAC. Never encode or save 3GP on Desktop.

**Architecture:** An external import owns a verified file reference, never an audio asset. A live take owns lossless working samples and may have a separate retained representation. Stored metadata distinguishes the source, format, track and timebase; the local recognizer consumes PCM independently of the stored representation.

**Tech stack:** Rust, Iced, CrispASR and FFmpeg’s software libraries for offline media decoding, encoding, containers and resampling. **Specification:** [Desktop audio design](../specs/2026-11-29-desktop-audio-formats-design.md).

## Global constraints

Never copy imported audio into app data or decode it into a temporary audio file. Preserve existing journals, consent and expiry; no implicit migration or redelivery. Exercise Windows first using synthetic samples or the public JFK fixture, without opening a microphone or modifying the system clipboard. No Android tests, tool installs or model downloads.

## Review focus

Protect against five cases: an external file replaced at the same path; expiry during encoding; process death between WAV data and checkpoint writes; packet delay/padding changing a take's duration; and a bad file blocking valid neighbors in a folder.

### Task 1: Imported audio ownership and the transcript view

- [ ] In `crates/desktop/tests/retention.rs` and the controller, demonstrate that a PCM WAV queued with audio retention on produces text or a session result, but no `track-0.wav`, staged audio, or owned audio entry. Add moved/replaced original and external-file-survives-deletion checks. Run the focused tests before changing code.
- [ ] In `crates/desktop/src/transcription.rs` and `crates/app/src/service.rs`, preserve `JobSource::File(PathBuf)` and the submitted file identity. Remove import-archive scheduling, including on retry. Keep the `Take` path independent. Preserve existing authorized legacy assets until their normal deletion or expiry.
- [ ] In the controller History detail and `crates/iced-app/src/surfaces/library.rs`, render the selectable absolute source path for imported text, including missing files. Gate **Open original** on the verified reference. Retain the path in an immediate session result when text retention is off. Live tracks retain their own controls. Remove import-copy settings from the active native UI.
- [ ] Run locked/offline Desktop, controller and Iced checks. Verify the actual result surface, no audio files under app data, and unchanged source bytes. Check the behavior against [the approved import decision](../../../deliberate-differences.md).

### Task 2: Live working audio as recoverable WAV parts

- [ ] Add a `crates/capture-store/tests/recovery.rs` fixture: capture across a small part boundary; compare both WAV payloads with known interleaved samples. Interrupt before normal close, tear/damage the last checkpoint, and recover exactly the valid prefix. Retain tests for the original `.ulc` reader and consumer access to old journals.
- [ ] Preserve the public `Store`/`Recorder`/`Recovered` interface in `crates/capture-store/src/lib.rs`; implement the WAV-part writer/reader beside `journal.rs`. Use the existing capture lock and a versioned manifest/checkpoint with per-block validation. Do not keep a second copy of PCM in the manifest. Bind cleanup and identity to the whole verified recording, including when consumers currently inspect a `.ulc` file directly.
- [ ] Verify `cargo test --locked --offline --manifest-path crates/capture-store/Cargo.toml` and the desktop recovery, multi-track and release tests, including existing private/interrupted takes. Commit before altering archive encoding.

### Task 3: Bounded multiformat import and recognition

- [ ] Create offline fixtures for WAV, MP3, FLAC, Ogg/Vorbis, Ogg/WebM Opus, M4A/AAC and 3GP/AMR. Capture real platform decoder capability, including unavailable combinations. Treat a filename suffix as a candidate for probing, never proof. Do not label a format supported until its file is actually decoded.
- [ ] Add the decoding boundary in `crates/local-asr` or a small sibling media crate consumed by both import and archival paths. Input is an already opened local file; output is bounded PCM frames and the actual format/duration when known. Feed CrispASR locally; validate baseline WAV as before. Preserve source identity across probe, read, retry and optional labeling.
- [ ] Use the same policy for file picker, recursive scan and CLI, including mixed folders and actionable per-file errors. Fix WAV-specific counters, filters and labels. Exercise approved speech end-to-end, compatibility with existing inputs, interval timing, and no file-long allocation or disk copy. Commit verified formats and name unqualified combinations.

### Task 4: Live History compression and release

- [x] Integrate the existing live archive work on the published desktop base. Preserve controller release holds, import identity, shared retention and resident speech behavior.
- [ ] Compare real encoded fixtures with known input duration and estimated storage needs. Verify software AAC-LC encoding, M4A finalization, decoding and padding. Keep WAV available. Test that 3GP is accepted for reading but absent from all output formats, including when the input has a video track. Qualify Utterlane’s own packaged FFmpeg libraries on each platform.
- [x] Add the opt-in under **Storage & privacy**, freeze the format and policy at Start, and preserve reads and receipt serialization for ordinary WAV. Older versions do not interpret new M4A receipts.
- [x] Encode committed PCM progressively on an independent worker; validate the completed representation and source clock. Use an owned M4A handle plus its descriptor for export and session recognition. If encoding fails, publish a lossless WAV when possible; if a worker cannot finish in the Quit grace period, preserve its journal.
- [x] Exercise the packaged Windows worker with a pre-Stop fragment, overlapping captures, explicit discard before publication, expiry versus journal release, source and archive replacement, Quit with a stalled codec, post-Quit History/relaunch, fallback WAV and legacy RF64. In a sealed group, a confirmed discard of one route no longer prevents independently eligible sibling cleanup; incomplete or unsealed groups still require recovery review.
- [x] Offer opt-in compression on any Desktop installation that passes the local codec check. Keep WAV as the default. Storage & privacy was verified on a private Windows desktop in both themes, and the controller verified the actual History format; native Linux and macOS tests are tracked in the [milestone ledger](../../../TODO.md#first-native-checkpoint).
- [ ] Review the integrated tree and outgoing history, make a classic merge into `main` with a self-contained intention message, make a separate `0.5.1` version commit, push only `main`, and verify the live ref. Actual Windows sign-in and Explorer tray restoration are deferred.

**Windows evidence:** Against the pinned FFmpeg 8.1 package, a 123,457-frame mono fixture at 16 kHz retained as 51,646-byte M4A versus 246,958-byte WAV. The native worker wrote an actual fragment before input was closed. Controlled codec and recorder/controller fixtures supplied the audio; a physical microphone was not used. The `Storage & privacy` Settings section uses local keyboard traversal and the existing Blue Harmony focus treatment. Linux and macOS runtime qualification remain pending.
