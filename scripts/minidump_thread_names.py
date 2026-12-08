#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Print the faulting thread and thread names from a Windows minidump.

This is a temporary diagnostic for the iced-app windows-latest access violation.
Rust's libtest names each test thread after its test, so the dump's thread-name
stream identifies the test that was running when the process aborted. The parser
uses only the documented minidump structures and the Python standard library.
"""
from __future__ import annotations

import struct
import sys
from pathlib import Path

MINIDUMP_SIGNATURE = b"MDMP"
THREAD_LIST_STREAM = 3
EXCEPTION_STREAM = 6
THREAD_NAMES_STREAM = 24


def u32(data: bytes, offset: int) -> int:
    return struct.unpack_from("<I", data, offset)[0]


def u64(data: bytes, offset: int) -> int:
    return struct.unpack_from("<Q", data, offset)[0]


def minidump_string(data: bytes, offset: int) -> str:
    """Decode a MINIDUMP_STRING: byte length followed by UTF-16LE code units."""
    length = u32(data, offset)
    raw = data[offset + 4 : offset + 4 + length]
    return raw.decode("utf-16-le", errors="replace").rstrip("\x00")


def read_streams(data: bytes) -> dict[int, tuple[int, int]]:
    """Return stream type -> (size, rva) from the minidump directory."""
    if data[:4] != MINIDUMP_SIGNATURE:
        raise ValueError("not a minidump: missing MDMP signature")
    count = u32(data, 8)
    directory = u32(data, 12)
    streams: dict[int, tuple[int, int]] = {}
    for index in range(count):
        offset = directory + index * 12
        stream_type, size, rva = struct.unpack_from("<III", data, offset)
        streams[stream_type] = (size, rva)
    return streams


def exception_thread(data: bytes, streams: dict[int, tuple[int, int]]) -> int | None:
    stream = streams.get(EXCEPTION_STREAM)
    if stream is None:
        return None
    _size, rva = stream
    return u32(data, rva)


def exception_code(data: bytes, streams: dict[int, tuple[int, int]]) -> int | None:
    stream = streams.get(EXCEPTION_STREAM)
    if stream is None:
        return None
    _size, rva = stream
    # MINIDUMP_EXCEPTION_STREAM.ThreadId, __alignment, then ExceptionRecord.ExceptionCode.
    return u32(data, rva + 8)


def thread_names(data: bytes, streams: dict[int, tuple[int, int]]) -> dict[int, str]:
    names: dict[int, str] = {}
    stream = streams.get(THREAD_NAMES_STREAM)
    if stream is None:
        return names
    _size, rva = stream
    count = u32(data, rva)
    for index in range(count):
        offset = rva + 4 + index * 8
        thread_id, name_rva = struct.unpack_from("<II", data, offset)
        names[thread_id] = minidump_string(data, name_rva)
    return names


def thread_ids(data: bytes, streams: dict[int, tuple[int, int]]) -> list[int]:
    ids: list[int] = []
    stream = streams.get(THREAD_LIST_STREAM)
    if stream is None:
        return ids
    _size, rva = stream
    count = u32(data, rva)
    for index in range(count):
        # MINIDUMP_THREAD: ThreadId, SuspendCount, PriorityClass, Priority, Teb(8),
        # Stack(16), ThreadContext(8) = 48 bytes.
        offset = rva + 4 + index * 48
        ids.append(u32(data, offset))
    return ids


def main(path: Path) -> int:
    data = path.read_bytes()
    streams = read_streams(data)
    faulting = exception_thread(data, streams)
    code = exception_code(data, streams)
    names = thread_names(data, streams)
    ids = thread_ids(data, streams)
    print(f"dump: {path}")
    print(f"exception thread: {faulting!r} ({names.get(faulting, 'unnamed')})")
    if code is not None:
        print(f"exception code: 0x{code:08x}")
    print("threads:")
    for thread_id in ids:
        marker = " <- faulting" if thread_id == faulting else ""
        print(f"  {thread_id}: {names.get(thread_id, 'unnamed')}{marker}")
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: minidump_thread_names.py PATH_TO_DMP")
    raise SystemExit(main(Path(sys.argv[1])))
