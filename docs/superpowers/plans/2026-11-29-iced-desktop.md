# Rust + Iced Desktop implementation plan

**Goal:** Make the approved [workspace](../../mockup-design/index.html) and its [interaction specification](../../design-kit/README.md) usable with real local audio and transcripts on Windows, Linux and macOS.

**Architecture:** A new `crates/iced-app` binary owns native windows and consumes the existing controller in `crates/app/src/lib.rs`. Preserve private capture journals, keep each take's destination independent of its presentation, and use only CrispASR for speech recognition. Never use presentation timers or example transcripts as evidence that audio arrived or recognition succeeded. Keep the approved mockup intact.

**Constraints:** Start capture independently of model availability. No automatic downloads, live-service tests or access to a user's microphone in automated tests. An unavailable platform capability must never make Stop, recovery or the main workspace inaccessible. A successful build does not establish screen-reader, global shortcut, loopback, or focus support on another OS.

## Implementation and acceptance

- [ ] **Workspace and native entry point:** Wire `iced::daemon` to `service::run`, physical capture, optional platform actions and shutdown. Implement Home, History, Imports, Statistics, the onboarding guide, Settings, HUD and Recents. Match responsive geometry, artwork and light/dark roles. Verify the native window under a controlled desktop with synthetic inputs.
- [ ] **Settings and capture modes:** Keep per-mode preferences, local model setup, vocabulary and Notes destinations persistent; protect active route and destination snapshots from later changes. Exercise failed saves without losing drafts and a model failure while capture continues.
- [ ] **Transcript and job lifecycle:** Search retained full text newest first, deliver the original multiline text, distinguish imports from microphone takes, respect separate text/audio expiry and keep temporary recovery independent of History. Verify against durable real records, including out-of-order completion and reopened sessions.
- [ ] **Outside the main window:** Use one controller across Home, HUD and shortcuts. Cover nonactivating HUD, full-text picker, checked insertion or copy fallback, immediate re-record and ordered append/separate. Exercise tray loss, changed target and interrupted Notes delivery.
- [ ] **Audio and optional enhancements:** Verify simultaneous inputs, Lecture playback, actual level and recognition-arrival warnings, reminders, multilingual speech and optional independent speaker labels. Require measured, bounded processing and actual output before indicating capability.
- [ ] **Release acceptance:** Build on all three targets and verify the design-kit journeys, keyboard and assistive technology, both themes, privacy and crash recovery on each supported desktop. Record unresolved capabilities explicitly instead of substituting browser checks.

**First checkpoint:** Start, stop and recover one take from the ordinary native entry point, with the model unavailable. The supervising implementer checks the data path on each integration or at 30 minutes, whichever comes first; independent checks use isolated synthetic workspaces.
