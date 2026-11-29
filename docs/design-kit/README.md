# Utterlane Desktop design kit

Open the [offline specimen](specimen.html) to review the **Blue Harmony workspace and HUD revision** alongside the proposed native recovery examples. The previously approved desktop baseline is [Git commit `9385589`](https://github.com/lrq3000/Utterlane-Desktop/tree/9385589346a40778bac7388b50d7c4eb708b4c3c/docs/mockup-design); the current revision is for review. Both use prepared data. Keep this directory beside `mockup-design` when opening the specimen offline.

## Where to look first

| Question | Local source of truth |
| --- | --- |
| What does the workspace look like at this window size and system theme? | [Open Home at full window size](../mockup-design/index.html). The [shell](../mockup-design/index.html) supplies navigation, workspace, tray preview, modal and status regions; [studio.css](../mockup-design/studio.css) supplies their geometry and appearance. |
| Which marks, colors and composition appear on Home? | [app.js](../mockup-design/app.js) supplies the mode names, glyphs and decorative landscape. [studio.css](../mockup-design/studio.css) colors the workspace, navigation and mode glyphs with the system palette. |
| What happens to recording controls, captions, queued takes and results? | [studio.js](../mockup-design/studio.js) coordinates sample takes and delivery. [hud.js](../mockup-design/hud.js) handles the floating view, gestures and sample meter; [hud.css](../mockup-design/hud.css) lays out the overlay. No microphone, system tray or global shortcut is required. |
| How do inputs, settings and model selection work? | [Settings](../mockup-design/index.html#Settings), [Models](../mockup-design/index.html#Models) and [settings.js](../mockup-design/settings.js): `selectField`, `checkbox`, `editor`, `saveRule`, `modelPage`. |
| What must survive an interruption? | [Core values](../../CORE_VALUES.md), especially §§1–5. They establish product requirements; the recovery copy and arrangements below are proposed implementations. |

## Workspace revision for review

### Window, navigation and spacing

Use **available window width**, not monitor width. Measurements below are CSS px in the reference; start with device-independent units in the native toolkit, honor OS scaling and reflow if localized labels or larger text need more space. Source order is also reading order: toolbar and page title → recording action → capture modes → recent transcripts → setup. Keep important state and actions available before secondary controls.

| Available width | Navigation | Home content |
| --- | --- | --- |
| Above 1100 | 222 wide labeled sidebar; manual collapse to 66 | Five mode tiles; dashboard `1.75fr : 1fr`, secondary minimum 228, gap 19. Content max 1390; horizontal inset `clamp(18px, 3.4vw, 50px)`. |
| 881–1100 inclusive | 190 wide; manual collapse to 66 | Five tiles, gap 6. Main/toolbar horizontal inset 24; dashboard gap 12, panels padded 16. |
| 641–880 inclusive | 66 icon rail, named buttons/tooltips. Toggle opens 195 wide labeled inline rail. | Default retains five tiles and two columns. With rail expanded: three tiles per row, dashboard stacks. |
| 640 and below | Sidebar hidden; toggle opens 205 wide overlaid drawer below the 52-high toolbar. Escape closes it. | Three tiles per row, stacked dashboard. Main inset 20 vertical / 14 horizontal; capture text has full width and illustration recedes. |

The regular sidebar places Workspace (Home, History, Imports) above Configure (Capture modes, Models, Vocabulary); Settings, Getting started and local workspace status sit below. Toolbar height is 52 at every breakpoint. In normal density use 20 padding on `.panel`, 14 between items in `.stack`, 12 between tools and 6 between a field label and its input. Panel corners are 14; mode tiles 11; capture hero 19. These are component measurements, not a universal multiple-of-four scale. Wrap action rows; truncate a list preview only when the full value is available in the result.

### Type, icons and surfaces

Body: `Segoe UI Variable Text`, then `Segoe UI`, system sans; base 15. Headings: `Segoe UI Variable Display` with the same fallbacks. Page title 30–42/1.1, weight 640; section title 21/1.25, weight 620 (18 inside a panel); subhead 16/1.4, weight 650. Descriptions and field values are usually 14; regular buttons 13/600; metadata 11–12. Eyebrows are 10/700, uppercase, tracking `.15em`; do not put actionable status only in an eyebrow. Use the system font; no downloadable font is required.

The color source is Utterlane Mobile’s [Blue Harmony specification](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/docs/design/blue-harmony-spec.md) and [exported tokens](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/docs/design/blue-harmony-tokens.json). Map the semantic pairs together; dark primary actions need navy lettering on pale blue. Desktop retains the eight screens, sidebar, system type, capture modes and original artwork.

| Mobile role → Desktop CSS | Light | System dark |
| --- | --- | --- |
| Background / surface → `--bg` / `--paper` | `#F1F5FB` / `#FFFFFF` | `#0E1727` / `#182438` |
| Text / muted → `--ink` / `--muted` | `#15263F` / `#617088` | `#E9EFFC` / `#ADBAD0` |
| Primary / on-primary → `--blue` / `--on-primary` | `#155ECC` / `#FFFFFF` | `#A4C7FF` / `#082957` |
| Container / on-container → `--blue-tint` / `--on-container` | `#EAF1FF` / `#233E61` | `#233954` / `#D6E5FF` |
| Control outline / separator → `--outline` / `--line` | `#748198` / `#E5EAF3` | `#8393AA` / `#29374D` |
| Violet / container / on-container → `--violet` / `--violet-container` / `--on-violet-container` | `#7750BC` / `#EDE9FC` / `#39265D` | `#D0B7FF` / `#33284C` / `#EBDDFF` |
| Warning / recording → `--warning` / `--recording` | `#8A4B0B` / `#B3261E` | `#FFBF7A` / `#F2B8B5` |
| Settings header, left → right | `#EDE9FC` → `#E4EFFF` → `#E3F6FF` | `#292043` → `#1C3051` → `#153349` |
| Waveform, left → right | `#7750BC` → `#365ECD` → `#067BC9` | `#6542AA` → `#3459B4` → `#086FAC` |

Follow system light/dark changes live. Place reading text on solid surfaces. The gradient stops are at 0%, 50% and 100%. Home keeps its dark capture hero in both schemes, using the dark header stops behind the static sound landscape. Give each mode its own glyph and visible name; use plain blue or pale-blue strokes instead of multicolored icon tiles. `app.js:icon` draws rounded strokes of 1.65 on a 24-unit canvas; normal icons render at 18, navigation icons at 17.

### Control recipes

| Control | Appearance and behavior to carry over |
| --- | --- |
| Record and commands | Home’s light **Start recording** button becomes a red **Stop recording** button with a square glyph. `.btn.primary` uses the primary/on-primary pair. `.btn` is secondary, 9×13 vertical/horizontal padding, 8 gap, 8 radius and a 1-unit control outline. `.slim` is 6×10. Use `.linkbtn` for navigation. Icons without visible labels need an accessible name and tooltip. |
| Selection and command states | Current nav has a filled, outlined surface and stronger type. Selected mode adds a dot and tinted outline; expose selected/current programmatically. Hover changes the surface/border; a pressed button shifts down 1. Disabled is 55% opacity and inoperable, not just dim. Disable mode changes during a take; Stop remains reachable. |
| Fields | `.field` places a persistent label above the control. Text inputs, selects and textareas have 8×10 padding, 7 radius, 14 type; textarea minimum height 72. Checkboxes/radios use the accent. In the vocabulary editor a failed save retains the draft, explains the problem inline and focuses the invalid field. Preserve value, focus and caret as background status changes. |
| Dialog and feedback | `dialog`: cap width at 580 or window width minus 30, height at 86% of viewport, scroll body; 22 padding, 17 radius, named title and Close. Use native modal focus containment and restore the invoking control on close. A polite toast (3.2 s in the mockup) suits a transient acknowledgment, never the only route to a recoverable take. |
| Keyboard and accessibility | Use a 3-unit primary focus outline, offset 3; use white on the permanently dark Home hero. The shell provides Skip to workspace, named rail actions, focus on navigated content, and Escape for the drawer. Preserve tab order through reflow, honor OS high-contrast focus/text and reduced motion, and expose status as text independently of color or animation. Announce changes of stage, not each meter update. |

**Settings and onboarding:** In the [Settings header](../mockup-design/index.html#Settings), center the original theme-specific wordmark with equal 54-unit gutters and pin the 42-unit icon to the right. The desktop export is 230 px wide; let it shrink on narrow windows. The Settings heading remains real text under the identity row. Keep form controls on solid cards below the gradient. The [Getting started guide](../mockup-design/index.html#Getting%20started) groups steps as Discover → Make it yours → Try it out, shows phase and step count, and offers Back, Leave guide and a file-only route. In native onboarding, request access when its feature is used; importing a file must not depend on microphone, global shortcut, speaker labels or folder monitoring setup.

### Recording, HUD and tray

Start from Home, the HUD or the recording shortcut; use the same take and state on each surface. The mockup bindings, **while the page is focused**, are Alt+Shift+F8 for Record/Stop, Alt+Shift+F9 for Notes and Alt+Shift+F10 for Recents. After Stop a take may finish in the background while the next starts. For overlapping dictation the mockup offers **Append to take N** or **Keep separate**; defer the choice without blocking capture or reversing spoken order. Completion leads to the specific result, in History only when retention permits.

**Recording awareness in every mode:** A continuously silent input for five seconds shows “No sound detected, please check your microphone or audio capture settings.” Keep recording, leave Stop reachable, preserve decoded text, and clear the warning on the first returning signal. Measure the input, not the time since recognition last produced words. The mockup includes a silent passage from 0:06 to 0:14; **Capture modes → Silence sample input / Restore sample sound** also exercises this independently of the sample transcript.

**Hourly reminders:** Default on, one reminder per elapsed hour of the current live take, including while the HUD or workspace is hidden; imported files and background finalization do not count. The notification identifies an ongoing recording without including transcript content. An OS permission grant is separate from the recording preference: Settings offers an explicit permission request and **Test recording reminder**. If desktop notifications are blocked or unavailable, show a persistent in-app reminder with Stop and Dismiss. After suspension, issue at most one current reminder, rather than a backlog. Stop clears the reminder and its timer; a new take starts its own clock. Browser/OS suspension can delay browser delivery.

HUD design target for this revision. Mobile’s [`WaveformButton.kt`](https://github.com/lrq3000/Utterlane/blob/ac53f2da37714af3a418e7598e92cdc08616e2bc/app/src/main/java/io/github/lrq3000/utterlane/ui/WaveformButton.kt) retains the latest 64 PCM levels and paints rounded white strokes. The browser uses sample animation; a production meter must represent actual capture. Desktop gives Stop its own control so moving or resizing the HUD cannot stop a take.

| Surface | Revision for review | Native translation |
| --- | --- | --- |
| Idle | With **Collapse idle HUD to a green dot** enabled, place the movable green dot at the center of the single-line control bar, independent of the last caption height. Return there after finishing once hover, keyboard focus and dragging have ended. Expand on keyboard focus, hover, click or recording start. | The dot means idle, not a live microphone. Reopening should preserve its center subject to the available work area. |
| Expanded | At 100%, compact width starts at 400. Keep the red Record circle / Stop square, waveform with inline mode name, Recents and Hide on a single row. Decoded words add one or two rolling lines. **Settings → HUD scale** changes the whole control in steps of 50, 55, 60, 70, 80, 90, 100, 120, 150, 175, 200, 250 and 300%. Border resizing and scale are separate. | Float without taking focus from the dictation target. Hiding controls is distinct from Stop. Keep the complete eligible transcript available independently of the caption window. A cue or HUD failure must never gate capture. |
| Lecture | Nominal width 540, with room for longer captions. Playback is the primary source; room mic, keeping transcript and keeping separate audio tracks are distinct options. Captions are useful with both retention options off. | Preserve readable wrapping. Showing playback captions does not imply they or the audio are retained. |
| Position and resize | Drag the move grip, or drag any of the four edges or four corners to resize. On the move grip use arrow keys to move and Shift+arrow keys to resize. Minimum width 260, constrained by available space. | Clamp to the current monitor work area after DPI, monitor, caption-height or mode changes; keep handles reachable. Keep drag and keyboard focus stable as text updates. Respect OS restrictions if a floating surface cannot be provided. |
| Tray | Toolbar tray action tucks the main window away; simulated desktop exposes **Show HUD** and **Restore Utterlane**. Restore focuses workspace. | Use platform tray facilities where available. Hide workspace, hide HUD, Stop and Quit are distinct intentions. Keep the same active take and a discoverable route to the workspace, current result or pending recovery. Do not ship the simulated desktop as native UI. |

### Imports and History

Show each completed import in **History → Imports** as soon as its retained result is ready; a folder does not have to finish first. Give the queue a direct route to that filtered History list. Name the source file and distinguish what was kept: transcript, audio, or both. If neither is retained, keep the immediate result available in the import queue without creating an empty History entry. Recents offers transcripts only.

**Text and audio have independent retention policies.** Retaining text never implies retaining an audio copy. Optional maximum duration and file size apply only to the **audio copy of an imported file**. Either exceeded limit can exclude that copy; neither limit blocks transcription, removes the original file, or excludes live audio from History. In Lecture, the take’s transcript and separate-track choices also apply. Keep playback honest: the interactive specimen uses identified sample audio, not the user’s microphone or a reconstruction of their speech.

In **Settings → Storage & privacy**, text starts on and audio starts off. Each has its own retention window for new entries, initially one hour: 1 or 6 hours, 1, 7, 30 or 90 days, or Forever. When one expires, leave the other accessible; remove the History entry when neither remains. Limits are inclusive maxima in seconds and MB; leaving a limit blank imposes no cap. Page-local History resets on reload.

## Proposed native interruption and recovery guidance

The mockup exercises normal capture, background finishing and delivery with sample data. **The following failure states, copy and actions are design guidance, not approved mockup screens or implemented recovery.** Use the existing status line, panel, button and dialog hierarchy. Capture, recognition, delivery and durable retention each need their own facts; a single “Failed” or “Saved” badge cannot stand for all four.

| Actual situation | What the person should see and be able to do |
| --- | --- |
| Capture active, model cold or failed | “Recording · Loading speech model” or “Recording · Transcription unavailable.” Show Stop and actual input. Preserve audio subject to retention; do not interrupt speech with model selection. Never show “Recording” before input starts. |
| Input disconnected | Persistent source-specific warning. While changing source, identify the gap; show “Recording with laptop microphone” only after capture is verified. If fallback fails, show “Recording stopped”, the last confirmed boundary and surviving work. Offer **Choose microphone** / start a new capture explicitly. A late fallback must not restart a take after Stop or Cancel. |
| Recognition failed after Stop | State the cause and exactly what is available, for example “The speech model did not load. 2:14 of audio is available locally.” Offer **Choose model** directly at model selection (the mockup calls this page **Models**) and **Retry transcription** against this take. Keep committed segments; do not make the person dictate again. |
| Optional stage or delivery failed | Speaker labels unavailable: continue plain transcription. Insertion or Markdown write failed: keep the text, name the failed destination and offer **Copy transcript**, **Save as…**, or choose another destination. Audio archival failure is not a microphone or recognition failure. Report each outcome independently. |
| Disk full, crash or unexpected close | Stop claiming progress at the last confirmed audio/segment boundary. Upon return, show a persistent, identifiable **Interrupted take** with its source/time, available audio duration, committed text and any gap. Offer **Transcribe saved audio**, review/copy committed text, or **Save audio as…** only for material actually present. If nothing is recoverable, say so; never manufacture a blank result or restart the mic automatically. |
| Continue or finish an interrupted recording | When the input and storage are available again, **Resume recording** explicitly starts a new segment of the same take. Mark the interruption in the timeline; do not represent the missing interval as captured speech. **Finish with recovered audio** finalizes only what survived and releases the user while transcription runs. A save-only or discard path must not require a working model. |
| Recovery or finishing in progress | Keep the workspace available. Show stage and measured units (e.g. “80 of 134 seconds transcribed”), remaining work and an estimate only if supported. A repeat click or retry must not queue the same work or deliver duplicate text. Link completion to the take. |
| Retention or dismissal | Off means no secret History entry. Honor the actual audio, transcript, retention and deletion choices; identify temporary material, its lifetime and any resulting recovery limits. Closing a view or choosing **Later** defers attention, not permission to delete. **Discard temporary take…** names exactly what will be lost, defaults to **Keep take**, and never removes unrelated committed results. Explicit discard ends recovery; unexpected interruption preserves permitted temporary work. |

**Review a native implementation against the same journey:** start a take while the model loads → hide the workspace → verify capture remains active and Stop reachable → stop → record another take while the first finishes. Then interrupt recognition or storage and reopen: compare the reported audio/text to what actually survived, exercise a retry or export, and repeat with History disabled and Lecture retention off. Check both themes, keyboard-only operation, increased text size, a narrow window and a removed monitor. A browser specimen is a reference for these checks, not evidence that native recording, tray, persistence or recovery works.
