# Utterlane Desktop - whole GUI, HUD parity and live speaker labels handoff

Date: 2026-12-05

Repository: `C:/git/Utterlane-Desktop`

Candidate: `0ac3d32f067620dd1e9ddc9e23a25c528493a6c6` (local `main` = `origin/main`, clean tree)

Scope: whole app and GUI, cross-platform HUD parity, live speaker labels V2, core/GUI isolation, and storage/worktree cleanup.

Verdict: source-complete and published; native acceptance is not verified. Worktree cleanup is partial and is being redone on usefulness.

## Published state

At the 2026-12-05 progress update, `origin/main` was `0ac3d32`, matching local `main`, with a clean tree. That range contains the whole-GUI work, the live speaker-labeling V2 merge `ff21fd0` and the SemVer bump: Iced `0.29.6`, Desktop `0.27.1`, controller `0.18.1`, Capture Store `0.3.0`, Local ASR `0.15.1`. The handoff itself is published at `3b588aa` (docs-only).

The whole-GUI source was published at `10e736c` in a 30-commit push from `9cea9d8` (52 files, +3,955/-960; sensitive-data scan clean; version `0.29.5`; no tag). The later `0ac3d32` publication added the live speaker-labeling merge and the SemVer bump.

## Feature progress

| Workstream | State now | Remaining |
| --- | --- | --- |
| Whole app and GUI | Source-complete. Batches 1A-4C merged and published in `0ac3d32`: durable Start and recovery; shared Quit and dialog focus; external paste and Recents; History and Imports filtering with exact cancellation; result metadata and audio playback; contextual Settings and atomic vocabulary; model and diagnostic states; Statistics and guide fidelity; keyboard, focus, accessibility and visual polish. | Native acceptance only: UIA/Narrator names, selection and stage announcements; Explorer tray Quit; real cross-app paste; native HUD and input; real devices and associations; 100%/150% DPI; real transfer and decoder load. |
| HUD parity | Source-complete for Windows, X11, wlroots Wayland, GNOME, KDE and macOS: live waveform, idle dot, expand/collapse, progress, caption, scale, drag, edge resize, keyboard access and global shortcuts. Hover opens at 115 ms; motion is app-owned and always smooth. | Native smoke and input on each host: Windows both themes with OS motion disabled; X11 Xvfb/Openbox and a native session; sway; GNOME 46/48/50; Plasma 6.4.5/6.5; macOS build with AppKit/WindowServer. |
| Live speaker labels V2 | Default path. Provisional labels come from the main decode, an audio-level indicator appears immediately, the native model runs in a supervised child process, and imported or untimed audio is re-transcribed before labeling. The legacy CLI is test-only and its removal candidate `6ff3ca3` stays parked because it produced no live label during the feed. | Real CrispASR/Sortformer labels and cadence; fresh-import relabeling; Home/HUD rendering before Stop; ASR p95, CPU, memory and capture loss; Linux and macOS. Test gaps remain for archive fallback, a saved live-attempt marker, and successful fresh-take labeling with real timing. |
| Core/GUI isolation | Shared core crates are GUI-free by dependency direction; the portability gate is merged at `c9f7d19`. | Native Linux/macOS core builds and tests. |
| Storage | Earlier cleanup recovered 12.87 GiB net. The last known C: figure was about 21.6 GB free. The usefulness redo found 51 deletable-content checkouts, 4 active or locked and 1 blocked; all branches kept. | Approve exact worktree-only removals; handle dirty files and nested evidence separately. The 9.55 GiB Trial B target set was not fully reclaimed; 9 build roots remain protected. |

## Known intermittent failures

Known intermittent failures are test-environment issues, not confirmed product defects: two controller cleanup tests, two Windows access-denied preference/HUD-scale saves, and one archive-release `Win32 145 DirectoryNotEmpty`. Each passed isolated repeats and the later full runs.

## Worktree reconciliation

The reconciliation used `dirty-worktrees-reconciliation` and `merged-git-worktrees-and-branches-auto-pruning`. The analysis covers all registered worktrees (56 at the last preflight), unregistered directories under the worker roots, local branches without checkouts, stashes, unfinished Git operations, and build-scratch targets.

Each candidate is classified as MERGED, SUPERSEDED, MERGEABLE, UNFINISHED/ABANDONED, ACTIVE/PENDING, or DELETABLE, with its branch tip compared against `0ac3d32` and its staged, unstaged, untracked and ignored files inspected separately.

Current result as of 2026-12-05:

- 56 registered worktrees, 100 local branches (51 without a checkout), 7 dirty checkouts.
- The earlier pass shortlisted 17 clean merged worktrees (79.6 MB total); the usefulness redo incorporated them into the 51 deletable-content checkouts.
- The usefulness redo classified 51 checkouts as deletable-content (50 stale, 1 obsolete; 169,788,126 source bytes excluding build targets). Four are active or locked, and one is blocked by an unresolved Cargo writer claim. All 100 branches are kept.
- Verified useful work saved: `mobile-audit-trials.bundle` (4,720 B, exact tip `57e847f...`) and the legacy speaker fixture overlay (802 files, 669,558 B payload, all 802 hashes restored). No merge is proposed.
- No worktree, branch or file was deleted in the redo. Exact removal approval is pending; four registrations remain active or locked, and one is blocked.
- A live history audit found 7 graph-confirmed history gaps and 26 unresolved references. The preservation analysis found only one admissible origin push; six originals are privacy-blocked. The pruning guard stays blocked; no worktree was removed.
- Build cleanup removed 199,219,324 logical bytes from six generated subdirectories in two HUD QA targets. Nine roots were kept because they carry pins, QA evidence, or failure reviews. The 8.15 GB selective estimate was not fully reclaimable without destroying evidence.
- Both accepted executable pins still match: `53b94ed808c8d90a4efef19d61714f4001ee9a75c3a07249dddbfa8b7c8ae356` and `0479a4f0d58315117cdf4378f2479fec9120bb72e3a1db701658a1a7e7f24003`.
- The reconciliation is being redone on the corrected goal: merge or save the smallest still-useful residue, and mark stale, superseded, duplicated or obsolete work deletable. No deletion, merge, or push happens in this pass without explicit approval.
- `dirty-worktrees-reconciliation` v1.1.0 now states that goal; it was pushed to `lrq3000_agent_skills` at `3edc90d`.

