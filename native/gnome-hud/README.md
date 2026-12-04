# Utterlane HUD for GNOME Shell

**Status: installable extension implementation; native verification deferred.** The same versioned Shell renderer has two explicit package profiles: an app-paired profile for the shared v1 endpoint and a synthetic fixture profile for rehearsals. The desktop app publisher is a separate integration work item. No app or dependency files are modified here.

The target journey is the approved [HUD parity program](../../TODO.md#cross-platform-hud-parity-program): continue typing in an external editor while operating floating controls, observe the same take through Stop tail and finalization, and take keyboard control only when requested. Preserve the workspace, recording, and any working shortcuts when the extension stops. Consult the [HUD design kit](../../docs/design-kit/README.md#recording-hud-and-tray) and the [approved mockup](../../docs/mockup-design/index.html) for the UI, and the [W5 contract](../../TODO.md#shared-app--renderer-contract-proposed-v1-for-w5w7) for the app boundary.

## Architecture

- **Use Shell chrome:** a bounded actor with nonreactive outer container, explicit input targets, and a per-monitor work-area clamp. This puts the view in the running GNOME compositor. An app-owned XDG toplevel does not demonstrate the required stacking and initial focus behavior on GNOME Wayland, and W5's layer-shell helper is a separate target. Avoid a top-bar menu as the primary surface; it would not replace the movable HUD.
- **Keep the app authoritative:** the eventual app projects `Snapshot` and render-ready `Frame` from `hud-core` and the existing progress path. Render only what arrives; no actor-owned cadence, interpolator, estimated processing time, timed reveal animation, or GTK animation preference. The only local timers are one-shot gesture timers. Paint on Shell repaint with the newest frame. The standalone fixture scripts a sequence of state and frame values; its sample envelope and reveal are illustrative, not W1 timing evidence.
- **Local, explicit installation:** the Shell-major list selects specific test targets. It is not a compatibility claim. Package creation does not install or enable the extension or start a publisher. Original source is under [Apache-2.0](../../crates/LICENSE-APACHE), included in the standalone package. The separate GPL-3.0-only Rust executable rule remains unchanged.

## App ↔ renderer wire binding

Production service/interface `io.github.lrq3000.Utterlane.Hud1`, object `/io/github/lrq3000/Utterlane/Hud`, version `1.0`, capability `gnome-shell-hud`. The implementation follows the accepted W5–W7 semantics; the exact tuple and field spellings in [`protocol.js`](utterlane-hud@utterlane.github.io/protocol.js) are the W6 binding to reconcile with the app and W7 before connecting them. The explicit `--fixture` package uses the same methods but watches only `io.github.lrq3000.Utterlane.HudPrototype` and sends `gnome-synthetic-fixture`. A paired package never looks for the fixture. Wire integers use D-Bus `t` for serials and `u` for bounded widths; the GJS renderer rejects counters outside JavaScript's safe integer range. Optional fields are omitted; an empty dictionary in `Read` means no change.

| Method or signal | D-Bus types | Semantics |
| --- | --- | --- |
| `Open` | `uuas → sa{sv}` | Check major, minor and capability; return an opaque session token and initial snapshot. One active renderer; a new authorized Open rotates the token. A provisional token expires after three seconds without the first valid Read or ReportView; commands require confirmation. |
| `Changed` | `s` | Directed to the verified unique peer, with its token only. At most one outstanding notification. |
| `Read` | `stt → a{sv}a{sv}` | Acknowledge and fetch changed snapshot and latest frame by state revision and frame sequence. Apply the snapshot first, reject frames from the wrong presentation generation and obsolete sequences. No content in D-Bus properties or signals. |
| `ReportView` | `sbubbst → ()` | Token, mapped, logical meter width, hover, gesture/menu hold, actual stage keyboard status, and keyboard request serial. Geometry stays local. A mapped dot has zero meter width. |
| `Command` | `sttsa{sv} → s` | Token, increasing request ID, observed capture epoch, fixed opcode and bounded typed args. Respond `accepted`, `stale`, or `unavailable`. `accepted` is dispatch acknowledgment. |
| `Close` | `s → ()` | Explicit detach on disable or endpoint loss. The extension best-effort closes against the last verified unique owner, even when it loses the well-known name. The publisher must independently revoke on name/owner or connection loss; the take remains owned by the app. Agree on the optional `Close` addition with W5/W7, or prove equivalent publisher-side revocation before handling real data. |

`Snapshot` has instance, revision, capture epoch, optional active take, presentation generation, mode, visibility, collapse preference, effective theme and discrete scale, capture stage, independent status and elapsed time, optional caption/speaker/warning, progress kind/fraction/ETA, and desired keyboard state with request serial. `Frame` has generation, frame/meter sequences, at most 192 normalized display columns, reveal and stripe phase. The probe caps caption/speaker/warning at 512 UTF-16 code units each. Keep raw audio, full transcripts, paths and secrets off this interface. `Record` is guarded Start; `Stop` is guarded Stop, not Toggle. Bind the capture epoch at the initiating pointer/touch press for these capture commands; other actions and keyboard activation use the epoch at dispatch. For `KeyboardControl(leave)`, validate the keyboard request `serial` instead, so a capture transition cannot prevent releasing the current request and an old leave cannot release a newer one. Keep only the highest observed request ID and a bounded recent receipt window; evicted IDs remain stale. Offline teardown discards only presentation state. Recents, Settings and Restore use the existing app handlers in production; the fixture replies `unavailable` and the actor indicates the workspace is required. Shipping Recents must still prove the HUD-anchored searchable picker and copy-only route.

**Mutual peer trust gate before real data.** The extension uses one Unix session bus address and no autostart. The paired package queries broker credentials for itself and the current unique owner. It checks matching local UID and a positive PID, hashes that PID's `/proc/<pid>/exe` against the approved executable pin using bounded asynchronous reads, then rechecks credentials and ownership before `Open`. An absent pin, wrong digest, inaccessible procfs or replaced owner leaves the HUD unavailable. The pin must be supplied by a trusted packager from the approved installed executable, never discovered automatically from whoever owns the bus name. Process/package replacement and wrong-session cases need native verification. The separate fixture authorizes `Open` only from the current `org.gnome.Shell` unique owner with matching local UID and a broker-reported PID, then binds calls to sender and token; it carries synthetic data only. The real app must independently attest the expected Shell process and installed/enabled integration within the graphical session and revoke access on disable, owner/connection loss, or failed negotiation. Shell's bus identity cannot distinguish individual extensions in one Shell process. Do not serve real captions until that app-side gate is implemented and proved. Neither path logs payloads or persists captions; stale callbacks cannot remap a retired actor.

## Layout, input and fallback

- **View:** idle dot centered on the control row, rendered-size reveal from the publisher, active Record/Stop, waveform and capture-specific elapsed text, separate measured progress with clipped fill and stripes only on partial measured progress, ETA/Finishing status, and bounded caption, speaker and warning rows. Stop remains Stop through the protected tail; the newest take supersedes earlier presentation. Blue Harmony light/dark palette uses the app's effective theme. The fixture accepts `--dark` and `--lecture`; live System theme switching needs the real publisher. Normal/Lecture start at 400/540 logical units, narrow layouts reflow, scale follows the common ladder, and all eight resize directions are separate from scale. Probe sizing is per-mode in memory; prove persistence and multi-monitor restoration in the shipping arm.
- **Pointer:** Stage event capture exists only while a gesture owns its initiating mouse device or touch sequence. Ordinary interactions request no keyboard focus. A continuous **115 ms hover** reveals; a press cancels pending hover. A short inside tap requests Record; a separate **one-second press-and-hold** reveals and drags with the same pointer. Outside release, cancellation, or movement before a tap threshold cannot trigger Record. Move/resize within usable monitor bounds; never reserve a panel strut. Native hit testing, corner transparency, child picking, fullscreen and outside release are decisive checks.
- **Keyboard:** the visible **Keyboard control** button and the future separate W2 global command reach the same app request. `pending` tracks the latest serial while revealing; probe `focused` means the Shell stage reports an owned descendant, not proof Wayland sends keys there. While active, Tab/Shift+Tab cycle controls, arrows on the grip move, Shift+arrows resize, Menu/Shift+F10 opens the scale menu. Escape closes that menu first, then releases only the HUD's focus. Also release on outside focus loss, Hide, lock/overview, fullscreen change or teardown. If stage focus alone fails to deliver keys, test an explicit Shell modal grab separately; reject it if cleanup or the prior editor/caret witness fails. Do not activate a saved window to force a restoration or retarget paste.
- **Global shortcuts:** keep the existing [app-side portal worker](../../crates/platform-actions/src/linux_portal.rs#L1) independent of Shell rendering. At this base it registers Record/Stop, Notes and Recents; the [Linux adapter](../../crates/platform-actions/src/linux.rs#L74) does not rebind Wayland in-app. The shipping integration consumes W2's fourth editable command and requires a real grant, non-QWERTY layout and one dispatch per press, with the HUD-visible gate only for **Keyboard control**. A denied/unavailable grant may fall back to an explicitly user-configured GNOME binding using a narrow app-owned intent entry point, with only one active registration per command. The probe's `SIGUSR1` injects the post-shortcut app state, not a physical keypress or portal grant.
- **Fallback:** enable subscribes without showing anything until authenticated `Open`; disable and owner loss unmap, clear, remove input and gesture hooks, and release owned focus. Re-enable starts a new session and fetches fresh state. Hide does not disable or stop the app. In the future real app, retain Home/toolbar, existing shortcut routes and tray if actually available; show “Floating controls are unavailable. Recording controls remain in the workspace.” with a specific integration reason when available. The [existing app already contains the generic fallback notice](../../crates/iced-app/src/app.rs#L2587). This probe does not evaluate app discovery, update that notice, or provide a substitute floating window.

## Build the local package

The Python packer uses only the standard library, refuses to overwrite an existing archive, and prints its SHA-256. It creates a flat Shell ZIP with the manifest, renderer modules, profile and license. It does not install anything. Use a new filename in authorized scratch; prepare separate archives for paired and fixture use. Both profiles share the extension UUID, so test them as separate installations.

```sh
python3 -B native/gnome-hud/package_extension.py "$scratch/utterlane-hud-fixture.zip" --fixture
python3 -B native/gnome-hud/package_extension.py "$scratch/utterlane-hud-paired.zip" --publisher-sha256 "$approved_publisher_sha256"
```

Omitting both flags makes an unpaired package that installs but does not open a publisher or display the HUD. A paired package needs an approved publisher implementing the above binding and mutual trust; producing the ZIP alone does not establish that the current desktop app publishes it.

## Native verification matrix

**All listed native cells: DEFERRED to the user's GNOME Wayland VMs.** This Windows host does not run GNOME. These are exact proposed Shell-version witnesses on isolated Linux x86_64 Wayland, extension revision **1**; record actual distro image/build, Mutter, GJS, portal and GNOME backend versions before running. A different patch or distro image gets a new exact evidence row. GNOME X11 belongs to W4; no nested or WSLg run substitutes for an actual session.

| Proposed exact Shell version | A · Install/lifecycle/auth | B · Pointer/presentation | C · Keyboard/focus | D · Portal/fallback | E · Relocated package |
| --- | --- | --- | --- | --- | --- |
| 46.0 | DEFERRED | DEFERRED | DEFERRED | DEFERRED | DEFERRED |
| 48.0 | DEFERRED | DEFERRED | DEFERRED | DEFERRED | DEFERRED |
| 50.0 | DEFERRED | DEFERRED | DEFERRED | DEFERRED | DEFERRED |

Start with one authorized isolated GNOME Wayland session on an existing approved image and tools. First prove A and an external-editor focus witness from C; if the transport or focus fails, record the exact gate rather than expanding version coverage.

1. **A — install/lifecycle/privacy:** fixture first then extension, extension first then fixture; clean enable/disable/re-enable/uninstall, log-out/log-in with prior owner gone, fixture exit mid-recording and restart with the scale menu open. Suppress the Open reply in a controlled run so the probe stays unconfirmed; verify expiry and fresh negotiation with the same Shell process. Attempt `Open` from a plain `gdbus` process and confirm rejection without caption or token. Inspect only synthetic traffic; confirm directed notifications, coalescing under delay, no retained actors/handlers after disable, no raw speech data on the bus, and no unverified owner can subscribe/read/control. Before real-data use, also prove GIO variant handling, the paired app owner/digest checks, installed integration identity in both directions, wrong session/owner/digest rejection, compatible and incompatible v1 handshakes, and explicit revocation without ending the take.
2. **B — pointer/presentation:** external editor with a distinct caret; click dot, check 114/115 ms hover, long hold and drag, quick press/release, outside release/re-entry and touch cancel; start, see waveform/elapsed/caption, Stop twice through 500 ms tail, see measured progress reset and finish, start another take while the previous one is finishing, Hide then Show. Check all eight handles, narrow/normal/Lecture, scale independent from resize, per-mode geometry persistence and monitor restoration, light/dark and live System theme switching with the app, OS motion off, mixed DPI, output removal, reserved desktop bars, stacking, fullscreen and lock. Record frame intervals (median/p95) with `hud-core` output from the app, count hidden paints and idle wakes, and compare text inserted by natural typing into the untouched editor rather than stage focus alone.
3. **C — explicit keyboard:** from that editor enter by the button and by the synthetic request, Tab and activate Stop/Hide, move/resize and open/dismiss the grip menu, then Escape and type to verify actual application and caret. Race Escape with the end of Stop tail and verify the current request leaves; issue a newer enter and verify an older leave cannot undo it. Repeat for focus loss, lock, and reload. Hide while the grip menu is open, show again, and verify it remains closed. For eventual acceptance repeat with the physical global shortcut, not `SIGUSR1`.
4. **D — shortcuts/fallback:** with an integrated candidate only, verify portal grant, denied/conflicting/rebound shortcut and keyboard layout, start/stop once per chord, and fallback with extension absent, disabled, incompatible and lost while a synthetic take is active. Workspace, result and supported shortcuts/tray remain reachable. Check ordinary HUD pointer interaction never changes the editor caret; Run Recents copy/search anchored to the HUD and workspace restore separately.
5. **E — package/relocate:** pack from the exact source, include all local JavaScript modules and the license, record archive SHA-256, inspect ZIP contents, and install from a relocated staging directory in the isolated account only when authorized. Retest A–D against installed bytes and record the exact SHA and artifact hashes; verify no files/caches from the source checkout are needed by the extension.

### Commands for the isolated native run

These are a reproduction recipe, not executed results. Keep the fixture in a supervised foreground terminal. Do not run package install or enable commands on a shared or physical desktop.

```sh
gnome-shell --version
gjs --version
loginctl show-session "$XDG_SESSION_ID" -p Type -p Desktop -p Remote
gdbus introspect --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop
git rev-parse HEAD
```

Build the fixture ZIP above in authorized scratch, then use:

```sh
sha256sum "$scratch/utterlane-hud-fixture.zip"
unzip -l "$scratch/utterlane-hud-fixture.zip"
gnome-extensions install "$scratch/utterlane-hud-fixture.zip"
gnome-extensions enable utterlane-hud@utterlane.github.io
gnome-extensions info utterlane-hud@utterlane.github.io
gjs -m native/gnome-hud/fixture.js
```

Relaunch the foreground fixture with `--dark --lecture` for the other palette/size. In a separate terminal, use the exact PID the fixture printed; it is not the GNOME Shell PID. After the test stop only the fixture, disable the probe and follow the authorized isolated-guest teardown.

```sh
kill -USR1 "$fixture_pid"
kill -HUP "$fixture_pid"
gdbus call --session --dest io.github.lrq3000.Utterlane.HudPrototype --object-path /io/github/lrq3000/Utterlane/Hud --method io.github.lrq3000.Utterlane.Hud1.Open 1 0 "['gnome-synthetic-fixture']"
gnome-extensions disable utterlane-hud@utterlane.github.io
gnome-extensions uninstall utterlane-hud@utterlane.github.io
```

The `gdbus call` must return the fixture's `Unavailable` error. An absent service, launch failure, GJS exception, or extension mismatch is an environment/implementation finding, not the authorization witness. Record the timings, native version/portal packages, exact commands and exits, focus witness, package SHA-256, and hashes of any approved synthetic-only screenshots or logs.

### Portable check

From the repository root, `node --disable-warning=MODULE_TYPELESS_PACKAGE_JSON --test native/gnome-hud/protocol.test.js` runs the state, protocol and admission checks with Node 24. `python -B native/gnome-hud/package.test.py` checks reproducible ZIPs, installs a relocated archive into a disposable simulated XDG directory, then runs the installed entry point and the real HUD and peer methods under Node with GNOME APIs and the bus transport substituted. It checks install/enable/disable/uninstall, repeated enable/disable, re-enable, missing components, stale callbacks, the 115 ms hover threshold separately from the one-second hold, constrained work-area layout, and closing the last pinned publisher after name loss. It does not invoke `gnome-extensions`, modify GNOME settings, or prove GJS, Mutter, GIO or native UI behavior. Syntax-check JavaScript with `node --input-type=module --check` from stdin.
