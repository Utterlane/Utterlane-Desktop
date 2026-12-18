# SPDX-License-Identifier: Apache-2.0
"""Assemble and verify the Unix release archive from a prepared native payload."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import plistlib
import re
import sys
import tarfile
import tomllib

if __package__:
    from .package_windows import (
        REPOSITORY_ROOT, VERSION_PATTERN, PackagerError,
        is_model_weight, is_safe_relative,
    )
else:
    from package_windows import (
        REPOSITORY_ROOT, VERSION_PATTERN, PackagerError,
        is_model_weight, is_safe_relative,
    )


PLATFORMS = ("linux-x64", "macos-arm64", "macos-x64")
PREFIX = "Utterlane-Desktop"
MACOS_DEPLOYMENT_TARGET = "15.0"
CRISPASR_REPOSITORY = "https://github.com/lrq3000/CrispASR.git"
CRISPASR_REVISION = "1e244ee905dcd9dd4153fc8d1078bcaf9f798ce2"
GGML_REPOSITORY = "https://github.com/CrispStrobe/ggml.git"
GGML_REVISION = "7c0a9284329b168cf29642b5c6b4b47abf6094b2"
C2PA_REPOSITORY = "https://github.com/CrispStrobe/c2pa-audio"
CODEC_PIN = REPOSITORY_ROOT / "native/audio-codec/ffmpeg-unix.toml"
EXECUTABLES = {
    "utterlane", "utterlane-audio-codec", "crispasr/crispasr",
    "crispasr/utterlane-speech-worker", "crispasr/utterlane-speaker-stream",
    "hud/kde/utterlane-kde-hud", "native/wayland-hud/utterlane-wlroots-hud",
}
ENGINE_LIBRARIES = ("crispasr", "ggml", "ggml-base", "ggml-cpu")
CODEC_LIBRARIES = ("avformat", "avcodec", "avutil", "swresample")
NATIVE_RECORD = "licenses/native-build.json"
NATIVE_NOTICES = {
    NATIVE_RECORD, "licenses/CrispASR-LICENSE.txt", "licenses/CrispASR-THIRD-PARTY-NOTICES.txt",
    "licenses/FFmpeg-COPYING.LGPLv3", "licenses/FFmpeg-LICENSE.md", "licenses/FFmpeg-build.txt",
    "licenses/FFmpeg-THIRD-PARTY-NOTICES.txt", "licenses/OpenCORE-COPYING.txt", "licenses/OpenCORE-NOTICE.txt",
}
LINUX_HUD = {
    "hud/gnome/utterlane-hud@utterlane.github.io.zip",
    "hud/kde/utterlane-kde-hud", "hud/kde/manifest.json", "hud/kde/Surface.qml",
    "hud/kde/HudView.qml", "hud/kde/view-state.js", "hud/kde/LICENSE-APACHE",
    "hud/kde/lifecycle.py", "native/wayland-hud/utterlane-wlroots-hud",
    "native/wayland-hud/manifest.json", "native/wayland-hud/stage.py",
}
PROJECT_NOTICES = {
    "licenses/GPL-3.0-only.txt": REPOSITORY_ROOT / "licenses/GPL-3.0-only.txt",
    "licenses/Utterlane-Apache-2.0.txt": REPOSITORY_ROOT / "crates/LICENSE-APACHE",
}
WLROOTS_APACHE_NOTICE = "crates/LICENSE-APACHE"  # The existing stage.py resolves this against its package root.


def linux(platform):
    return platform == "linux-x64"


def target_path(platform, path):
    if linux(platform) or path == "manifest.json":
        return path
    directory = "Resources" if path.startswith("licenses/") else "MacOS"
    return f"Utterlane.app/Contents/{directory}/{path}"


def required_payload(platform):
    extension = ".so" if linux(platform) else ".dylib"
    names = (EXECUTABLES - LINUX_HUD) | NATIVE_NOTICES
    names |= {f"crispasr/lib{name}{extension}" for name in ENGINE_LIBRARIES}
    names |= {f"lib{name}{extension}" for name in CODEC_LIBRARIES}
    return names | LINUX_HUD if linux(platform) else names


def versioned_library(platform, name):
    # Keep only aliases/versions of the eight known libraries. Absolute links,
    # build caches and arbitrary new vendor libraries are not package inputs.
    for prefix, libraries in (("crispasr/", ENGINE_LIBRARIES), ("", CODEC_LIBRARIES)):
        base = f"{prefix}lib(?:{'|'.join(libraries)})"
        suffix = r"\.so(?:\.\d+)+" if linux(platform) else r"(?:\.\d+)+\.dylib"
        if re.fullmatch(base + suffix, name):
            return True
    return False


def release_version(path):
    with path.open("rb") as stream:
        package = tomllib.load(stream)["package"]
    if package["name"] != "utterlane-desktop" or not VERSION_PATTERN.fullmatch(package["version"]):
        raise PackagerError("expected the Desktop product version in its Cargo manifest")
    return package["version"]


def check_identity(platform, version, commit, tag):
    if platform not in PLATFORMS or not VERSION_PATTERN.fullmatch(version):
        raise PackagerError("invalid package platform or Desktop version")
    if not re.fullmatch(r"[a-f0-9]{40}", commit):
        raise PackagerError("expected a full source commit SHA")
    if tag is not None and tag != f"v{version}":
        raise PackagerError(f"release tag must be v{version}")


def read_native_record(data, platform, commit):
    record = json.loads(data)
    if (record["platform"], record["source_commit"]) != (platform, commit) or not record["runner"]:
        raise PackagerError("native build record does not match package identity")
    # Model weights are acquired by the application at run time. A native record
    # that claims a model input describes a package this rule forbids, so refuse
    # it instead of letting the receipt attest to bundled weights.
    if claimed := sorted(name for name in record["inputs"] if name.endswith("_model")):
        raise PackagerError(f"native build record must not claim model inputs: {', '.join(claimed)}")
    with CODEC_PIN.open("rb") as stream:
        codec = tomllib.load(stream)
    known_git = {
        "desktop": (commit, None),
        "crispasr": (CRISPASR_REVISION, CRISPASR_REPOSITORY),
        "ggml": (GGML_REVISION, GGML_REPOSITORY),
        "c2pa_audio": (None, C2PA_REPOSITORY),
        "ffmpeg": (codec["ffmpeg"]["revision"], codec["ffmpeg"]["repository"]),
    }
    for component, (revision, url) in known_git.items():
        source = record["inputs"][component]
        if (not re.fullmatch(r"[a-f0-9]{40}", source["revision"]) or not source["source"].startswith("https://")
                or (revision and source["revision"] != revision) or (url and source["source"] != url)):
            raise PackagerError(f"invalid corresponding-source record for {component}")
    if record["inputs"]["ffmpeg"]["tree"] != codec["ffmpeg"]["tree"]:
        raise PackagerError("corresponding-source tree differs for ffmpeg")
    amr = record["inputs"]["opencore_amr"]
    if any(amr.get(key) != codec["opencore_amr"][key] for key in ("version", "url", "bytes", "sha256")):
        raise PackagerError("corresponding-source record differs for opencore_amr")
    rust = record["inputs"]["rust_dependencies"]
    if (rust["archive"] != "cargo-vendor.tar.gz" or rust["bytes"] <= 0
            or not re.fullmatch(r"[a-f0-9]{64}", rust["sha256"])):
        raise PackagerError("invalid corresponding-source record for rust_dependencies")
    return record


def app_plist(version):
    return plistlib.dumps({
        "CFBundleIdentifier": "io.github.utterlane.desktop",
        "CFBundleName": "Utterlane",
        "CFBundleDisplayName": "Utterlane",
        "CFBundleExecutable": "utterlane",
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": version,
        "CFBundleVersion": re.match(r"\d+\.\d+\.\d+", version)[0],
        "LSMinimumSystemVersion": MACOS_DEPLOYMENT_TARGET,
        "NSMicrophoneUsageDescription": "Utterlane uses the microphone to transcribe your speech on this device.",
    })


def package_files(platform, payload):
    if payload.is_symlink() or not payload.is_dir():
        raise PackagerError("expected a regular payload directory")
    required = required_payload(platform)
    files = {}

    staged = set()
    for path in payload.rglob("*"):
        name = path.relative_to(payload).as_posix()
        if path.is_symlink():
            raise PackagerError(f"{name}: links are not portable payload entries")
        if path.is_dir():
            continue
        # The payload is prepared by the build recipe, so a weight here means a
        # staging mistake. Name the rule explicitly instead of reporting only an
        # unexpected file.
        if is_model_weight(name):
            raise PackagerError(f"{name}: model weights are never packaged")
        if not path.is_file() or (name not in required and not versioned_library(platform, name)):
            raise PackagerError(f"{name}: unexpected payload file")
        staged.add(name)
        files[name] = path
    if missing := required - staged:
        raise PackagerError(f"missing payload files: {', '.join(sorted(missing))}")
    files.update(PROJECT_NOTICES)
    if linux(platform):
        files[WLROOTS_APACHE_NOTICE] = REPOSITORY_ROOT / WLROOTS_APACHE_NOTICE
    for name, path in files.items():
        if (not is_safe_relative(name) or not path.is_file() or path.is_symlink()
                or path.stat().st_size == 0):
            raise PackagerError(f"{name}: missing or unusable input")
    return files


def write_bytes(archive, name, data):
    entry = tarfile.TarInfo(name)
    entry.size = len(data)
    archive.addfile(entry, io.BytesIO(data))


def assemble(args):
    platform = args.platform
    version = release_version(args.cargo_manifest)
    check_identity(platform, version, args.source_commit, args.tag)
    files = package_files(platform, args.payload)
    read_native_record(files[NATIVE_RECORD].read_bytes(), platform, args.source_commit)
    root = f"{PREFIX}-{version}-{platform}"
    output = args.output / f"{root}.tar.gz"
    pending = output.with_suffix(".gz.partial")
    if output.exists():
        raise PackagerError(f"output already exists: {output}")

    manifest = {
        "schema": 1, "version": version, "platform": platform,
        "source_commit": args.source_commit, "files": {},
    }
    with tarfile.open(pending, "x:gz", compresslevel=3) as archive:
        for path, source in sorted(files.items()):
            relative = target_path(platform, path)
            entry = tarfile.TarInfo(f"{root}/{relative}")
            entry.mode = 0o755 if path in EXECUTABLES else 0o644
            with source.open("rb") as stream:
                entry.size = os.fstat(stream.fileno()).st_size
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
                stream.seek(0)
                archive.addfile(entry, stream)
            manifest["files"][relative] = {"mode": entry.mode, "bytes": entry.size, "sha256": digest}
        if not linux(platform):
            path = "Utterlane.app/Contents/Info.plist"
            data = app_plist(version)
            write_bytes(archive, f"{root}/{path}", data)
            manifest["files"][path] = {
                "mode": 0o644, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(),
            }
        write_bytes(archive, f"{root}/manifest.json", json.dumps(manifest, indent=2, sort_keys=True).encode())
    verify(pending, platform, args.source_commit, args.tag)
    os.link(pending, output)  # Write once; never replace a concurrent or existing package.
    pending.unlink()
    return output


def verify(path, platform, source_commit, tag):
    seen = {}
    manifest = None
    native_record = None
    with tarfile.open(path, "r|gz") as archive:
        for item in archive:
            if not item.isreg() or not is_safe_relative(item.name) or ":" in item.name:
                raise PackagerError(f"unsafe archive member: {item.name}")
            _, separator, relative = item.name.partition("/")
            if not separator or item.name in seen:
                raise PackagerError(f"duplicate or rootless archive member: {item.name}")
            # Checked before the manifest comparison so a weight entry is named as
            # the rule it breaks, not as a generic digest difference.
            if is_model_weight(relative):
                raise PackagerError(f"{relative}: model weights are never packaged")
            with archive.extractfile(item) as stream:
                if relative in ("manifest.json", target_path(platform, NATIVE_RECORD)):
                    if item.size > 1024 * 1024:
                        raise PackagerError(f"oversized package record: {relative}")
                    data = stream.read()
                    if relative == "manifest.json":
                        if manifest is not None:
                            raise PackagerError("multiple package manifests")
                        manifest = json.loads(data)
                    else:
                        native_record = read_native_record(data, platform, source_commit)
                    digest = hashlib.sha256(data).hexdigest()
                else:
                    digest = hashlib.file_digest(stream, "sha256").hexdigest()
            seen[item.name] = {"mode": item.mode, "bytes": item.size, "sha256": digest}

    if manifest is None or native_record is None:
        raise PackagerError("missing package manifest or native build record")
    check_identity(platform, manifest["version"], source_commit, tag)
    if manifest["schema"] != 1 or (manifest["platform"], manifest["source_commit"]) != (platform, source_commit):
        raise PackagerError("unexpected archive platform, source or manifest schema")
    root = f"{PREFIX}-{manifest['version']}-{platform}"
    expected = manifest["files"]
    if seen.pop(f"{root}/manifest.json", None) is None:
        raise PackagerError("manifest is outside the release root")
    if seen != {f"{root}/{name}": item for name, item in expected.items()}:
        raise PackagerError("archive contents, mode or digest differ from manifest")

    required = required_payload(platform) | PROJECT_NOTICES.keys()
    if linux(platform):
        required.add(WLROOTS_APACHE_NOTICE)
    layout = {
        target_path(platform, name): 0o755 if name in EXECUTABLES else 0o644
        for name in required
    }
    if not linux(platform):
        layout["Utterlane.app/Contents/Info.plist"] = 0o644
    for name, info in expected.items():
        library = name.removeprefix("Utterlane.app/Contents/MacOS/")
        if name not in layout and not versioned_library(platform, library):
            raise PackagerError(f"unexpected archive path: {name}")
        if info["mode"] != layout.get(name, 0o644) or info["bytes"] <= 0:
            raise PackagerError(f"invalid archive file size or mode: {name}")
    if missing := layout.keys() - expected.keys():
        raise PackagerError(f"missing archive entries: {', '.join(sorted(missing))}")
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    build = commands.add_parser("assemble")
    build.add_argument("--payload", type=Path, required=True)
    build.add_argument("--output", type=Path, required=True)
    build.add_argument("--cargo-manifest", type=Path, default=REPOSITORY_ROOT / "crates/desktop/Cargo.toml")
    check = commands.add_parser("verify")
    check.add_argument("archive", type=Path)
    for command in (build, check):
        command.add_argument("--platform", choices=PLATFORMS, required=True)
        command.add_argument("--source-commit", required=True)
        command.add_argument("--tag")
    args = parser.parse_args()
    try:
        if args.command == "assemble":
            print(assemble(args))
        else:
            print(json.dumps(verify(args.archive, args.platform, args.source_commit, args.tag)))
    except (OSError, EOFError, ValueError, KeyError, TypeError, tarfile.TarError, PackagerError) as error:
        parser.exit(1, f"Unix package refused: {error}\n")


if __name__ == "__main__":
    main()
