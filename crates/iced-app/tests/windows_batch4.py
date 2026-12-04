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
    gui.SetWindowPos(hwnd, 0, 0, 0, client_width + frame_width, client_height + frame_height,
                     wc.SWP_NOMOVE | wc.SWP_NOZORDER | wc.SWP_NOACTIVATE)
    until("Original client width not restored", lambda: gui.GetClientRect(hwnd)[2] == client_width)


def check_batch_four(driver, hwnd, directory, theme):
    home = "Utterlane · Home"
    imports = "Utterlane · Imports"
    statistics = "Utterlane · Statistics"
    guide = "Utterlane · Guide"
    settings = "Utterlane · Settings"
    capture_breakpoints(driver, hwnd, home, directory, theme)
    labels = driver.observe(hwnd, home, "home-skip", theme, ["Skip to workspace"], stable=True)
    snapshot_uia(driver, hwnd, home, directory / "uia-home.json")
    driver.keyboard_activate(hwnd, home, labels["Skip to workspace"], theme, "skip")
    # Skip puts focus on the Home document's first control, Import audio. Its ordinary activation only navigates to Imports.
    driver.key(hwnd, home, wc.VK_RETURN)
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
    labels = driver.observe(hwnd, guide, "guide-welcome", theme, ["Try a file only"], stable=True)
    driver.keyboard_activate(hwnd, guide, labels["Try a file only"], theme, "file-only")
    labels = driver.observe(hwnd, guide, "guide-file", theme, ["Open sample recording"], stable=True)
    driver.keyboard_activate(hwnd, guide, labels["Open sample recording"], theme, "file-sample")
    labels = driver.observe(hwnd, guide, "guide-open-sample", theme, ["Illustrative transcript", "Settings"], stable=True)
    # The sidebar Settings command is a separate entry point from the prepared example.
    driver.keyboard_activate(hwnd, guide, labels["Settings"], theme, "guide-settings")
    modal = driver.window(settings)
    snapshot_uia(driver, modal, settings, directory / "uia-settings.json")
    driver.dismiss_on_escape(modal, settings)
    driver.observe(hwnd, guide, "guide-return", theme, ["Illustrative transcript"], stable=True)
    driver.post(hwnd, guide, wc.WM_CLOSE)
    until("The owned guide window did not close", lambda: not gui.IsWindow(hwnd), timeout=8)
