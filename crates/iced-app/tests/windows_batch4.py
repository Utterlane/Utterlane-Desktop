"""Batch 4 witness on the smoke driver's owned, non-input Windows desktop."""

import base64
import ctypes
import os
from pathlib import Path
import subprocess

import win32con as wc
import win32gui as gui

from owned_window import until


def snapshot_uia(driver, hwnd, title, output):
    """Record the same-desktop UIA tree as diagnostic evidence, not as an accessibility pass."""
    driver.verify(hwnd, title)
    script = f"""
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{hwnd})
if ($root.Current.ProcessId -ne {driver.pid}) {{ throw 'UIA root PID mismatch' }}
function Walk($walker, $element, [int]$depth) {{
    if ($depth -gt 6 -or $script:count -ge 128) {{ return }}
    $script:count++
    $current = $element.Current
    [pscustomobject]@{{
        depth = $depth; name = $current.Name; role = $current.ControlType.ProgrammaticName
        class = $current.ClassName; keyboardFocusable = $current.IsKeyboardFocusable
        patterns = @($element.GetSupportedPatterns() | ForEach-Object {{ $_.ProgrammaticName }})
    }}
    $child = $walker.GetFirstChild($element)
    while ($null -ne $child -and $script:count -lt 128) {{
        Walk $walker $child ($depth + 1)
        $child = $walker.GetNextSibling($child)
    }}
}}
$script:count = 0
$raw = @(Walk ([System.Windows.Automation.TreeWalker]::RawViewWalker) $root 0)
$script:count = 0
$control = @(Walk ([System.Windows.Automation.TreeWalker]::ControlViewWalker) $root 0)
ConvertTo-Json -Depth 6 -InputObject @{{ processId = {driver.pid}; hwnd = {hwnd}; raw = $raw; control = $control }}
"""
    encoded = base64.b64encode(script.encode("utf-16le")).decode("ascii")
    shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    try:
        result = subprocess.run(
            [shell, "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
            timeout=15, capture_output=True, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        if result.returncode == 0:
            output.write_bytes(result.stdout)
        if result.stderr:
            output.with_suffix(".stderr.log").write_bytes(result.stderr)
        print(f"UIA observation exit={result.returncode} file={output.name}", flush=True)
    except subprocess.TimeoutExpired as error:
        output.with_suffix(".stderr.log").write_bytes(
            (error.stdout or b"") + (error.stderr or b"") + b"\nUIA observation timed out.\n"
        )
        print("UIA observation timed out", flush=True)


def capture_breakpoints(driver, hwnd, title, directory, theme):
    driver.verify(hwnd, title)
    _, _, client_width, client_height = gui.GetClientRect(hwnd)
    left, top, right, bottom = gui.GetWindowRect(hwnd)
    frame_width = right - left - client_width
    frame_height = bottom - top - client_height
    dpi = ctypes.windll.user32.GetDpiForWindow(hwnd)
    print(f"Native DPI={dpi}", flush=True)
    for logical in (640, 641, 880, 881, 1100, 1101):
        target = round(logical * dpi / 96)
        driver.verify(hwnd, title)
        gui.SetWindowPos(hwnd, 0, 0, 0, target + frame_width, client_height + frame_height,
                         wc.SWP_NOMOVE | wc.SWP_NOZORDER | wc.SWP_NOACTIVATE)
        until(f"Client did not reach breakpoint {logical}", lambda: gui.GetClientRect(hwnd)[2] == target)
        driver.observe(hwnd, title, f"width-{logical}", theme, ["Start recording"], stable=True)
    driver.verify(hwnd, title)
    gui.SetWindowPos(hwnd, 0, 0, 0, client_width + frame_width, client_height + frame_height,
                     wc.SWP_NOMOVE | wc.SWP_NOZORDER | wc.SWP_NOACTIVATE)
    until("Original client width not restored", lambda: gui.GetClientRect(hwnd)[2] == client_width)


def check_guide_settings(driver, hwnd, guide, settings, directory, theme):
    """Return to the same guide control from both Settings dismissal paths."""
    dpi = ctypes.windll.user32.GetDpiForWindow(hwnd) / 96
    driver.observe(hwnd, guide, "guide-discover", theme, ["More freedom", "only"], stable=True)
    # The first full-width guide card places the solid action at this logical inset. Whole-window OCR loses white primary-button text.
    region = tuple(round(value * dpi) for value in (286.5, 357.5, 364.5, 378))
    labels = driver.observe(hwnd, guide, "guide-begin", theme, ["begin"], stable=True, text_region=region)
    driver.keyboard_activate(hwnd, guide, labels["begin"], theme, "guide-begin")
    driver.observe(hwnd, guide, "guide-overview", theme, ["Follow the conversation"], stable=True)
    region = tuple(round(value * dpi) for value in (286.5, 495, 384, 515))
    labels = driver.observe(hwnd, guide, "guide-make-it-yours", theme, ["it yours"], stable=True, text_region=region)
    driver.keyboard_activate(hwnd, guide, labels["it yours"], theme, "guide-make-it-yours")
    invoker = "More model and language settings"
    labels = driver.observe(hwnd, guide, "guide-model", theme, [invoker], stable=True)
    before_open = driver.observation
    driver.keyboard_activate(hwnd, guide, labels[invoker], theme, "guide-open-model-settings")
    modal = driver.window(settings)
    snapshot_uia(driver, modal, settings, directory / "uia-settings.json")
    model = "Moondream Parakeet Ultra"
    action = "Download and enable"
    controls = driver.observe(modal, settings, "model-settings", theme, [model, action], stable=True)
    # Every speech card has the same primary action label. Target the topmost
    # card (Parakeet Ultra) deterministically rather than treating the shared
    # label as ambiguous.
    first_action = sorted(controls[action], key=lambda point: (point[1], point[0]))[0]
    driver.keyboard_activate(modal, settings, [first_action], theme, "request-model-offer", min_ring_distance=4)
    driver.observe(modal, settings, "model-offer", theme, ["Download model?", "Cancel"], stable=True, dimmed=True)
    driver.escape(modal, settings)
    driver.observe(modal, settings, "model-offer-declined", theme, ["canceled before transfer"], stable=True)
    driver.dismiss_on_escape(modal, settings)
    driver.observation = before_open
    focused = driver.keyboard_activate(hwnd, guide, labels[invoker], theme, "guide-escape-return", wait_for_focus=True)
    modal = driver.window(settings)
    initial = driver.capture(modal, settings)
    driver.key(modal, settings, wc.VK_TAB)
    until("The Settings Tab did not move focus", lambda: driver.capture(modal, settings).tobytes() != initial.tobytes())
    scale = ctypes.windll.user32.GetDpiForWindow(modal) / 96
    width = initial.width
    header_label = (width - round(114 * scale), round(14 * scale), width - round(21 * scale), round(39 * scale))
    controls = driver.observe(modal, settings, "guide-back-action", theme, ["Back to guide"], stable=True,
                              text_region=header_label)
    driver.keyboard_activate(modal, settings, controls["Back to guide"], theme, "guide-back-action")
    until("Back to guide did not close Settings", lambda: not gui.IsWindow(modal))
    x, y = labels[invoker][0]
    margin = round(24 * dpi)
    box = (x - margin, y - margin, x + margin, y + margin)
    def invoker_restored():
        image = driver.capture(hwnd, guide)
        if image.size == focused.size and image.crop(box).tobytes() == focused.crop(box).tobytes():
            return image

    restored = until("Back to guide did not restore the invoking control", invoker_restored)
    restored.save(directory / "guide-back-return-focused.png")
    # Step 2 carries the quant-aware model card, whose source and availability lines push the
    # action row below the card. Both insets bracket only the outlined Back label at this client size.
    for step, bounds in [(2, (375, 596, 416, 621)), (1, (405, 495, 439, 516))]:
        region = tuple(round(value * dpi) for value in bounds)
        labels = driver.observe(hwnd, guide, f"guide-step-{step}", theme, ["Back"], stable=True, text_region=region)
        driver.keyboard_activate(hwnd, guide, labels["Back"], theme, f"guide-back-{step}")


def check_batch_four(driver, hwnd, directory, theme):
    home = "Utterlane · Home"
    imports = "Utterlane · Imports"
    statistics = "Utterlane · Statistics"
    guide = "Utterlane · Guide"
    settings = "Utterlane · Settings"
    capture_breakpoints(driver, hwnd, home, directory, theme)
    labels = driver.observe(hwnd, home, "home-skip", theme, ["Skip to workspace", "Import audio"], stable=True)
    snapshot_uia(driver, hwnd, home, directory / "uia-home.json")
    driver.keyboard_activate(hwnd, home, labels["Skip to workspace"], theme, "skip")
    # Skip puts focus on the Home document's first control, Import audio. Its ordinary activation only navigates to Imports.
    driver.keyboard_activate(hwnd, home, labels["Import audio"], theme, "skip-target", wait_for_focus=True)
    hwnd = driver.window(imports)
    labels = driver.observe(hwnd, imports, "imports", theme, ["Statistics"], stable=True)
    driver.keyboard_activate(hwnd, imports, labels["Statistics"], theme, "statistics-navigation")
    hwnd = driver.window(statistics)
    labels = driver.observe(hwnd, statistics, "statistics", theme, ["Example data"], stable=True)
    driver.keyboard_activate(hwnd, statistics, labels["Example data"], theme, "example-data")
    labels = driver.observe(hwnd, statistics, "statistics-example", theme,
                            ["Fictional daily totals", "Activity by date", "Getting started"], stable=True)
    driver.keyboard_activate(hwnd, statistics, labels["Getting started"], theme, "guide-navigation")
    hwnd = driver.window(guide)
    check_guide_settings(driver, hwnd, guide, settings, directory, theme)
    # At 200% Windows DPI, OCR can join “Try a file” into a single token beside the folder glyph.
    labels = driver.observe(hwnd, guide, "guide-welcome", theme, ["More freedom", "only"], stable=True)
    driver.keyboard_activate(hwnd, guide, labels["only"], theme, "file-only")
    dpi = ctypes.windll.user32.GetDpiForWindow(hwnd) / 96
    region = tuple(round(value * dpi) for value in (314.5, 325, 462.5, 345))
    labels = driver.observe(hwnd, guide, "guide-file", theme, ["Open sample recording"], stable=True, text_region=region)
    driver.keyboard_activate(hwnd, guide, labels["Open sample recording"], theme, "file-sample")
    driver.observe(hwnd, guide, "guide-open-sample", theme, ["Illustrative transcript"], stable=True)
