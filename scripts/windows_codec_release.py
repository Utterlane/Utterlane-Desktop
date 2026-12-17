# SPDX-License-Identifier: Apache-2.0
"""Verify the pinned Windows codec and corresponding source, then stage only release files."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
import zipfile


PIN = Path(__file__).resolve().parents[1] / "native/audio-codec/windows-release-codec.json"
BINARIES = ("utterlane-audio-codec.exe", "avcodec-62.dll", "avformat-62.dll", "avutil-60.dll", "swresample-6.dll")
NOTICES = (
    "licenses/FFmpeg-LGPL-3.0.txt",
    "licenses/FFmpeg-LICENSE.md",
    "licenses/FFmpeg-build.txt",
    "licenses/FFmpeg-build-windows.py",
    "licenses/FFmpeg-THIRD-PARTY-NOTICES.txt",
    "licenses/OpenCORE-AMR-LICENSE.txt",
)
SOURCE_RECORD = "licenses/FFmpeg-SOURCE.txt"
SOURCE_INVENTORY = "licenses/FFmpeg-SOURCE-INVENTORY.json"
OPENCORE_NOTICE = "licenses/OpenCORE-AMR-NOTICE.txt"


def download(label, asset, path):
    completed = subprocess.run(
        ["curl", "--location", "--fail", "--retry", "2", "--retry-max-time", "180",
         "--max-time", "300", "--max-filesize", str(asset["bytes"]), "--output", str(path), asset["url"]],
        check=False,
    )
    if completed.returncode:
        raise ValueError(f"{label} download failed (curl {completed.returncode}): {asset['url']}. Restore the pinned asset or qualify and review a new pin.")


def verify_bytes(name, stream, size, expected):
    if size != expected["bytes"]:
        raise ValueError(f"{name}: size mismatch (expected {expected['bytes']}, got {size})")
    if (actual := hashlib.file_digest(stream, "sha256").hexdigest()) != expected["sha256"]:
        raise ValueError(f"{name}: SHA-256 mismatch (expected {expected['sha256']}, got {actual})")


def verify_archive(path, pin):
    with path.open("rb") as stream:
        verify_bytes(f"{path.name} ({pin['url']})", stream, path.stat().st_size, pin)


def verify_sources(path, members, notice):
    seen = set()
    attribution = None
    with tarfile.open(path, "r|gz") as archive:
        for member in archive:
            if member.name not in members:
                continue
            if not member.isreg() or member.name in seen:
                raise ValueError(f"{member.name}: duplicate or non-file source member")
            with archive.extractfile(member) as stream:
                if member.name == notice["archive"]:
                    # The notice belongs to the source used by the static OpenCORE library, not the historical runtime ZIP.
                    with io.BytesIO(stream.read()) as source:
                        verify_bytes(member.name, source, member.size, members[member.name])
                        source.seek(0)
                        with tarfile.open(fileobj=source, mode="r:gz") as opencore:
                            info = opencore.getmember(notice["member"])
                            if not info.isreg():
                                raise ValueError(f"{info.name}: source notice must be a regular file")
                            with opencore.extractfile(info) as notice_stream:
                                attribution = notice_stream.read()
                            verify_bytes(info.name, io.BytesIO(attribution), info.size, notice)
                else:
                    verify_bytes(member.name, stream, member.size, members[member.name])
            seen.add(member.name)
    if missing := members.keys() - seen:
        raise ValueError(f"Missing corresponding source: {', '.join(sorted(missing))}")
    if attribution is None:
        raise ValueError("The corresponding-source pin does not include the OpenCORE AMR notice archive")
    return attribution


def source_notices(pin):
    runtime = pin["runtime"]
    sources = pin["sources"]
    record = (
        "Windows x64 audio codec — corresponding source and redistribution\n\n"
        "The pinned worker is Apache-2.0. The four FFmpeg shared DLLs are LGPL-3.0-or-later; they may be replaced with compatible builds. OpenCORE AMR 0.1.6 (Apache-2.0) is compiled into libavcodec. See the accompanying license texts, FFmpeg file-level licensing notes and OpenCORE-AMR-NOTICE.txt for upstream attributions. The package's LICENSE also contains the GPL v3 text incorporated by the LGPL.\n\n"
        f"Qualified codec bytes and original build notices: {runtime['url']}\n"
        f"SHA-256 {runtime['sha256']} ({runtime['bytes']} bytes)\n"
        f"Exact FFmpeg and OpenCORE AMR source archives: {sources['url']}\n"
        f"SHA-256 {sources['sha256']} ({sources['bytes']} bytes)\n"
        f"Worker source and shared configure options: {pin['worker_source']}\n\n"
        "See FFmpeg-SOURCE-INVENTORY.json for the exact inner archive and codec file hashes. Neither upstream tree was modified. FFmpeg-build-windows.py and FFmpeg-build.txt record how the Windows codec was built; the source bundle's filename identifies its release, not the platform of the source trees.\n"
    )
    return {
        SOURCE_RECORD: record.encode("utf-8"),
        SOURCE_INVENTORY: (json.dumps(pin, indent=2) + "\n").encode("utf-8"),
    }


def stage(pin, runtime_zip, source_bundle, output):
    if pin["payload"].keys() != set(BINARIES + NOTICES):
        raise ValueError("The codec pin must name exactly the worker, four DLLs and matching notices")
    verify_archive(runtime_zip, pin["runtime"])
    verify_archive(source_bundle, pin["sources"])
    attribution = verify_sources(source_bundle, pin["source_members"], pin["opencore_notice"])

    payload = {OPENCORE_NOTICE: attribution}
    with zipfile.ZipFile(runtime_zip) as archive:
        root = pin["runtime"]["root"]
        for name, expected in pin["payload"].items():
            path = f"{root}/{name}"
            info = archive.getinfo(path)
            with archive.open(info) as stream:
                verify_bytes(name, stream, info.file_size, expected)
            payload[name] = archive.read(info)
    payload.update(source_notices(pin))

    # No output is exposed until both downloads and every required member verify.
    output.mkdir()
    (output / "licenses").mkdir()
    for name, data in payload.items():
        (output / name).write_bytes(data)
    print(f"Verified codec and corresponding source; staged {len(payload)} files in {output}")


def verify_packaged_codec(pin, package):
    files = {**pin["payload"], OPENCORE_NOTICE: pin["opencore_notice"]}
    for name, expected in files.items():
        path = package / name
        with path.open("rb") as stream:
            verify_bytes(name, stream, path.stat().st_size, expected)
    for name, expected in source_notices(pin).items():
        if (package / name).read_bytes() != expected:
            raise ValueError(f"{name}: packaged source notice does not match the codec pin")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--stage", type=Path, help="new directory for verified packaging inputs")
    mode.add_argument("--verify-package", type=Path, help="existing package folder to check against the codec pin")
    parser.add_argument("--runtime-zip", type=Path, help="use this exact local download (offline staging only)")
    parser.add_argument("--source-bundle", type=Path, help="use this exact local source download (offline staging only)")
    args = parser.parse_args()
    if (args.runtime_zip is None) != (args.source_bundle is None) or (args.verify_package and args.runtime_zip):
        parser.error("--runtime-zip and --source-bundle must be supplied together with --stage")

    try:
        pin = json.loads(PIN.read_bytes())
        if args.verify_package:
            verify_packaged_codec(pin, args.verify_package)
            print(f"Verified pinned codec bytes and source notices in {args.verify_package}")
        elif args.runtime_zip:
            stage(pin, args.runtime_zip, args.source_bundle, args.stage)
        else:
            with tempfile.TemporaryDirectory(prefix="codec-download-", dir=args.stage.parent) as scratch:
                runtime_zip = Path(scratch) / "runtime.zip"
                source_bundle = Path(scratch) / "sources.tar.gz"
                download("Windows codec runtime", pin["runtime"], runtime_zip)
                download("Windows codec corresponding source", pin["sources"], source_bundle)
                stage(pin, runtime_zip, source_bundle, args.stage)
    except (OSError, ValueError, KeyError, tarfile.TarError, zipfile.BadZipFile) as error:
        parser.exit(1, f"Windows codec release: {error}\n")


if __name__ == "__main__":
    main()
