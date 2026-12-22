"""Windows: python -B crates/iced-app/tests/windows_iced_smoke.py (--self-test | PATH_TO_ICED_EXE).

Requires Python 3.11+, pywin32, Pillow and local Tesseract with English data on PATH. The probe also uses inbox Windows PowerShell/WinForms.
Launches the ordinary binary, never switches the input desktop, and retains each run's isolated workspace, application log, client PNGs and OCR TSVs in the printed scratch directory.
The HUD motion journey records the host's current animation policy without changing it: motion is app-owned, so the native witness must see intermediate widths either way.
"""

import argparse
import base64
from contextlib import contextmanager
import csv
import ctypes
import hashlib
import json
import msvcrt
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import uuid
import zlib

import win32api
import win32con as wc
import win32event
import win32gui
import win32process
import win32service

from owned_window import Driver, assert_private, desktop_name, locate, until
from windows_batch4 import check_batch_four


HOME = "Utterlane · Home"
SETTINGS = "Utterlane · Settings"
HUD = "Utterlane · Floating controls"
RECORDING_SETUP = "Utterlane · Recording setup required"
RECOVERY_SAVE = "Save recovered audio"
TAKE = "gui-recovery"
WORDS = "Amber river meets silver lake"
PROBE_TITLE = "Utterlane Iced harness probe"
PROBE = """
Add-Type -AssemblyName System.Windows.Forms
$form = New-Object Windows.Forms.Form
$form.Text = 'Utterlane Iced harness probe'
$form.ClientSize = New-Object Drawing.Size(460,180)
$form.BackColor = [Drawing.ColorTranslator]::FromHtml('#F1F5FB')
$form.Tag = 'Private probe'
$form.Font = New-Object Drawing.Font('Segoe UI',18)
$form.Add_Paint({param($sender,$e)
  $ink = if ($sender.Tag -eq 'Click received') { [Drawing.Brushes]::White } else { [Drawing.Brushes]::Black }
  $e.Graphics.DrawString($sender.Tag, $sender.Font, $ink, 50, 50)
})
$form.Add_MouseClick({param($sender,$e)
  if ($e.X -ge 45 -and $e.X -lt 220 -and $e.Y -ge 45 -and $e.Y -lt 90) {
    $sender.Tag = 'Click received'
    $sender.BackColor = [Drawing.ColorTranslator]::FromHtml('#0E1727')
    $sender.Refresh()
  }
})
$form.Add_KeyDown({param($sender,$e)
  if ($e.KeyCode -eq 'Escape' -and $sender.Tag -eq 'Click received') {
    $sender.Tag = 'Escape received'
    $sender.BackColor = [Drawing.ColorTranslator]::FromHtml('#F1F5FB')
    $sender.Refresh()
  }
})
[Windows.Forms.Application]::Run($form)
"""


def fixture():
    """Durable capture-store v1 prefix: 20,000 mono samples, a committed text segment, no Stop record."""
    def checked(data):
        return data + struct.pack("<I", zlib.crc32(data))

    def record(kind, data):
        return checked(struct.pack("<BI", kind, len(data)) + data)

    return (checked(struct.pack("<8sIH", b"ULCS16L1", 16000, 1))
            + record(1, b"\x01\x00" * 20000)
            + record(2, struct.pack("<QQ", 0, 16000) + WORDS.encode()))


@contextmanager
def child(args, desktop, directory, log_name):
    assert_private(desktop)
    startup = win32process.STARTUPINFO()
    startup.lpDesktop = desktop
    startup.dwFlags = wc.STARTF_USESTDHANDLES
    with (directory / log_name).open("wb") as log, open(os.devnull, "rb") as null:
        os.set_inheritable(null.fileno(), True)
        os.set_inheritable(log.fileno(), True)
        startup.hStdInput = msvcrt.get_osfhandle(null.fileno())
        startup.hStdOutput = startup.hStdError = msvcrt.get_osfhandle(log.fileno())
        env = dict(os.environ, TEMP=str(directory), TMP=str(directory),
                   PYTHONIOENCODING="utf-8", PYTHONDONTWRITEBYTECODE="1")
        process, thread, pid, _ = win32process.CreateProcess(
            str(args[0]), subprocess.list2cmdline(args), None, None, True,
            subprocess.CREATE_NO_WINDOW, env, str(directory), startup)
        thread.Close()
    try:
        yield process, pid
    finally:
        try:
            if win32event.WaitForSingleObject(process, 0) == win32event.WAIT_TIMEOUT:
                print(f"CLEANUP terminating owned pid={pid}", flush=True)
                win32process.TerminateProcess(process, 2)
                if win32event.WaitForSingleObject(process, 5000) != win32event.WAIT_OBJECT_0:
                    raise RuntimeError(f"Owned process {pid} did not exit")
        finally:
            process.Close()


