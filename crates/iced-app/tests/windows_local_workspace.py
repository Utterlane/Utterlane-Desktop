"""Opt-in interactive Windows check: python -B windows_local_workspace.py --local-desktop GUI_EXE NOTES_CLI GUI_SHA256. Uses the same three local JFK fixture variables as windows_iced_jfk_note.py. It opens its own real windows; the only speech input is the public WAV."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import win32api
import win32con as wc
import win32gui
import win32process
import win32service

from owned_window import Driver, desktop_name, until
from windows_iced_jfk_note import BASE, PREFIX, SEPARATOR, prepare, verify_note, write_json
from windows_iced_smoke import HOME


HUD = "Utterlane · Floating controls"


class LocalWindows(Driver):
    """Only HWNDs belonging to the fresh, still-running executable on this visible desktop may receive a message or be captured."""

    def __init__(self, process, exe, directory, ocr):
        self.process = process
        actual = win32process.GetModuleFileNameEx(int(process._handle), 0)
        if not os.path.samefile(actual, exe):
            raise RuntimeError("Unexpected application executable")
        name = desktop_name(win32service.GetThreadDesktop(win32api.GetCurrentThreadId()))
        super().__init__(name, process.pid, directory, ocr)

    def check_desktop(self, name):
        if self.process.poll() is not None:
            raise RuntimeError("The test application exited")
        current = win32service.OpenInputDesktop(0, False, wc.DESKTOP_READOBJECTS)
        try:
            if desktop_name(current) != name:
                raise RuntimeError("The active desktop changed")
        finally:
            current.CloseDesktop()

    def verify(self, hwnd, title):
        if title not in (HOME, HUD):
            raise RuntimeError("Unrecognized local test window")
        super().verify(hwnd, title)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--local-desktop", required=True, action="store_true", help="open and operate only the application windows launched by this test on the visible desktop")
    parser.add_argument("exe", type=Path)
    parser.add_argument("cli", type=Path)
    parser.add_argument("sha256")
    args = parser.parse_args()
    exe, cli = (p.resolve(strict=True) for p in (args.exe, args.cli))
    with exe.open("rb") as candidate:
        digest = hashlib.file_digest(candidate, "sha256").hexdigest()
    if digest != args.sha256.lower():
        raise ValueError("Wrong application binary")
    ocr = shutil.which("tesseract")
    if not ocr:
        raise FileNotFoundError("Tesseract is required for the on-screen evidence")
    root = Path(tempfile.mkdtemp(prefix="utterlane-local-windows-", dir=Path(os.environ["LOCALAPPDATA"]) / "Temp/opencode"))
    print(f"Local Windows check: {digest}, evidence={root}", flush=True)
    data, take, book, journal, original = prepare(root)
    write_json(data / "ui-preferences.json", {"appearance": "light", "collapse_hud": False})
    for command in [["notes", "configure", "notebook", book, PREFIX, SEPARATOR], ["notes", "prepare", take]]:
        subprocess.run([cli, "--data-dir", data, *command], check=True, cwd=root, capture_output=True, timeout=15)
    settings = json.loads((data / "settings.json").read_bytes())
    if settings["keep_history"] or settings["keep_audio"] or not os.path.samefile(settings["notes"]["destination"]["Notebook"], book):
        raise RuntimeError("The workspace is not the isolated, no-capture Notes fixture")
    with (root / "application.log").open("wb") as log, subprocess.Popen(
        [exe, "--data-dir", data, "--no-tray", "--no-shortcuts"], cwd=root,
        stdin=subprocess.DEVNULL, stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW,
    ) as app:
        try:
            driver = LocalWindows(app, exe, root, ocr)
            home = driver.window(HOME)
            labels = ["Interrupted take", "Transcribe saved audio", "16000 Hz"]
            seen = driver.observe(home, HOME, "before-transcription", "light", labels)
            if book.read_bytes() != BASE or list((data / "transcription-jobs").glob("take-*")):
                raise RuntimeError("Result existed before activation")
            driver.keyboard_activate(home, HOME, seen["Transcribe saved audio"], "light", "transcribe")
            receipt = data / "notes" / f"note-{take}"
            until("No confirmed notebook delivery", lambda: (receipt / "done.json").is_file()
                  and not any((receipt / name).exists() for name in ("body.json", "markdown-delivery.json")), timeout=75)
            verify_note(data, take, book)
            print("Home keyboard activation delivered the verified JFK notebook.", flush=True)
            seen = driver.observe(home, HOME, "before-show-hud", "light", ["Show HUD", "Home"])
            driver.keyboard_activate(home, HOME, seen["Show HUD"], "light", "show-hud")
            floating = driver.window(HUD)
            driver.verify(floating, HUD)
            style = win32gui.GetWindowLong(floating, wc.GWL_EXSTYLE)
            if not style & wc.WS_EX_NOACTIVATE or not style & wc.WS_EX_TOPMOST:
                raise RuntimeError("The visible HUD is not nonactivating and topmost")
            driver.capture(floating, HUD).save(root / "native-hud.png")
            print("Owned HUD visible, nonactivating and topmost.", flush=True)
            driver.post(home, HOME, wc.WM_CLOSE)
            if app.wait(timeout=10) != 0:
                raise RuntimeError("Application did not exit cleanly")
            if journal.read_bytes() != original:
                raise RuntimeError("Source journal changed")
            verify_note(data, take, book)
            print("PASS local Windows: Home, real CrispASR, one Notes delivery, native HUD, clean exit.", flush=True)
        finally:
            if app.poll() is None:
                app.terminate()
                app.wait(timeout=5)


if __name__ == "__main__":
    main()
