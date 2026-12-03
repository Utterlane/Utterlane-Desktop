"""Witness Keyboard control with an owned editor and the ordinary app on a never-selected desktop."""

import base64
import csv
import ctypes
from ctypes import wintypes
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import uuid

import win32con as wc
import win32event
import win32gui as gui
import win32process
import win32service

from owned_window import Driver, assert_private, desktop_name, locate, until
from windows_iced_smoke import HOME, HUD, child


EDITOR = "Utterlane QA external editor"
EDITOR_FIXTURE = """
Add-Type -AssemblyName System.Windows.Forms
$form = New-Object Windows.Forms.Form
$form.Text = 'Utterlane QA external editor'
$box = New-Object Windows.Forms.TextBox
$box.Text = 'before |after'
$box.Dock = 'Fill'
$form.Controls.Add($box)
$form.Add_Shown({
  $form.Activate()
  $box.Focus() | Out-Null
  $box.Select(7, 0)
})
[Windows.Forms.Application]::Run($form)
"""


class GuiThreadInfo(ctypes.Structure):
    _fields_ = [
        ("size", wintypes.DWORD), ("flags", wintypes.DWORD),
        *((name, wintypes.HWND) for name in ("active", "focus", "capture", "menu", "move", "caret")),
        ("caret_rect", wintypes.RECT),
    ]


def focus_for(thread):
    info = GuiThreadInfo(size=ctypes.sizeof(GuiThreadInfo))
    query = ctypes.windll.user32.GetGUIThreadInfo
    query.argtypes = [wintypes.DWORD, ctypes.POINTER(GuiThreadInfo)]
    query.restype = wintypes.BOOL
    return info.focus if query(thread, ctypes.byref(info)) else None