def drive(name, pid, phase, directory, ocr):
    d = Driver(name, pid, directory, ocr)
    probe = phase == "probe"
    title = PROBE_TITLE if probe else HOME
    hwnd = d.window(title)
    try:
        if phase.endswith("-batch4"):
            return check_batch_four(d, hwnd, directory, phase.removesuffix("-batch4"))
        if probe:
            seen = d.observe(hwnd, title, "probe-before", "light", ["Private probe"])
            d.click(hwnd, title, seen["Private probe"])
            d.observe(hwnd, title, "probe-click", "dark", ["Click received"])
            d.escape(hwnd, title)
            d.observe(hwnd, title, "probe-key", "light", ["Escape received"])
            return

        if phase.endswith("-setup"):
            return check_recording_setup(d, hwnd, phase.removesuffix("-setup"))
        if "-recovery-" in phase:
            theme, _, action = phase.split("-")
            workspace = directory.with_name(phase.replace("-reopen", "-defer")) / "workspace"
            return check_relaunch_recovery(d, hwnd, theme, action, workspace)
        if phase.endswith("-storage"):
            return check_storage(d, hwnd, phase.removesuffix("-storage"))
        if phase.endswith("-quit"):
            return check_quit(d, hwnd, phase.removesuffix("-quit"))
        if phase.endswith("-hud-motion"):
            return check_hud_motion(d, phase.removesuffix("-hud-motion"), directory)
        if "-typing-" in phase:
            theme, _, action = phase.split("-")
            return check_stream_typing(d, hwnd, theme, directory, action == "enable")
        if "-normalize-" in phase:
            theme, _, action = phase.split("-")
            return check_advanced_normalization(d, hwnd, theme, directory, action == "enable")
        if phase.startswith("launch-"):
            if phase.endswith("-on"):
                hud = d.window(HUD)
                d.capture(hud, HUD).save(directory / "hud.png")
            else:
                # Main is visible and the daemon can now complete startup callbacks. Check a bounded quiet period for an unwanted HUD.
                deadline = time.monotonic() + 1.5
                while time.monotonic() < deadline:
                    for window in d.desktop.EnumDesktopWindows():
                        if (win32process.GetWindowThreadProcessId(window)[1] == pid
                                and win32gui.GetWindowText(window) == HUD):
                            raise RuntimeError("HUD was created despite the saved off preference")
                    time.sleep(0.1)
            return

        # Only the displayed committed sentence and frame count witness recognition of this particular journal.
        evidence = ["Home", "Interrupted take", "20000 frames", "16000 Hz", "Engine and Models", WORDS, "Keep for later"]
        seen = d.observe(hwnd, HOME, "home-recovery", phase, [*evidence, "Save audio as"], stable=True)
        d.keyboard_activate(hwnd, HOME, keep_later_action(seen), phase, "keep-for-later")
        seen = d.observe(hwnd, HOME, "home-deferred", phase, ["Review saved recordings"])
        deferred = (directory / "workspace/deferred-takes.json").read_bytes()
        if json.loads(deferred) != [TAKE]:
            raise RuntimeError("UI deferred the notice without persisting the synthetic take ID")
        (directory / "deferred-at-keep.json").write_bytes(deferred)
        print(f"DEFERRED {TAKE} verified in isolated workspace", flush=True)
        d.keyboard_activate(hwnd, HOME, seen["Review saved recordings"], phase, "review-saved")
        seen = d.observe(hwnd, HOME, "home-review", phase, [*evidence, "Discard"])
        # Open the prompt only after Keep/Review has proved persistence. Never traverse the destructive prompt: press Enter only on the visibly pre-focused Keep take.
        d.keyboard_activate(hwnd, HOME, seen["Discard"], phase, "discard-prompt")
        seen = d.observe(hwnd, HOME, "discard-confirmation", phase, ["Keep take", "Discard this take", WORDS])
        d.keyboard_activate(hwnd, HOME, seen["Keep take"], phase, "keep-take", default_focus=True)
        seen = d.observe(hwnd, HOME, "home-after-keep", phase, [*evidence, "Settings"])
        d.keyboard_activate(hwnd, HOME, seen["Settings"], phase, "settings")
        settings = d.window(SETTINGS)
        seen = d.observe(settings, SETTINGS, "settings", phase, ["Appearance", "Theme", phase.capitalize(), "Voice input", "About"])
        d.keyboard_activate(settings, SETTINGS, seen["About"], phase, "settings-about")
        seen = d.observe(settings, SETTINGS, "about", phase, ["Utterlane Desktop", "Version", "GitHub repository", "GPL-3.0-only", "CrispASR", "Models"])
        d.keyboard_activate(settings, SETTINGS, seen["Models"], phase, "settings-models")
        seen = d.observe(settings, SETTINGS, "models", phase, [
            "Speech models", "Parakeet Ultra", "Parakeet Redux", "Choose a quant", "Choose custom speech model",
        ])
        first_action = sorted(seen["Download and enable"], key=lambda point: (point[1], point[0]))[0]
        d.keyboard_activate(settings, SETTINGS, [first_action], phase, "choose-catalog-model")
        d.observe(settings, SETTINGS, "models-download-confirmation", phase, ["Download model?", "Parakeet Ultra", "674 MB", "Cancel"],
                  dimmed=True)
        d.escape(settings, SETTINGS)
        d.observe(settings, SETTINGS, "models-after-cancel", phase, ["Speech models", "No speech model selected", "Choose custom speech model"])
        if (directory / "workspace/models").exists():
            raise RuntimeError("Canceling model acquisition created a managed model store or started a download")
        d.dismiss_on_escape(settings, SETTINGS)
        d.observe(hwnd, HOME, "home-return", phase, evidence)
    finally:
        if win32gui.IsWindow(hwnd):
            if phase.endswith("-batch4"):
                title = win32gui.GetWindowText(hwnd)
                if title not in {HOME, "Utterlane · Imports", "Utterlane · Statistics", "Utterlane · Guide"}:
                    raise RuntimeError(f"Unexpected Batch 4 close target: {title!r}")
            d.post(hwnd, title, wc.WM_CLOSE)
            print(f"POST WM_CLOSE pid={pid} hwnd={hwnd}", flush=True)
        try:
            # Destruction can clear the title before invalidating the handle. Observe the original handle passively; identity checks still precede every input and capture.
            until("Owned main window did not close within eight seconds", lambda: not win32gui.IsWindow(hwnd), timeout=8)
        except TimeoutError:
            try:
                d.capture(hwnd, title).save(directory / "close-pending.png")
            except (RuntimeError, OSError) as exc:
                print(f"Close-time screenshot unavailable: {exc}", flush=True)
            raise


