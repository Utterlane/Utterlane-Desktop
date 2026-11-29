"""Recover JFK audio through the ordinary GUI and verify a single notebook append. Usage: python -B windows_iced_jfk_note.py ICED_EXE NOTES_CLI ICED_SHA256. Set UTTERLANE_TEST_CRISPASR, UTTERLANE_TEST_GGUF and UTTERLANE_TEST_JFK_WAV to the approved local fixtures."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import sys
import tempfile
import time
import uuid
import wave
import zlib

import win32con as wc
import win32event
import win32gui
import win32process
import win32service

from windows_iced_smoke import HOME, Driver, assert_private, child, until


BASE = b"# Acceptance notebook\n"
PREFIX = "## Recovered speech\n"
SEPARATOR = "\n---\n"


def write_json(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def prepare(root):
    engine, model, wav = (Path(os.environ["UTTERLANE_TEST_" + name]).resolve(strict=True)
                          for name in ("CRISPASR", "GGUF", "JFK_WAV"))
    if not all(path.is_file() for path in (engine, model, wav)):
        raise ValueError("Each fixture must be a local file")
    with wave.open(str(wav), "rb") as source:
        if source.getparams()[:3] != (1, 2, 16000) or source.getcomptype() != "NONE":
            raise ValueError("Expected mono 16-bit 16 kHz PCM")
        pcm = source.readframes(source.getnframes())
        if len(pcm) != 2 * source.getnframes() or not 9 <= source.getnframes() / 16000 <= 15:
            raise ValueError("Incomplete or unexpected JFK clip")

    data = root / "workspace"
    data.mkdir()
    start = time.time_ns()
    take = f"notes-v2-{start}"
    trackset = data / f"trackset-{take}"
    trackset.mkdir()
    write_json(trackset / "routes.json", {
        "version": 2, "take_id": take, "started_unix_ms": start // 1000000, "language": "en",
        "tracks": [{"journal_id": take, "source": {"Input": None}}],
        "retention": {"text": "OneHour", "audio": None, "import_max_seconds": None, "import_max_mb": None},
    })
    write_json(data / "settings.json", {
        "onboarding_complete": True, "engine": str(engine), "model": str(model),
        "keep_history": False, "keep_audio": False, "auto_hud": False, "start_cue": False,
    })
    write_json(data / "ui-preferences.json", {"appearance": "light"})

    def crc(record):
        return record + struct.pack("<I", zlib.crc32(record))

    # No committed segment or transcript: every recognized word must come from audio.
    journal = data / f"capture-{take}.ulc"
    original = crc(struct.pack("<8sIH", b"ULCS16L1", 16000, 1)) + crc(struct.pack("<BI", 1, len(pcm)) + pcm)
    journal.write_bytes(original)
    notebook = root / "acceptance.md"
    notebook.write_bytes(BASE)
    return data, take, notebook, journal, original


def verify_note(data, take, notebook):
    note_dir = data / "notes" / f"note-{take}"
    jobs = list((data / "transcription-jobs").glob("take-*"))
    if [p.name for p in jobs] != [f"take-{take}"]:
        raise AssertionError(f"Expected one job for this take: {jobs}")
    texts = list(jobs[0].rglob("text.json"))
    if len(texts) != 1:
        raise AssertionError(f"Expected one retained text payload: {texts}")
    result = json.loads(texts[0].read_bytes())
    transcript = result["corrected"].strip()
    normalized = " ".join(re.findall(r"[a-z]+", transcript.lower()))
    for phrase in ("fellow americans", "what your country can do for you", "what you can do for your country"):
        if phrase not in normalized:
            raise AssertionError(f"Missing JFK phrase {phrase!r}: {transcript}")
    expected = BASE + (SEPARATOR + PREFIX + transcript).encode()
    if notebook.read_bytes() != expected:
        raise AssertionError("Notebook is not the original bytes plus a single fully matching transcript")
    if not (note_dir / "done.json").is_file():
        raise AssertionError("No confirmed Notes delivery receipt")
    if any((note_dir / name).exists() for name in ("body.json", "markdown-delivery.json")):
        raise AssertionError("Verified Notes delivery kept private retry text")
    return expected


def drive(desktop, pid, phase, root, take, ocr):
    directory = root / phase
    driver = Driver(desktop, pid, directory, ocr)
    hwnd = driver.window(HOME)
    data = root / "workspace"
    try:
        if phase == "recover":
            labels = ["Interrupted take", "16000 Hz", "Transcribe saved audio", "Keep for later"]
            seen = driver.observe(hwnd, HOME, "recovery", "light", labels)
            if (root / "acceptance.md").read_bytes() != BASE or list((data / "transcription-jobs").glob("take-*")):
                raise AssertionError("An output existed before GUI activation")
            driver.keyboard_activate(hwnd, HOME, seen["Transcribe saved audio"], "light", "transcribe")
            note_dir = data / "notes" / f"note-{take}"
            until("Notes delivery or private retry cleanup did not finish after GUI activation",
                  lambda: (note_dir / "done.json").is_file() and not any(
                      (note_dir / name).exists() for name in ("body.json", "markdown-delivery.json")
                  ), timeout=75)
        else:
            driver.observe(hwnd, HOME, "relaunched", "light", ["Home", "Your recording workspace"])
        saved = verify_note(data, take, root / "acceptance.md")
        digest = hashlib.sha256(saved).hexdigest()
        write_json(directory / "verified.json", {"take": take, "notebook_bytes": len(saved), "sha256": digest})
        print(f"{phase}: notebook bytes={len(saved)} sha256={digest}", flush=True)
    finally:
        driver.post(hwnd, HOME, wc.WM_CLOSE)
        try:
            until("Owned Home did not close", lambda: not win32gui.IsWindow(hwnd), timeout=10)
        except TimeoutError:
            driver.capture(hwnd, HOME).save(directory / "close-pending.png")
            raise


def exited(handle, seconds, label):
    if win32event.WaitForSingleObject(handle, seconds * 1000) != win32event.WAIT_OBJECT_0:
        raise TimeoutError(label)
    code = win32process.GetExitCodeProcess(handle)
    if code:
        raise RuntimeError(f"{label}: exit {code}")


class CloseFailure(RuntimeError):
    pass


def gui_phase(exe, name, root, take, phase, ocr):
    directory = root / phase
    directory.mkdir()
    with child([exe, "--data-dir", root / "workspace", "--no-shortcuts", "--no-tray"],
               name, directory, "application.log") as (app, pid):
        if not os.path.samefile(win32process.GetModuleFileNameEx(app, 0), exe):
            raise RuntimeError("Unrecognized application")
        args = [sys.executable, "-B", Path(__file__).resolve(), "--drive", name, str(pid), phase, root, take, ocr]
        with child(args, name, directory, "driver.log") as (proc, _):
            try:
                exited(proc, 130 if phase == "recover" else 35, phase + " GUI driver")
            except (RuntimeError, TimeoutError) as error:
                if not (directory / "verified.json").is_file():
                    raise
                raise CloseFailure(str(error)) from error
        try:
            exited(app, 10, phase + " application close")
        except (RuntimeError, TimeoutError) as error:
            raise CloseFailure(str(error)) from error


def main():
    if sys.argv[1:2] == ["--drive"]:
        _, _, name, pid, phase, root, take, ocr = sys.argv
        return drive(name, int(pid), phase, Path(root), take, ocr)
    exe, cli = (Path(arg).resolve(strict=True) for arg in sys.argv[1:3])
    pin = sys.argv[3].lower()
    if hashlib.sha256(exe.read_bytes()).hexdigest() != pin:
        raise ValueError("Wrong Iced candidate")
    ocr = shutil.which("tesseract")
    if not ocr:
        raise FileNotFoundError("tesseract")
    root = Path(tempfile.mkdtemp(prefix="utterlane-jfk-note-", dir=Path(os.environ["LOCALAPPDATA"]) / "Temp/opencode"))
    print(f"EVIDENCE {root} candidate={pin}", flush=True)
    data, take, book, journal, original = prepare(root)
    name = "UtterlaneIcedQA-" + uuid.uuid4().hex
    rights = wc.DESKTOP_CREATEWINDOW | wc.DESKTOP_ENUMERATE | wc.DESKTOP_READOBJECTS | wc.DESKTOP_WRITEOBJECTS
    desktop = win32service.CreateDesktop(name, 0, rights, None)
    try:
        assert_private(name)
        with child([cli, "--data-dir", data, "notes", "configure", "notebook", book, PREFIX, SEPARATOR],
                   name, root, "configure.log") as (proc, _):
            exited(proc, 10, "notes configure")
        settings = json.loads((data / "settings.json").read_bytes())
        destination = settings["notes"]["destination"]["Notebook"]
        if settings["keep_history"] is not False or settings["keep_audio"] is not False or not os.path.samefile(destination, book):
            raise AssertionError("Unsafe capture settings or Notes destination")
        with child([cli, "--data-dir", data, "notes", "prepare", take],
                   name, root, "prepare.log") as (proc, _):
            exited(proc, 10, "notes prepare")
        close_errors = []
        first_note = None
        for phase in ("recover", "relaunch"):
            try:
                gui_phase(exe, name, root, take, phase, ocr)
            except CloseFailure as error:
                # Only continue after successful GUI/content verification and confirmed termination by child(). A failed close remains a failing test; it need not hide crash-relaunch durability.
                witness = root / phase / "verified.json"
                if not witness.is_file() or json.loads(witness.read_bytes())["sha256"] != hashlib.sha256(book.read_bytes()).hexdigest():
                    raise
                close_errors.append(f"{phase}: {error}")
            saved = verify_note(data, take, book)
            if journal.read_bytes() != original:
                raise AssertionError("Original journal changed")
            if first_note is not None and first_note != saved:
                raise AssertionError("Notebook bytes changed on relaunch")
            first_note = saved
            print(f"VERIFIED {phase}: single note; journal unchanged {hashlib.sha256(original).hexdigest()}", flush=True)
        if close_errors:
            raise RuntimeError("; ".join(close_errors))
    finally:
        desktop.CloseDesktop()


if __name__ == "__main__":
    main()
