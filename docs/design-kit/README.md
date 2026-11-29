# Utterlane Desktop design kit

Open the [offline specimen](specimen.html) in a browser. Its first section is the **approved working mockup**, embedded unchanged; its second is a **proposed native recovery treatment** using the same stylesheet. Use the first for visual comparison and the second to review what a person can do when something fails. Neither captures audio, runs a model, or proves OS integration. Keep this directory beside `mockup-design` when using it offline.

## Where to look first

| Question | Local source of truth |
| --- | --- |
| What does the workspace look like at this window size and system theme? | [Open Home at full window size](../mockup-design/index.html). The [shell](../mockup-design/index.html) supplies navigation, workspace, tray preview, modal and status regions; [studio.css](../mockup-design/studio.css) supplies their geometry and appearance. |
| Which marks, colors and composition actually appear on Home? | [app.js](../mockup-design/app.js): `modeStyles`, `mark`, `icon`, `landscape`, `home`, `go`. Use `modeStyles` for mode badges: the `profiles` fallback colors in `studio.js` are not what the running shell paints. |
| What happens to recording controls, captions, queued takes and results? | [studio.js](../mockup-design/studio.js): `start`, `stop`, `settle`, `routing`, `renderCapture`, `ensureHUD`, `drawHUD`, `positionHUD`. Durations, sample transcripts, waveform and destinations are simulated. |
| How do inputs, settings and model selection work? | [Settings](../mockup-design/index.html#Settings), [Models](../mockup-design/index.html#Models) and [settings.js](../mockup-design/settings.js): `selectField`, `checkbox`, `editor`, `saveRule`, `modelPage`. |
| What must survive an interruption? | [Core values](../../CORE_VALUES.md), especially §§1–5. They establish product requirements; the recovery copy and arrangements below are proposed implementations. |

## Approved visual baseline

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

| CSS role | Light | System dark |
| --- | --- | --- |
| `--bg` / `--paper` — workspace / panel | `#f7f9fc` / `#fff` | `#151c27` / `#1d2836` |
| `--ink` / `--muted` — text / supporting text | `#17263c` / `#526479` | `#e3ebf8` / `#adbbcc` |
| `--line` — separators and panel outline | `#dbe3eb` | `#334458` |
| `--blue` / `--blue-tint` — accent / soft selection | `#185dba` / `#e6f0ff` | `#3779d1` / `#263e5b` |
| Primary button fill / link text (component overrides matter) | `#185dba` / `#185dba` | `#2465b6` / `#94c9ff` |
| Sidebar / toolbar | `#edf1f6` / `#ffffffc7` | `#1a2432` / `#18212e` |

Follow system light/dark changes live. The hero stays dark in both schemes: 105° gradient `#172d50` at 10%, `#16375f` at 53%, then `#176197`, with a light Record button. The sound landscape is decoration, not a live input meter. Mode icon foreground/background pairs in light mode: Dictation `#2369b6/#e3efff`, Notes `#95601b/#fbefd8`, Meeting `#7852a3/#f0e9fa`, Lecture `#207a72/#e0f2ec`, Agentic `#965071/#fae8f0`. In dark, `.symbol` mixes the tone with white (47%) for the glyph and with `#15202e` (40% tone) for the well. Keep the text label: mode color is identity, not severity. Use local wordmarks appropriate to theme or the short mark on the rail. `app.js:icon` draws rounded strokes of 1.65 on a 24-unit canvas; normal icons render at 18, nav icons 17, HUD icons 15.

### Control recipes

| Control | Appearance and behavior to carry over |
| --- | --- |
| Record and commands | `.record` is the strongest action on the dark hero (mic → stop square; Start recording → Stop recording). `.btn.primary` is the blue action on paper. `.btn` is secondary, 9×13 vertical/horizontal padding, 8 gap, 8 radius and a 1-unit border. `.slim` is 6×10. Use `.linkbtn` for navigation. Icons without visible labels need an accessible name and tooltip. |
| Selection and command states | Current nav has a filled, outlined surface and stronger type. Selected mode adds a dot and tinted outline; expose selected/current programmatically. Hover changes the surface/border; a pressed button shifts down 1. Disabled is 55% opacity and inoperable, not just dim. Disable mode changes during a take; Stop remains reachable. |
| Fields | `.field` places a persistent label above the control. Text inputs, selects and textareas have 8×10 padding, 7 radius, 14 type; textarea minimum height 72. Checkboxes/radios use the accent. In the vocabulary editor a failed save retains the draft, explains the problem inline and focuses the invalid field. Preserve value, focus and caret as background status changes. |
| Dialog and feedback | `dialog`: cap width at 580 or window width minus 30, height at 86% of viewport, scroll body; 22 padding, 17 radius, named title and Close. Use native modal focus containment and restore the invoking control on close. A polite toast (3.2 s in the mockup) suits a transient acknowledgment, never the only route to a recoverable take. |
| Keyboard and accessibility | Baseline focus: 3-unit `#2c8de8` outline, offset 3. The shell provides Skip to workspace, named rail actions, focus on navigated content, and Escape for the drawer. Native guidance: preserve tab order through reflow, honor OS high-contrast focus/text and reduced motion, and expose status as text rather than color or animation alone. Announce changes of stage, not each meter update. |

**Settings and onboarding:** Use the same titled panels, stacked labeled controls, short descriptions and secondary navigation as [Settings](../mockup-design/index.html#Settings). The [Getting started guide](../mockup-design/index.html#Getting%20started) groups steps as Discover → Make it yours → Try it out, shows phase and step count, and offers Back, Leave guide and a file-only route. In native onboarding, request access when its feature is used; importing a file must not depend on microphone, global shortcut, speaker labels or folder monitoring setup.

### Recording, HUD and tray

Start from Home, the HUD or the recording shortcut; use the same take and state on each surface. The mockup bindings, **while the page is focused**, are Alt+Shift+F8 for Record/Stop, Alt+Shift+F9 for Notes and Alt+Shift+F10 for Recents. After Stop a take may finish in the background while the next starts. For overlapping dictation the mockup offers **Append to take N** or **Keep separate**; defer the choice without blocking capture or reversing spoken order. Completion leads to the specific result, in History only when retention permits.

| Surface | Approved specimen | Native translation |
| --- | --- | --- |
| Compact HUD | Default 350 wide, `.panel` with 12 padding. Move grip → Record/Stop → mode → decorative wave → Recents → resize → Hide. Caption 13; route/cue 11. | Float without taking focus from the dictation target. Hiding controls is not Stop. Expose equivalent named, keyboard-operable move/resize actions. A cue or HUD failure must never gate capture. |
| Lecture | Separate width, initially 510; live captions 18/1.4. Playback is the primary source; room mic, keeping transcript and keeping separate audio tracks are distinct options. Captions are useful with both retention options off. | Preserve readable line wrapping and the controls when captions grow; a wide overlay is not a larger main window. Do not imply that displayed captions or playback are being retained. |
| Position and resize | Initial normalized position `(0.5, 0.94)` across available travel. Drag move/resize grips; arrow keys move in 12-unit steps, Left/Right resize. Each mode family keeps its own width; minimum 260 unless available width is smaller. Bounds are the visible workspace or simulated desktop. | Clamp to the current monitor work area after DPI, monitor, caption-height or mode changes; keep handles reachable. Keep the drag and keyboard focus stable as text updates. Respect OS restrictions if a floating surface cannot be provided. |
| Tray | Toolbar tray action tucks the main window away; simulated desktop exposes **Show HUD** and **Restore Utterlane**. Restore focuses workspace. | Use platform tray facilities where available. Hide workspace, hide HUD, Stop and Quit are distinct intentions. Keep the same active take and a discoverable route to the workspace, current result or pending recovery. Do not ship the simulated desktop as native UI. |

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
