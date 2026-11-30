"""Verify that each staged Windows executable embeds the shared Utterlane icon."""

import argparse
from pathlib import Path
import struct

import win32api


def icon_frames(path):
    data = path.read_bytes()
    reserved, kind, count = struct.unpack_from("<HHH", data)
    if reserved != 0 or kind != 1 or not count:
        raise ValueError("invalid Utterlane ICO header")
    for i in range(count):
        width, height, colors, _reserved, planes, depth, size, offset = struct.unpack_from(
            "<BBBBHHII", data, 6 + i * 16
        )
        # RC normalizes unspecified color planes in PNG frames to one.
        yield (width, height, colors, planes or 1, depth), data[offset:offset + size]


def exe_frames(path):
    # Read resources only. This does not run the executable or load its runtime dependencies.
    module = win32api.LoadLibraryEx(str(path), 0, 0x00000002)  # LOAD_LIBRARY_AS_DATAFILE
    try:
        group = win32api.LoadResource(module, 14, 1)  # RT_GROUP_ICON, resource 1
        reserved, kind, count = struct.unpack_from("<HHH", group)
        if reserved != 0 or kind != 1 or not count:
            raise ValueError(f"invalid PE icon group: {path}")
        for i in range(count):
            width, height, colors, _reserved, planes, depth, size, resource = struct.unpack_from(
                "<BBBBHHIH", group, 6 + i * 14
            )
            frame = win32api.LoadResource(module, 3, resource)  # RT_ICON
            if len(frame) != size:
                raise ValueError(f"incomplete PE icon frame: {path}")
            yield (width, height, colors, planes, depth), frame
    finally:
        win32api.FreeLibrary(module)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path, nargs="+")
    args = parser.parse_args()
    icon = Path(__file__).resolve().parents[3] / "assets/windows/utterlane.ico"
    expected = sorted(icon_frames(icon))
    for executable in args.executable:
        if sorted(exe_frames(executable.resolve(strict=True))) != expected:
            raise ValueError(f"{executable}: icon frames differ from {icon.name}")
        print(f"{executable.name}: verified {len(expected)} Utterlane icon frames")


if __name__ == "__main__":
    main()