def check_recording_setup(d, home, theme):
    action = "Open Audio routes" if theme == "light" else "Open Storage"
    expected = "Audio routes" if theme == "light" else "History retention"
    evidence = ["Start recording", "QA unavailable"] if theme == "light" else ["Start recording", "requires explicit local storage"]
    seen = d.observe(home, HOME, "home-initial", theme, evidence)
    d.keyboard_activate(home, HOME, seen["Start recording"], theme, "start-with-blocking-prerequisite")
    setup = d.window(RECORDING_SETUP)
    seen = d.observe(setup, RECORDING_SETUP, "setup-initial", theme, ["Recording setup required", action])
    d.keyboard_activate(setup, RECORDING_SETUP, seen[action], theme, "open-setup-settings")
    settings = d.window(SETTINGS)
    d.observe(settings, SETTINGS, "setup-settings", theme, [expected])
    d.dismiss_on_escape(settings, SETTINGS)


def keep_later_action(seen):
    # The retention explanation also uses these words. Only the matching control beside Save is in the action row.
    saves = seen["Save audio as"]
    if len(saves) != 1:
        raise RuntimeError("The recovery Save control is not uniquely identified")
    save_x, save_y = saves[0]
    return [(x, y) for x, y in seen["Keep for later"] if x > save_x and abs(y - save_y) <= 8]


def check_relaunch_recovery(d, home, theme, action, data):
    evidence = ["Interrupted take", "20000 frames", "16000 Hz", WORDS, "Keep for later"]
    journal = data / f"capture-{TAKE}.ulc"
    if journal.read_bytes() != fixture():
        raise RuntimeError("The owned recovery workspace does not contain the exact synthetic take")
    if action == "defer":
        seen = d.observe(home, HOME, "defer-launch", theme, [*evidence, "Save audio as"], stable=True)
        d.keyboard_activate(home, HOME, keep_later_action(seen), theme, "defer-recovery")
        d.observe(home, HOME, "defer-committed", theme, ["Review saved recordings"])
        if json.loads((data / "deferred-takes.json").read_bytes()) != [TAKE]:
            raise RuntimeError("The recovery deferral was not persisted")
    elif action == "reopen":
        seen = d.observe(home, HOME, "relaunch", theme, ["Review saved recordings"], stable=True)
        d.keyboard_activate(home, HOME, seen["Review saved recordings"], theme, "review-after-relaunch")
        seen = d.observe(home, HOME, "relaunch-review", theme, [*evidence, "Save audio as"])
        d.keyboard_activate(home, HOME, seen["Save audio as"], theme, "open-recovery-save")
        dialog = d.window(RECOVERY_SAVE)
        d.post(dialog, RECOVERY_SAVE, wc.WM_CLOSE)
        until("Owned Save dialog did not close", lambda: not win32gui.IsWindow(dialog))
        d.observe(home, HOME, "save-canceled", theme, evidence)
        if list(data.glob("*.wav")) or journal.read_bytes() != fixture():
            raise RuntimeError("Canceling Save changed the recovery source or created output")
    elif action == "discard":
        seen = d.observe(home, HOME, "discard-launch", theme, [*evidence, "Discard"], stable=True)
        d.keyboard_activate(home, HOME, seen["Discard"], theme, "open-discard")
        seen = d.observe(home, HOME, "discard-confirm", theme, ["Keep take", "Discard this take", WORDS])
        d.keyboard_activate(home, HOME, seen["Discard this take"], theme, "confirm-fixture-discard")
        until("Explicit discard did not retire the synthetic journal", lambda: not journal.exists())
        d.observe(home, HOME, "discard-complete", theme, ["Start recording"])


