# SPDX-License-Identifier: Apache-2.0
"""Write an offline source manifest for a pinned set of FFmpeg DLLs."""

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import tempfile
import tomllib
import zipfile


HERE = Path(__file__).resolve().parent
INVENTORY_PINS = {"ffmpeg_revision": 40, "build_recipes_revision": 40, "archive_sha256": 64}
LIBRARIES = {"avcodec", "avformat", "avutil", "swresample"}


def expected_dlls(pin):
    libraries = {}
    for path, digest in pin["dll_sha256"].items():
        match = re.fullmatch(r"bin/([a-z]+)-[0-9]+\.dll", path)
        if not match or not re.fullmatch(r"[a-f0-9]{64}", digest):
            raise ValueError(f"Invalid DLL pin: {path}")
        library = match[1]
        if library in libraries:
            raise ValueError(f"More than one DLL pinned for {library}")
        libraries[library] = (PurePosixPath(path).name, digest)
    if libraries.keys() != LIBRARIES:
        raise ValueError("The pin must name one DLL for each codec worker library")
    return dict(sorted(libraries.values()))


def verify_dll(name, source, expected):
    if hashlib.file_digest(source, "sha256").hexdigest() != expected:
        raise ValueError(f"SHA-256 mismatch for {name}")


def verify_payload(expected, dll_dir, windows_zip):
    if dll_dir is not None:
        for name, digest in expected.items():
            with (dll_dir / name).open("rb") as source:
                verify_dll(name, source, digest)
        return

    with zipfile.ZipFile(windows_zip) as package:
        entries = package.infolist()
        for name, digest in expected.items():
            matches = [
                entry for entry in entries
                if not entry.is_dir() and PurePosixPath(entry.filename).name.casefold() == name
            ]
            if len(matches) != 1:
                raise ValueError(f"Expected one {name} in the Windows ZIP, found {len(matches)}")
            with package.open(matches[0]) as source:
                verify_dll(name, source, digest)


def upstream_link(url, revision):
    if url.startswith("https://github.com/") and re.fullmatch(r"[a-f0-9]{40}", revision):
        return f"[`{revision}`]({url.removesuffix('.git')}/tree/{revision})"
    return f"<{url}> at `{revision}`"


def render_manifest(pin, inventory, dlls):
    ffmpeg = pin["ffmpeg_revision"]
    recipes = pin["build_recipes_revision"]
    recipe_root = f"https://github.com/FFmpeg-Builds/FFmpeg-Builds/tree/{recipes}"
    lines = [
        "# FFmpeg source manifest",
        "",
        f"FFmpeg `{pin['version']}`, `{pin['variant']}`, from `{pin['release']}`.",
        "The four DLL SHA-256 values below were checked against this build.",
        "",
        "## Source and build instructions",
        "",
        f"- [FFmpeg source at `{ffmpeg}`](https://github.com/FFmpeg/FFmpeg/tree/{ffmpeg})",
        f"- [FFmpeg-Builds recipes at `{recipes}`]({recipe_root})",
        f"- [Utterlane source ZIP, including both source tarballs and Windows build instructions]({inventory['core_source_url']})",
        f"- [Upstream SDK binary for identification]({pin['url']}) — SHA-256 `{pin['archive_sha256']}`",
        "",
        f"For the original build, select `{pin['variant']}` in the pinned recipes. The distributed Windows ZIP records the actual FFmpeg configuration in `licenses/FFmpeg-build.txt` and carries the LGPL text and third-party notices.",
        "",
    ]
    lines.extend(f"- [{label}]({url})" for label, url in inventory["evidence"])
    lines.extend(["", "## Source coverage", ""])
    if inventory["unresolved"]:
        lines.append("The upstream coordinates below are a provenance index. This document alone is not a verified complete source offering.")
        lines.append("")
        lines.extend(f"- {item}" for item in inventory["unresolved"])
    else:
        lines.append("No unresolved input is recorded in the maintained inventory. The DLL hash check does not verify remote source availability.")
    lines.extend(["", "## Verified DLLs", ""])
    lines.extend(f"- `{name}` — SHA-256 `{digest}`" for name, digest in dlls.items())
    lines.extend([
        "",
        "## Archived third-party inputs",
        "",
        "For a Git coordinate, check out the listed commit and initialize the pinned submodules. Nested paths are relative to that build stage’s source directory. Use the associated recipe for patches and generated files. The archive digests identify the retained snapshots, not the bytes of a fresh upstream checkout.",
    ])
    for archive in inventory["archives"]:
        name = PurePosixPath(archive["url"]).name
        heading = f"`{name}` (former release attachment)" if archive.get("retired") else f"[{name}]({archive['url']})"
        lines.extend(["", f"### {heading}", "", f"SHA-256 `{archive['sha256']}`", ""])
        for snapshot in archive["snapshots"]:
            recipe = snapshot["recipe"]
            lines.append(f"- `sources/{snapshot['name']}` ([recipe]({recipe_root}/{recipe})) — SHA-256 `{snapshot['sha256']}`")
            for path, url, revision in snapshot["upstream"]:
                location = f"`{path}`: " if path != "." else ""
                lines.append(f"  - {location}{upstream_link(url, revision)}")
    return "\n".join(lines) + "\n"


def write_manifest(path, content):
    # Keep an existing manifest intact if verification or writing fails; publish only a complete file.
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as pending:
        temporary = Path(pending.name)
    try:
        temporary.write_bytes(content.encode("utf-8"))
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    payload = parser.add_mutually_exclusive_group(required=True)
    payload.add_argument("--dll-dir", type=Path, help="directory containing the pinned DLLs")
    payload.add_argument("--windows-zip", type=Path, help="packaged Windows ZIP to verify without extracting it")
    parser.add_argument("--pin", type=Path, default=HERE / "ffmpeg-windows-x64.toml")
    parser.add_argument("--inventory", type=Path, default=HERE / "ffmpeg-windows-x64-sources.json")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        with args.pin.open("rb") as source:
            pin = tomllib.load(source)
        inventory = json.loads(args.inventory.read_text(encoding="utf-8"))
        for field, hex_length in INVENTORY_PINS.items():
            if pin[field] != inventory[field] or not re.fullmatch(rf"[a-f0-9]{{{hex_length}}}", pin[field]):
                raise ValueError(f"Inventory does not match {field} in the SDK pin")
        gaps = inventory["unresolved"]
        if not isinstance(gaps, list) or not all(isinstance(item, str) and item.strip() for item in gaps):
            raise ValueError("Inventory unresolved inputs must be a list of non-empty strings")
        dlls = expected_dlls(pin)
        inputs = [args.pin, args.inventory]
        if args.windows_zip is not None:
            inputs.append(args.windows_zip)
        else:
            inputs.extend(args.dll_dir / name for name in dlls)
        output = args.output.resolve()
        if any(output == source.resolve() for source in inputs):
            raise ValueError("The manifest output must be separate from its inputs")
        verify_payload(dlls, args.dll_dir, args.windows_zip)
        write_manifest(args.output, render_manifest(pin, inventory, dlls))
    except (OSError, ValueError, KeyError, zipfile.BadZipFile) as error:
        parser.exit(1, f"FFmpeg source manifest: {error}\n")


if __name__ == "__main__":
    main()