No worktree, branch, tag, stash or remote ref was removed. The accepted executable pins, Cargo offline inputs and evidence receipts remain protected. Branches are kept by default.

## Evidence and test scope

Windows source verification on the merged tree:

- Offline workspace check passed.
- Iced: 177 passed.
- Desktop: 110 passed, 9 ignored.
- Controller: 121 passed, 8 ignored, including archive release.
- Capture Store: 23 passed, 2 ignored, including two child fixtures.
- 21 focused checks passed.
- Batch 4 source evidence: controller 111 passed/8 ignored, Iced 177, desktop 180/24, focused settings sync 1; eight Windows smoke phases passed; 249-file smoke manifest.
- Historical batch evidence: 2B/2C passed 107 controller, 163 Iced and 67 platform tests; 3A-3C passed 109+1 controller, 167 Iced, 2 desktop-path and 11 import-resume tests.
- One `Win32 145 DirectoryNotEmpty` Desktop failure appeared once, then passed 10 isolated runs and the full repeat; cause unconfirmed, no source or test change.

This is Windows source and controlled-inference evidence. It is not native acceptance of the GUI, HUD, speaker model, input, accessibility, or Linux/macOS behavior.

The private desktop used for GUI acceptance exposed only the window root, so UIA/Narrator names, selection state and stage announcements remain unverified; a foreground-capable Windows desktop with Explorer/UIA is still needed. The `10e736c` stage recorded a release build blocked by Windows OS error 5; the later Batch 4 smoke ran on `0479a4f0...`, but a real-host release build remains a gate.

## Confirmed defects

None confirmed in the shipped source. The known intermittent failures above are test-environment issues; each passed isolated repeats and the later full runs.

## Open unknowns and untested paths

- Whole GUI native acceptance: UIA/Narrator names, selection and stage announcements; Explorer tray Quit; real cross-app paste; native HUD and input; real devices and OS associations; 100%/150% DPI; real transfer and decoder load.
- HUD native acceptance: Windows both themes with OS motion disabled; X11 Xvfb/Openbox and a native session; sway for wlroots; GNOME 46/48/50; Plasma 6.4.5/6.5; macOS build with AppKit/WindowServer.
- Live speaker labels: real CrispASR/Sortformer labels and cadence; fresh-import relabeling; Home/HUD rendering before Stop; ASR p95, CPU, memory and capture loss; Linux and macOS. Test gaps remain for archive fallback, a saved live-attempt marker, and successful fresh-take labeling with real timing.
- Core/GUI isolation: native Linux/macOS core builds and tests.
- Optional speaker benchmark: parked at 5 valid trials of 40 because the host could not provide a quiet window; the exact `53b94e...` executable is preserved. This is separate from the V2 labels gate.
- Storage: the usefulness disposition list is ready; exact worktree-only removal approval is pending. The dirty-file and nested-evidence checkouts need separate handling; 4 active or locked and 1 blocked remain. The 9 build roots remain protected by pins or reviews.

## Next observations

- Windows native host: UIA/Narrator names, selection and stage announcements, tray Quit, cross-app paste, both-theme HUD smoke, Keyboard control and edge resize.
- A foreground-capable Windows desktop with Explorer/UIA for accessibility and tray checks, and a quiet host for the optional speaker benchmark.
- macOS native host: build, AppKit/WindowServer, HUD and speaker behavior.
- Linux hosts: X11 Xvfb/Openbox and native, sway, GNOME 46/48/50, Plasma 6.4.5/6.5, core builds.
- Real microphone and device: speaker cadence, ASR p95/CPU/RSS, capture loss.
- Cleanup: read the usefulness disposition report; approve exact worktree removals, branch actions and preservation records separately.

## Canonical records

- `PRD.md`, `TODO.md`, `docs/live-transcription-performance.md`, and the design kit are the product and design records in this repository.
- The detailed worktree reconciliation report (`REDO-REPORT.md`), execution receipt, live audit and preservation plan are in the operator's local evidence store outside the repository; ask the lead for the exact path. Key identifiers: audit `0f848afe67a0ff561df01540`, worktree-only plan `818cb2824938b45a154b9d0f`. Saved useful work: `useful-work\mobile-audit-trials\mobile-audit-trials.bundle` and `useful-work\legacy-speaker-fixtures\manifest.json`.
- Accepted pins are in the operator's protected pin store and the `ul-b4` lane; the hashes above are the authoritative values.

## Handoff path

This file: `docs/wrap-ups/handoffs/2026-12-05-whole-gui-hud-speakers.md`.