def check_storage(d, home, theme):
    seen = d.observe(home, HOME, "home-initial", theme, ["Settings"])
    d.keyboard_activate(home, HOME, seen["Settings"], theme, "open-settings")
    settings = d.window(SETTINGS)
    seen = d.observe(settings, SETTINGS, "settings-general", theme, ["Storage", "Appearance"])
    d.keyboard_activate(settings, SETTINGS, seen["Storage"], theme, "open-storage")
    d.observe(settings, SETTINGS, "settings-storage", theme, [
        "History retention", "7 days", "WAV", "Compress retained live audio", "New recordings only",
    ])
    d.dismiss_on_escape(settings, SETTINGS)


def check_stream_typing(d, home, theme, directory, enabled):
    seen = d.observe(home, HOME, "home-initial", theme, ["Settings"])
    d.keyboard_activate(home, HOME, seen["Settings"], theme, "open-settings")
    settings = d.window(SETTINGS)
    path = directory / "workspace/settings.json"
    assert json.loads(path.read_text(encoding="utf-8")).get("stream_typing", False) is not enabled
    label = "Type while recording"
    seen = d.observe(settings, SETTINGS, "typing-control", theme, ["Voice input", label])
    d.keyboard_activate(settings, SETTINGS, seen[label], theme, "toggle-typing")
    until(f"Type while recording did not persist {enabled}",
          lambda: json.loads(path.read_text(encoding="utf-8")).get("stream_typing", False) is enabled)
    d.dismiss_on_escape(settings, SETTINGS)


def check_advanced_normalization(d, home, theme, directory, enabled):
    seen = d.observe(home, HOME, "home-initial", theme, ["Settings"], stable=True)
    d.keyboard_activate(home, HOME, seen["Settings"], theme, "open-settings")
    settings = d.window(SETTINGS)
    seen = d.observe(settings, SETTINGS, "advanced-navigation", theme, ["Advanced"])
    d.keyboard_activate(settings, SETTINGS, seen["Advanced"], theme, "open-advanced")
    path = directory / "workspace/settings.json"
    label = "Pre-normalize to 16 kHz"
    seen = d.observe(settings, SETTINGS, "advanced-control", theme, ["Live recognition audio", label])
    width = d.observation[2].width
    for evidence in directory.glob("advanced-control.psm*.tsv"):
        with evidence.open(encoding="utf-8", newline="") as ocr:
            words = [row for row in csv.DictReader(ocr, delimiter="\t") if row["level"] == "5"]
        for phrase in (f"{label} On", f"{label} Off", "Experimental"):
            assert not locate(words, phrase, width), f"{phrase!r} should not appear in the visible Advanced settings"
    assert json.loads(path.read_text(encoding="utf-8")).get("pre_normalize_live_audio", False) is not enabled
    d.keyboard_activate(settings, SETTINGS, seen[label], theme, "toggle-normalization", min_ring_distance=5)
    until(f"Pre-normalize to 16 kHz did not persist {enabled}",
          lambda: json.loads(path.read_text(encoding="utf-8")).get("pre_normalize_live_audio", False) is enabled)
    d.key(settings, SETTINGS, wc.VK_TAB)
    d.observe(settings, SETTINGS, "normalization-info", theme, [
        "Experimental", "one-sixth", "decoding", "saved",
    ])
    d.dismiss_on_escape(settings, SETTINGS)


