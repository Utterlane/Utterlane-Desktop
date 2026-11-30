"""Sample process CPU and private RAM on an isolated Windows desktop."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import os
from pathlib import Path
import tempfile
import time
import uuid

import win32con as wc
import win32event
import win32gui
import win32process
import win32service

from windows_iced_smoke import child


class Memory(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
        (name, ctypes.c_size_t)
        for name in (
            "peak_working_set", "working_set", "peak_paged_pool", "paged_pool",
            "peak_nonpaged_pool", "nonpaged_pool", "pagefile", "peak_pagefile", "private",
        )
    ]


def sample(process):
    creation, exit_time, kernel, user = (ctypes.c_uint64() for _ in range(4))
    cycles = ctypes.c_uint64()
    if not ctypes.windll.kernel32.GetProcessTimes(
        wintypes.HANDLE(int(process)),
        *(ctypes.byref(v) for v in (creation, exit_time, kernel, user)),
    ):
        raise ctypes.WinError()
    if not ctypes.windll.kernel32.QueryProcessCycleTime(wintypes.HANDLE(int(process)), ctypes.byref(cycles)):
        raise ctypes.WinError()
    memory = Memory(cb=ctypes.sizeof(Memory))
    if not ctypes.windll.psapi.GetProcessMemoryInfo(
        wintypes.HANDLE(int(process)), ctypes.byref(memory), memory.cb
    ):
        raise ctypes.WinError()
    return (kernel.value + user.value) / 10_000_000, cycles.value, memory.private, memory.working_set


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path)
    parser.add_argument("--seconds", type=float, default=30)
    parser.add_argument("--hud", action="store_true", help="Keep the default floating HUD open")
    args = parser.parse_args()
    if args.seconds < 10:
        parser.error("use a sample of at least ten seconds")
    exe = args.executable.resolve(strict=True)
    print(f"SHA-256 {hashlib.sha256(exe.read_bytes()).hexdigest()} {exe}", flush=True)
    name = "UtterlaneIcedQA-" + uuid.uuid4().hex
    rights = wc.DESKTOP_CREATEWINDOW | wc.DESKTOP_CREATEMENU | wc.DESKTOP_READOBJECTS | wc.DESKTOP_WRITEOBJECTS | wc.DESKTOP_ENUMERATE
    desktop = win32service.CreateDesktop(name, 0, rights, None)
    try:
        with tempfile.TemporaryDirectory(prefix="utterlane-idle-") as directory:
            root = Path(directory)
            data = root / "data"
            data.mkdir()
            if not args.hud:
                (data / "ui-preferences.json").write_text('{"open_hud_at_launch": false}', encoding="utf-8")
            with child([str(exe), "--data-dir", str(data), "--no-tray", "--no-shortcuts"], name, root, "app.log") as (process, pid):
                if win32event.WaitForSingleObject(process, 5000) != win32event.WAIT_TIMEOUT:
                    raise RuntimeError((root / "app.log").read_text(errors="replace"))
                titles = [
                    win32gui.GetWindowText(hwnd) for hwnd in desktop.EnumDesktopWindows()
                    if win32gui.IsWindowVisible(hwnd) and win32process.GetWindowThreadProcessId(hwnd)[1] == pid
                ]
                if not any(title.startswith("Utterlane \u00b7 ") for title in titles) or (
                    ("Utterlane \u00b7 Floating controls" in titles) != args.hud
                ):
                    raise RuntimeError(f"Unexpected idle windows: {titles!r}")
                start = time.perf_counter()
                cpu_start, cycles_start, private_start, working_start = sample(process)
                if win32event.WaitForSingleObject(process, int(args.seconds * 1000)) != win32event.WAIT_TIMEOUT:
                    raise RuntimeError("Utterlane exited during the idle sample")
                cpu_end, cycles_end, private_end, working_end = sample(process)
                elapsed = time.perf_counter() - start
                cores = os.cpu_count() or 1
                print(f"HUD={args.hud}; elapsed={elapsed:.3f}s; CPU={(cpu_end-cpu_start)*1000:.1f}ms; "
                      f"one core={(cpu_end-cpu_start)/elapsed*100:.4f}%; "
                      f"system={(cpu_end-cpu_start)/elapsed/cores*100:.4f}% ({cores} logical CPUs)")
                print(f"CPU cycles per second: {(cycles_end-cycles_start)/elapsed:,.0f}")
                print(f"Private RAM {(private_start / 2**20):.1f} -> {(private_end / 2**20):.1f} MiB; "
                      f"working set {(working_start / 2**20):.1f} -> {(working_end / 2**20):.1f} MiB")
    finally:
        desktop.CloseDesktop()


if __name__ == "__main__":
    main()
