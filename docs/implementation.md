# From the approved mockup to a native desktop application

The interaction baseline is [the whole-app mockup](mockup-design/index.html); its measurements and controls are in the [design kit](design-kit/README.md). Keep those files usable independently of the native build. The prototype already answers how the workspace should look. What it does not answer is whether a person can recover the actual words of a recording after an interruption.

## First acceptance journey: speak → interrupt → recover

1. On first launch, show optional onboarding. Let a person record without waiting for a speech model to load. Announce listening only after the input is live and there is a working destination for incoming audio. Report the actual microphone and format. No microphone permission is needed to browse or import.
2. Feed the selected input to a recoverable, app-private recording. Preserve complete frames independently of recognition and persist committed text separately from preview text. Treat disk-full, disconnected input, and failed recognition as distinct states. Never let a failed engine silently discard the audio.
3. Kill the recording process between callbacks, before the model emits anything, after a committed segment, and during finalization. On ordinary relaunch, inspect incomplete sessions without modifying them. Verify sample content and count, not just file existence. Report the last confirmed point and any known gap.
4. Offer **Transcribe saved audio**, **Keep for later**, and a confirmed **Discard**. Show existing committed text immediately. Transcription is opt-in. A dismissed notice, second crash or failed transcription leaves the source available. Retrying must not insert text twice or append a Markdown note twice. Once normal delivery succeeds, apply the user's retention policy.
5. Use synthetic audio for fault injection; measure the maximum unwritten tail at the input boundary separately from the persisted prefix. Run an hour-long case and measure memory, latency and growth. Do not infer native performance, power-loss durability, or real-device behavior from browser checks.

## Delivery sequence

| Milestone | User-visible outcome and acceptance |
| --- | --- |
| Design baseline | A clean checkout opens the approved Blue Harmony mockup without a build or server. Its [run instructions](mockup-design/README.md#run-the-mockup) sit beside the entry page. The design kit identifies the older eight-screen reference and documents the current dialogs, focus behavior, themes, searchable History and HUD. |
| Capture and recovery | Actual microphone input reaches a private progressive store; arbitrary process termination leaves a verifiable prefix and committed text. Recovery, deferral and explicit discard work from the ordinary launch path. |
| Local recognition and output | With a compatible local CrispASR engine/model, audio becomes usable text. Default to the agreed Parakeet Ultra choice, keep alternative compatible models selectable, support automatic language when available, and never silently substitute sample text. Measure incremental latency and accuracy on real local inference before optimizing. |
| Workspace and working outside it | Match Home, History, Imports and Statistics, plus the shared Settings dialog and first-run/reopenable onboarding. Capture modes, Models, Vocabulary and editable Hotkeys live in Settings. Couple Home, shortcuts, tray and movable HUD to one recorder. Record again while the previous take finalizes; allow append or separate results for Home takes. Shortcut dictation and the global Recents picker paste into the field focused when they deliver. Provide searchable transcript-only Recents at the pointer and from the HUD, Markdown notes, and manual delivery when the desktop cannot send Paste. |
| Imports, meetings and lecture | Import files or folders in the background while live dictation remains available. Plain text survives diarization failure. For Lecture, capture system playback plus optional microphone tracks separately; live captions and retention remain independent. Agentic remains plain dictation until its distinct integration is approved. |
| Platform acceptance | Verify input selection, actual insertion, hotkeys, tray/overlay, DPI, system theme, accessibility, storage/privacy lifecycle, install and removal on each claimed OS. Preserve functioning paths when a platform capability is unavailable. |

Use the shared durability contract to check each supported Desktop target. The mobile app is a separate project with its own lifecycle, capture implementation and tests.