def check_quit(d, home, theme):
    # Find the logoff icon relative to its persistent footer label, then verify
    # that this exact point opens the named confirmation rather than exiting.
    # The controller's initial options can reflow Home after its first frame.
    # Establish readiness before starting keyboard traversal.
    seen = d.observe(home, HOME, "quit-sidebar", theme, ["Local workspace", "default microphone"])
    local = seen["Local workspace"]
    x, y = local[0]
    dpi = ctypes.windll.user32.GetDpiForWindow(home) / 96
    quit_button = [(round(194 * dpi), y)]
    if not 0 < quit_button[0][0] - x < 125 * dpi:
        raise RuntimeError("Quit icon would not be immediately right of Local workspace")
    ink = (21, 38, 63) if theme == "light" else (233, 239, 252)
    focused = d.keyboard_activate(home, HOME, quit_button, theme, "sidebar-logoff", half_width=4, glyph_ink=ink)
    quit_x, quit_y = quit_button[0]
    margin = round(26 * dpi)
    icon_box = (quit_x - margin, quit_y - margin, quit_x + margin, quit_y + margin)
    focused_icon = focused.crop(icon_box).tobytes()

    def observe_return(stage):
        d.observe(home, HOME, stage, theme, ["Local workspace"])

        def restored_focus():
            image = d.capture(home, HOME)
            return image if image.size == focused.size and image.crop(icon_box).tobytes() == focused_icon else None

        restored = until("Focus did not return to the sidebar Quit action", restored_focus)
        restored.save(d.artifacts / f"{stage}-focused.png")

    title = "Quit Utterlane"
    dialog = d.window(title)
    # The window title is verified independently. The prompt title and the destructive button repeat the same words, so they are not a unique OCR target.
    d.observe(dialog, title, "quit-confirmation", theme, ["active recording", "Recoverable audio"])
    image = d.observation[2]
    scale = image.width / 460
    pixel = lambda x, y: image.getpixel((round(x * scale), round(y * scale)))
    primary = (21, 94, 204) if theme == "light" else (164, 199, 255)
    danger = (179, 38, 30) if theme == "light" else (242, 184, 181)
    if not any(pixel(55, y) == primary for y in range(116, 128)):
        raise RuntimeError("The safe Cancel action did not receive initial focus")
    if pixel(108, 133) != danger:
        raise RuntimeError("Could not identify the destructive action below the prompt")
    if theme == "light":
        d.dismiss_on_escape(dialog, title)
        # A Tab would move away from the restored action. Activate only after observing the same focus ring.
        observe_return("quit-cancelled")
        d.key(home, HOME, wc.VK_RETURN)
        dialog = d.window(title)
        d.observe(dialog, title, "quit-keyboard-cancel", theme, ["active recording", "Recoverable audio"])
        image = d.observation[2]
        scale = image.width / 460
        if not any(pixel(55, y) == primary for y in range(116, 128)):
            raise RuntimeError("Cancel lost initial focus on the second Quit prompt")
        # A non-input desktop cannot always deliver pointer capture. Activate the independently observed safe default, whose key-down closes the window.
        scan = win32api.MapVirtualKey(wc.VK_RETURN, 0) << 16
        d.post(dialog, title, wc.WM_KEYDOWN, wc.VK_RETURN, scan | 1)
        until("Cancel did not close the Quit prompt", lambda: not win32gui.IsWindow(dialog))
        observe_return("quit-cancel-button-returned")
        d.key(home, HOME, wc.VK_RETURN)
        dialog = d.window(title)
        d.observe(dialog, title, "quit-window-close", theme, ["active recording", "Recoverable audio"])
        d.post(dialog, title, wc.WM_CLOSE)
        until("Closing the Quit prompt did not cancel", lambda: not win32gui.IsWindow(dialog))
        observe_return("quit-window-close-returned")
    else:
        d.keyboard_activate(dialog, title, [(round(153 * scale), round(137 * scale))], theme, "confirm-quit")
        until("Confirmed Quit did not close the workspace", lambda: not win32gui.IsWindow(home), timeout=8)


