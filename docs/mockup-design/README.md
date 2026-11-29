# Utterlane Desktop mockup · Blue Harmony revision

Open [index.html](index.html) from a local checkout in a browser. All scripts, styles and images are included. No web server, package install, account, model or microphone permission is needed. GitHub's file viewer shows source; clone or download the repository to use the interactive version.

**Review status:** The [previously approved desktop baseline at `9385589`](https://github.com/lrq3000/Utterlane-Desktop/tree/9385589346a40778bac7388b50d7c4eb708b4c3c/docs/mockup-design) remains the comparison point. This revision retains its eight screens and desktop navigation and applies the mobile Blue Harmony palette. Open [Settings](index.html#Settings) in both system themes to compare the centered original wordmark, right-aligned icon, gradient header, tonal fields and primary actions. The [design kit](../design-kit/README.md) maps the colors to their mobile roles.

## Review the recording flow

- On Home choose **Notes**, start and stop a sample, then open its recent transcript to view the in-memory Markdown note. In **Dictation**, start a second take while the first is finishing to try appending or keeping it separate. **Getting started** opens the guided first-run experience.
- On launch, the idle HUD is a movable green dot. Hover, focus or click it to reveal the controls, or start recording from the workspace or shortcut. After finishing, the HUD returns to the dot once pointer and keyboard interaction ends. In Settings, turn off **Collapse idle HUD to a green dot** to keep the idle controls expanded.
- While recording, look for the red Record control to show a stop square, a centered gradient waveform with 64 rounded white bars, and two rolling lines of sample captions. Recents and Hide stay at the top right. Hiding the HUD does not stop the take; **Show HUD** brings it back.
- Drag the grip to move or any edge or corner to resize. With the move grip focused, arrows move and Shift+arrows resize. Compact and Lecture start at 400 and 540 CSS px respectively; the 260 px minimum yields to a narrower available workspace.

The waveform animation, transcripts and destinations are samples. Settings and takes live only in this page; reloading resets the demonstration. The prototype does not perform recognition, save audio, or exercise native crash recovery.

## Artwork

The Utterlane mark and wordmark are derived from Stephen Karl Larroque's [original Utterlane artwork](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/docs/design/utterlane-branding.md). The light/dark wordmarks have been scaled for the desktop sidebar. The onboarding illustrations in `settings.js` adapt the Android project's original vectors. The [upstream license](../../licenses/Utterlane-Mobile-Apache-2.0.txt) accompanies these reused assets and product documentation. The mockup uses its own implementation of the desktop layout.