def button(driver, hud):
    image = driver.capture(hud, HUD)
    path = driver.artifacts / "keyboard-control.png"
    image.save(path)
    pixels = io.BytesIO()
    image.resize((image.width * 2, image.height * 2)).save(pixels, format="PNG")
    run = subprocess.run(
        [driver.ocr, "stdin", "stdout", "-l", "eng", "--psm", "11", "tsv"],
        input=pixels.getvalue(), capture_output=True, timeout=10, check=True,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    tsv = run.stdout.decode("utf-8")
    path.with_suffix(".tsv").write_text(tsv, encoding="utf-8")
    rows = [row for row in csv.DictReader(tsv.splitlines(), delimiter="\t") if row["level"] == "5"]
    hits = locate(rows, "Keyboard control", image.width)
    if len(hits) != 1:
        raise RuntimeError(f"No unique visible Keyboard control button: {path}")
    driver.observation = (hud, HUD, image)
    return hits


def foreground_editor(editor, external):
    editor.verify(external, EDITOR)
    thread = win32process.GetWindowThreadProcessId(external)[0]
    try:
        if gui.GetForegroundWindow() != external:
            gui.SetForegroundWindow(external)
        field = until("The private editor did not own foreground keyboard focus", lambda:
                      gui.GetForegroundWindow() == external and focus_for(thread), timeout=3)
    except (TimeoutError, gui.error):
        print("UNVERIFIED: Windows did not give the external editor foreground focus on this never-selected desktop.", flush=True)
        return None
    if not gui.IsChild(external, field):
        raise RuntimeError("The focused field is not owned by the editor fixture")
    return thread, field


def selection(field):
    _, value = gui.SendMessageTimeout(field, wc.EM_GETSEL, 0, 0, wc.SMTO_ABORTIFHUNG, 3000)
    return value


def drive(name, pid, editor_pid, directory, ocr):
    app = Driver(name, pid, directory, ocr)
    editor = Driver(name, editor_pid, directory, ocr)
    main = app.window(HOME)
    external = editor.window(EDITOR)
    hud = app.window(HUD)
    try:
        hits = button(app, hud)
        print("Visible Keyboard control label verified.", flush=True)
        target = foreground_editor(editor, external)
        if target is None:
            return 77
        editor_thread, field = target
        if selection(field) != 0x00070007:
            raise RuntimeError("The synthetic caret is not at offset seven")
        app.verify(hud, HUD)
        _, mouse_activation = gui.SendMessageTimeout(hud, wc.WM_MOUSEACTIVATE, external, 0, wc.SMTO_ABORTIFHUNG, 3000)
        if mouse_activation != wc.MA_NOACTIVATE:
            raise RuntimeError("The ordinary pointer activation guard changed")
        if gui.GetForegroundWindow() != external or focus_for(editor_thread) != field:
            raise RuntimeError("Ordinary HUD activation negotiation took keyboard focus")
        app.click(hud, HUD, hits)
        hud_thread = win32process.GetWindowThreadProcessId(hud)[0]
        until("The Keyboard control button did not focus the HUD",
              lambda: gui.GetForegroundWindow() == hud and focus_for(hud_thread) == hud)
        app.capture(hud, HUD).save(directory / "keyboard-entered.png")
        app.escape(hud, HUD)
        until("Escape did not restore the editor and its focused field",
              lambda: gui.GetForegroundWindow() == external and focus_for(editor_thread) == field)
        if selection(field) != 0x00070007:
            raise RuntimeError("Escape did not return the caret to offset seven")
        app.verify(hud, HUD)
        print("PASS: button entry and Escape restored a separate process, its focused field and caret.", flush=True)
        return 0
    finally:
        app.post(main, HOME, wc.WM_CLOSE)
        editor.post(external, EDITOR, wc.WM_CLOSE)


def editor_preflight(name, pid, directory):
    editor = Driver(name, pid, directory, None)
    external = editor.window(EDITOR)
    try:
        if foreground_editor(editor, external) is None:
            return 77
        print("The external editor owns keyboard focus; app witness can run.", flush=True)
        return 0
    finally:
        editor.post(external, EDITOR, wc.WM_CLOSE)


def main(exe):
    candidate = exe.resolve(strict=True) if exe else None
    scratch = Path(tempfile.mkdtemp(prefix="utterlane-hud-keyboard-", dir=Path(os.environ["LOCALAPPDATA"]) / "Temp/opencode"))
    ocr = shutil.which("tesseract")
    if candidate and not ocr:
        raise RuntimeError("Tesseract is required to identify the visible control")
    if candidate:
        with candidate.open("rb") as binary:
            print(f"CANDIDATE {candidate} sha256={hashlib.file_digest(binary, 'sha256').hexdigest()}", flush=True)
    print(f"EVIDENCE {scratch}", flush=True)
    editor_command = [
        Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe",
        "-NoProfile", "-NonInteractive", "-EncodedCommand",
        base64.b64encode(EDITOR_FIXTURE.encode("utf-16le")).decode(),
    ]
    results = []
    for theme in ("light", "dark") if candidate else ("preflight",):
        name = "UtterlaneIcedQA-" + uuid.uuid4().hex
        rights = wc.DESKTOP_CREATEWINDOW | wc.DESKTOP_ENUMERATE | wc.DESKTOP_READOBJECTS | wc.DESKTOP_WRITEOBJECTS
        desktop = win32service.CreateDesktop(name, 0, rights, None)
        try:
            assert_private(name)
            if desktop_name(desktop) != name:
                raise RuntimeError("Unexpected private desktop identity")
            directory = scratch / theme
            if candidate is None:
                directory.mkdir()
                with child(editor_command, name, directory, "editor.log") as (editor, pid):
                    command = [sys.executable, "-B", Path(__file__).resolve(), "--drive-preflight", name, str(pid), directory]
                    with child(command, name, directory, "driver.log") as (driver, _):
                        if win32event.WaitForSingleObject(driver, 30_000) != win32event.WAIT_OBJECT_0:
                            raise RuntimeError(f"Editor preflight timed out; inspect {directory}")
                        results.append(win32process.GetExitCodeProcess(driver))
                    print((directory / "driver.log").read_text(encoding="utf-8", errors="replace"), end="")
                    if win32event.WaitForSingleObject(editor, 8_000) != win32event.WAIT_OBJECT_0:
                        raise RuntimeError(f"The editor did not close; inspect {directory}")
                continue
            data = directory / "workspace"
            data.mkdir(parents=True)
            (data / "settings.json").write_text(json.dumps({
                "onboarding_complete": True, "keep_history": False, "keep_audio": False,
                "start_cue": False, "engine": str(data / "no-engine.exe"),
            }), encoding="utf-8")
            (data / "ui-preferences.json").write_text(json.dumps({
                "appearance": theme, "collapse_hud": False,
            }), encoding="utf-8")
            with child([candidate, "--data-dir", data, "--no-tray"], name, directory, "app.log") as (app, pid):
                if not os.path.samefile(win32process.GetModuleFileNameEx(app, 0), candidate):
                    raise RuntimeError("Unexpected app executable")
                with child(editor_command, name, directory, "editor.log") as (editor, editor_pid):
                    command = [sys.executable, "-B", Path(__file__).resolve(), "--drive",
                               name, str(pid), str(editor_pid), directory, ocr]
                    with child(command, name, directory, "driver.log") as (driver, _):
                        if win32event.WaitForSingleObject(driver, 90_000) != win32event.WAIT_OBJECT_0:
                            raise RuntimeError(f"{theme}: witness timed out; inspect {directory}")
                        results.append(win32process.GetExitCodeProcess(driver))
                    print((directory / "driver.log").read_text(encoding="utf-8", errors="replace"), end="")
                    for process in (app, editor):
                        if win32event.WaitForSingleObject(process, 8_000) != win32event.WAIT_OBJECT_0:
                            raise RuntimeError(f"{theme}: an owned application did not close; inspect {directory}")
        finally:
            desktop.CloseDesktop()
    return 1 if any(code not in (0, 77) for code in results) else max(results)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--drive"]:
        _, _, desktop, pid, editor_pid, directory, ocr = sys.argv
        sys.exit(drive(desktop, int(pid), int(editor_pid), Path(directory), ocr))
    if sys.argv[1:2] == ["--drive-preflight"]:
        _, _, desktop, pid, directory = sys.argv
        sys.exit(editor_preflight(desktop, int(pid), Path(directory)))
    if len(sys.argv) != 2:
        sys.exit(f"Usage: python -B {Path(__file__).name} PATH_TO_EXE | --preflight")
    sys.exit(main(None if sys.argv[1] == "--preflight" else Path(sys.argv[1])))