def check_hud_motion(d, theme, directory):
    hud = d.window(HUD)
    dpi = ctypes.windll.user32.GetDpiForWindow(hud) / 96
    small, large = round(60 * dpi), round(300 * dpi)
    # Record, never change, the host's animation policy. Desktop motion is app-owned, so a host
    # with animations disabled is the strongest native witness rather than a reason to skip.
    enabled = ctypes.c_int(0)
    if not ctypes.windll.user32.SystemParametersInfoW(0x1042, 0, ctypes.byref(enabled), 0):
        raise ctypes.WinError()

    def width():
        return win32gui.GetClientRect(hud)[2]

    def watch_resize(wanted, direction):
        deadline = time.monotonic() + 4
        started = time.monotonic()
        samples = []
        while time.monotonic() < deadline:
            w = width()
            samples.append((round((time.monotonic() - started) * 1000, 1), w))
            if wanted(w):
                break
            time.sleep(0.004)
        else:
            raise RuntimeError(f"HUD did not settle {direction} after widths {samples}")
        widths = [w for _, w in samples]
        (directory / f"{direction}-samples.json").write_bytes(
            (json.dumps({"theme": theme, "direction": direction, "samples": samples}, indent=2) + "\n").encode()
        )
        intermediate = [w for w in widths if small < w < large]
        assert len(intermediate) >= 3, (
            "HUD skipped its animation", direction, theme, bool(enabled.value), widths
        )
        first_motion = next((t for t, w in samples if w != widths[0]), samples[-1][0])
        settle = round(samples[-1][0] - first_motion, 1)
        assert settle <= 250, ("HUD animation was too slow", direction, theme, settle, samples)
        # The native window can resize in coarse steps, so do not require a per-poll pixel bound.
        # A full skip is already rejected by the three-intermediate-width requirement; require the
        # visible sequence to move toward its target instead of oscillating.
        collapsing = widths[0] > widths[-1]
        for before, after in zip(widths, widths[1:]):
            if collapsing:
                assert after <= before + 16, ("HUD reversed while collapsing", theme, samples)
            else:
                assert after >= before - 16, ("HUD reversed while revealing", theme, samples)
        return {
            "direction": direction,
            "samples_ms_width": samples,
            "intermediate_samples": len(intermediate),
            "settle_ms": settle,
        }

    dot_px, expanded_px = round(44 * dpi), round(400 * dpi)
    pre_reveal = None
    if width() <= small:
        # A future default could start collapsed. Reveal once so both directions are measured.
        d.key(hud, HUD, wc.VK_TAB)
        pre_reveal = watch_resize(lambda w: w >= expanded_px, "pre-reveal")

    collapsed = watch_resize(lambda w: w == dot_px, "collapse")
    def painted_dot():
        # HWND resize and Tiny-Skia presentation are separate; wait for the dot frame after checking the resize timing.
        image = d.capture(hud, HUD)
        image.save(directory / "dot.png")
        centre = image.getpixel((image.width // 2, image.height // 2))[:3]
        if image.width == dot_px and all(abs(actual - expected) <= 3 for actual, expected in zip(centre, (0x23, 0x87, 0x63))):
            return image

    dot = until("The collapsed HUD did not paint its idle green dot", painted_dot, timeout=3)
    # The idle dot is #238763. Sample the fill at the client centre so the native colour is
    # witnessed independently of OCR and of the test-only preference seed.
    centre = dot.getpixel((dot.width // 2, dot.height // 2))[:3]
    # The window is on a non-input desktop; its true pointer cannot enter or hold a pressed input. Use the existing keyboard reveal for the native animation witness.
    d.key(hud, HUD, wc.VK_TAB)
    expanded = watch_resize(lambda w: w >= expanded_px, "reveal")
    d.capture(hud, HUD).save(directory / "expanded.png")
    timing = {
        "theme": theme,
        "os_animation": bool(enabled.value),
        "dpi": dpi,
        "dot_px": dot_px,
        "expanded_px": expanded_px,
        "dot_centre_rgb": list(centre),
        "pre_reveal": pre_reveal,
        "collapse": collapsed,
        "reveal": expanded,
    }
    (directory / "timing.json").write_bytes((json.dumps(timing, indent=2) + "\n").encode())
    print(
        f"HUD widths theme={theme} os_animation={bool(enabled.value)} "
        f"collapse={sorted({w for _, w in collapsed['samples_ms_width']})} "
        f"reveal={sorted({w for _, w in expanded['samples_ms_width']})}",
        flush=True,
    )
    print(
        f"HUD timing theme={theme} collapse_settle_ms={collapsed['settle_ms']} "
        f"reveal_settle_ms={expanded['settle_ms']} "
        f"intermediate={collapsed['intermediate_samples']}/{expanded['intermediate_samples']}",
        flush=True,
    )


def run_phase(exe, ocr, desktop, scratch, phase):
    directory = scratch / phase
    directory.mkdir()
    if phase == "probe":
        shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        encoded = base64.b64encode(PROBE.encode("utf-16le")).decode()
        command = [shell, "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded]
    elif phase.startswith("launch-"):
        data = directory / "workspace"
        data.mkdir()
        (data / "settings.json").write_text(json.dumps({
            "onboarding_complete": True, "keep_history": False, "keep_audio": False,
        }), encoding="utf-8")
        preferences = {
            "appearance": "dark" if phase in ("launch-normal-off", "launch-login-on") else "light",
            "collapse_hud": False,
        }
        if phase.endswith("-off"):
            preferences["open_hud_at_launch"] = False
        (data / "ui-preferences.json").write_text(json.dumps(preferences), encoding="utf-8")
        command = [exe, "--data-dir", data, "--no-shortcuts", "--no-tray"]
        if phase.startswith("launch-login-"):
            command.append("--startup")
    elif phase.endswith(("-storage", "-quit", "-batch4")) or "-typing-" in phase or "-normalize-" in phase:
        data = directory / "workspace"
        data.mkdir()
        # A pre-existing partial settings file uses legacy defaults. Seed a saved copy of the current retention choices, without opting into compression.
        settings = {
            "onboarding_complete": True, "keep_history": True, "text_retention": "ThirtyDays",
            "keep_audio": True, "audio_retention": "SevenDays", "audio_format": "Wav",
        }
        if phase.endswith("-batch4"):
            settings.update(keep_history=False, keep_audio=False, auto_hud=False, start_cue=False,
                            microphone="QA unavailable " + uuid.uuid4().hex[:8])
        if phase.endswith("-typing-disable"):
            settings["stream_typing"] = True
        if phase.endswith("-normalize-disable"):
            settings["pre_normalize_live_audio"] = True
        (data / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        (data / "ui-preferences.json").write_text(json.dumps({
            "appearance": phase.split("-", 1)[0], "open_hud_at_launch": False,
        }), encoding="utf-8")
        command = [exe, "--data-dir", data, "--no-shortcuts", "--no-tray"]
    elif phase.endswith(("-setup", "-hud-motion")):
        data = directory / "workspace"
        data.mkdir()
        theme = phase.split("-")[0]
        settings = {
            "onboarding_complete": True, "keep_history": theme == "light" or phase.endswith("-hud-motion"), "keep_audio": False,
            "auto_hud": False, "start_cue": False,
            # Defense in depth: no capture route can resolve to a real input, even if the preflight regresses.
            "microphone": "QA unavailable " + uuid.uuid4().hex[:8],
            "engine": str(data / "missing-crispasr.exe"),
        }
        if theme == "dark":
            model = data / "fixture.gguf"
            model.write_bytes(b"this file must not be loaded")
            settings["model"] = str(model)
        (data / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
        preferences = {"appearance": theme}
        if phase.endswith("-hud-motion"):
            preferences["animate_hud"] = theme == "light"
        (data / "ui-preferences.json").write_text(json.dumps(preferences), encoding="utf-8")
        command = [exe, "--data-dir", data, "--no-shortcuts", "--no-tray"]
    elif phase.endswith("-recovery-reopen"):
        # A separate ordinary process reads exactly the directory left by the earlier UI deferral.
        data = scratch / phase.replace("-reopen", "-defer") / "workspace"
        if not (data / "deferred-takes.json").is_file():
            raise RuntimeError("The previous smoke phase did not complete deferral")
        command = [exe, "--data-dir", data, "--no-shortcuts", "--no-tray"]
    else:
        data = directory / "workspace"
        data.mkdir()
        journal = data / f"capture-{TAKE}.ulc"
        original = fixture()
        journal.write_bytes(original)
        # With both retention switches off, this workspace can recover the fixture without scanning for input devices.
        (data / "settings.json").write_text(json.dumps({
            "onboarding_complete": True, "keep_history": False, "keep_audio": False, "auto_hud": False, "start_cue": False,
        }), encoding="utf-8")
        (data / "ui-preferences.json").write_text(json.dumps({"appearance": phase.split("-", 1)[0]}), encoding="utf-8")
        command = [exe, "--data-dir", data, "--no-shortcuts", "--no-tray"]
    with child(command, desktop, directory, "application.log") as (app, pid):
        actual = win32process.GetModuleFileNameEx(app, 0)
        if not os.path.samefile(actual, command[0]):
            raise RuntimeError(f"Unexpected process image: {actual}")
        driver = [sys.executable, "-B", Path(__file__).resolve(), "--drive", desktop, str(pid), phase, directory, ocr]
        with child(driver, desktop, directory, "driver.log") as (process, _):
            # PrintWindow is synchronous; bound the driver from a separate process even if the renderer hangs.
            # At 200% DPI, OCR and traversal alone exceeded 100 s before reaching Settings. The outer watchdog covers the whole journey; the individual focus, activation and ordinary-close deadlines remain unchanged.
            result = win32event.WaitForSingleObject(process, 30000 if phase == "probe" else 240000)
            print((directory / "driver.log").read_text(encoding="utf-8", errors="replace"), end="", flush=True)
            driver_ok = result == win32event.WAIT_OBJECT_0 and win32process.GetExitCodeProcess(process) == 0
        if win32event.WaitForSingleObject(app, 8000) != win32event.WAIT_OBJECT_0 or win32process.GetExitCodeProcess(app) != 0:
            raise RuntimeError(f"{phase}: no clean application exit; inspect {directory}")
        print(f"CLOSE pid={pid} exit=0", flush=True)
        if not driver_ok:
            raise RuntimeError(f"{phase}: driver failed; inspect {directory}")
    if phase.endswith(("-setup", "-hud-motion", "-batch4")):
        if list(data.glob("capture-*")) or any((data / "transcription-jobs").glob("*/job.json")):
            raise RuntimeError("Blocked recording produced a capture journal or speech job")
        if phase.endswith("-batch4") and (
            json.loads((data / "settings.json").read_text(encoding="utf-8")).get("model")
            or any(p.is_file() for p in (data / "models").rglob("*"))
        ):
            raise RuntimeError("Declining model setup changed the speech selection or created model files")
        print("No capture journal or speech job was created", flush=True)
    elif "-recovery-" in phase:
        journal = data / f"capture-{TAKE}.ulc"
        if phase.endswith("-discard"):
            if journal.exists():
                raise RuntimeError("Discard left behind the disposable recovery take")
        elif journal.read_bytes() != fixture():
            raise RuntimeError("Deferral or ordinary relaunch changed the committed prefix")
        if any((data / "transcription-jobs").glob("*/job.json")):
            raise RuntimeError("Recovery without a model created a speech job")
    elif (
        phase != "probe"
        and not phase.startswith("launch-")
        and not phase.endswith(("-storage", "-quit"))
        and "-typing-" not in phase
        and "-normalize-" not in phase
    ):
        # Reviewing an item may take it out of the deferred set. Check persistence immediately after the defer action (in the driver) and check source integrity after ordinary close here.
        if journal.read_bytes() != original:
            raise RuntimeError(f"{phase}: interrupted PCM or committed transcript changed")
        print(f"JOURNAL {journal.name} sha256={hashlib.sha256(original).hexdigest()} unchanged", flush=True)
    print(f"PASS {phase}", flush=True)


def main():
    if sys.argv[1:2] == ["--drive"]:
        _, _, name, pid, phase, directory, ocr = sys.argv
        return drive(name, int(pid), phase, Path(directory), ocr)
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--self-test", action="store_true", help="exercise isolation, pixel capture, OCR, targeted click and close on an owned WinForms probe")
    mode.add_argument("exe", nargs="?", type=Path)
    journey = parser.add_mutually_exclusive_group()
    journey.add_argument("--recording-setup", action="store_true", help="exercise the Audio routes and Storage setup dialogs without opening an input")
    journey.add_argument("--relaunch-recovery", action="store_true", help="start from a committed synthetic journal; verify defer, ordinary relaunch, canceled Save and separate discard")
    journey.add_argument("--launch", action="store_true", help="verify normal and login launch with the default/disabled HUD and the no-tray workspace fallback")
    journey.add_argument("--storage-retention", action="store_true", help="verify the qualified M4A option and default WAV policy in both themes")
    journey.add_argument("--quit", action="store_true", help="verify the sidebar quit prompt, cancellation and confirmed exit in both themes")
    journey.add_argument("--hud-motion", action="store_true", help="verify native HUD collapse and keyboard reveal in both themes with the retired animation preference at either value; records but does not change the host animation policy")
    journey.add_argument("--batch4", action="store_true", help="verify keyboard workspace skip, Statistics, guide-to-Models return, pre-transfer cancellation and breakpoints in both themes")
    journey.add_argument("--stream-typing", action="store_true", help="verify that the live-typing option starts off and can be toggled in both themes")
    journey.add_argument("--advanced-normalization", action="store_true", help="verify the Advanced normalization control in both themes")
    args = parser.parse_args()
    if args.self_test and any((args.recording_setup, args.relaunch_recovery, args.launch, args.storage_retention, args.quit, args.hud_motion, args.batch4, args.stream_typing, args.advanced_normalization)):
        parser.error("this journey needs an app executable")
    exe = args.exe.resolve() if args.exe else None
    if exe and not exe.is_file():
        parser.error(f"missing Iced executable: {exe}")
    ocr = shutil.which("tesseract")
    if not ocr:
        parser.error("Tesseract with English data is required on PATH for pixel evidence")
    preferred = Path(os.environ["LOCALAPPDATA"]) / "Temp/opencode"
    scratch = Path(tempfile.mkdtemp(prefix="utterlane-iced-", dir=preferred if preferred.is_dir() else None))
    name = "UtterlaneIcedQA-" + uuid.uuid4().hex
    if exe:
        with exe.open("rb") as candidate:
            digest = hashlib.file_digest(candidate, "sha256").hexdigest()
        provenance = {"exe": str(exe), "sha256": digest, "desktop": name, "ocr": ocr}
        (scratch / "candidate.json").write_text(json.dumps(provenance, indent=2), encoding="utf-8")
        print(f"CANDIDATE {exe} sha256={digest}", flush=True)
    rights = wc.DESKTOP_CREATEWINDOW | wc.DESKTOP_ENUMERATE | wc.DESKTOP_READOBJECTS | wc.DESKTOP_WRITEOBJECTS
    desktop = win32service.CreateDesktop(name, 0, rights, None)
    try:
        if desktop_name(desktop) != name:
            raise RuntimeError("Private desktop identity mismatch")
        assert_private(name)
        print(f"PRIVATE desktop={name} scratch={scratch}", flush=True)
        failures = []
        phases = ["probe"] if args.self_test else ["light", "dark"]
        if args.recording_setup:
            phases = ["light-setup", "dark-setup"]
        if args.relaunch_recovery:
            phases = ["light-recovery-defer", "light-recovery-reopen", "dark-recovery-discard"]
        if args.launch:
            phases = [f"launch-{kind}-{hud}" for kind in ("normal", "login") for hud in ("on", "off")]
        if args.storage_retention:
            phases = ["light-storage", "dark-storage"]
        if args.quit:
            phases = ["light-quit", "dark-quit"]
        if args.hud_motion:
            phases = ["light-hud-motion", "dark-hud-motion"]
        if args.batch4:
            phases = ["light-batch4", "dark-batch4"]
        if args.stream_typing:
            # Start each action with fresh keyboard focus, so an already focused control cannot satisfy the pixel-difference oracle.
            phases = [f"{theme}-typing-{action}" for theme in ("light", "dark") for action in ("enable", "disable")]
        if args.advanced_normalization:
            phases = [f"{theme}-normalize-{action}" for theme in ("light", "dark") for action in ("enable", "disable")]
        for phase in phases:
            try:
                run_phase(exe, ocr, name, scratch, phase)
            except RuntimeError as exc:
                failures.append(str(exc))
        if failures:
            raise RuntimeError("\n".join(failures))
    finally:
        desktop.CloseDesktop()


if __name__ == "__main__":
    main()
