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
    from . import release_update_metadata
    from .package_windows import (
        REPOSITORY_ROOT, VERSION_PATTERN, PackagerError,
        is_model_weight, is_safe_relative,
    )
else:
    import release_update_metadata
    from package_windows import (
        REPOSITORY_ROOT, VERSION_PATTERN, PackagerError,
        is_model_weight, is_safe_relative,
    )


PLATFORMS = ("linux-x64", "macos-arm64", "macos-x64")
PREFIX = "Utterlane-Desktop"
MACOS_DEPLOYMENT_TARGET = "15.0"
CRISPASR_REPOSITORY = "https://github.com/lrq3000/CrispASR.git"
CRISPASR_REVISION = "c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9"
GGML_REPOSITORY = "https://github.com/CrispStrobe/ggml.git"
GGML_REVISION = "b2c04a757044b418009c9ec7b36485429f0b714e"
C2PA_REPOSITORY = "https://github.com/CrispStrobe/c2pa-audio"
CODEC_PIN = REPOSITORY_ROOT / "native/audio-codec/ffmpeg-unix.toml"
DEFAULT_UPDATE_METADATA = REPOSITORY_ROOT / "native/release-update.json"
EXECUTABLES = {
    "utterlane", "utterlane-updater", "utterlane-audio-codec", "crispasr/crispasr",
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
    names |= {"engine.json", "crispasr/LICENSE.txt", "crispasr/THIRD_PARTY_NOTICES.txt"}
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


def validate_identity_contract(identity, platform, version, metadata):
    release_update_metadata.validate_engine_identity(identity)
    release_update_metadata.validate_release_compatibility(metadata, version)
    if identity["platform"] != platform:
        raise PackagerError("engine identity platform differs from the package platform")
    expected_id = release_update_metadata.engine_id(CRISPASR_REVISION, GGML_REVISION)
    if identity["engine_id"] != expected_id:
        raise PackagerError("engine identity does not match the pinned revisions")
    if identity["crispasr_revision"] != CRISPASR_REVISION or identity["ggml_revision"] != GGML_REVISION:
        raise PackagerError("engine identity revisions differ from the pinned release revisions")
    if identity["min_app_version"] != metadata["engine_min_app_version"]:
        raise PackagerError("engine identity min_app_version differs from release metadata")
    return identity


def payload_identity(payload, platform, version, metadata):
    identity, _ = release_update_metadata.read_engine_identity(payload)
    return validate_identity_contract(identity, platform, version, metadata)


def assemble(args):
    platform = args.platform
    version = release_version(args.cargo_manifest)
    check_identity(platform, version, args.source_commit, args.tag)
    metadata_path = getattr(args, "update_metadata", None) or DEFAULT_UPDATE_METADATA
    metadata = release_update_metadata.load_release_metadata(Path(metadata_path))
    identity = payload_identity(args.payload, platform, version, metadata)
    files = package_files(platform, args.payload)
    read_native_record(files[NATIVE_RECORD].read_bytes(), platform, args.source_commit)
    root = f"{PREFIX}-{version}-{platform}"
    output = args.output / f"{root}.tar.gz"
    engine_output = args.output / release_update_metadata.engine_archive_name(
        identity["engine_id"], platform
    )
    pending = output.with_suffix(".gz.partial")
    if output.exists():
        raise PackagerError(f"output already exists: {output}")
    if engine_output.exists() or engine_output.is_symlink():
        raise PackagerError(f"output already exists: {engine_output}")

    manifest = {
        "schema": 1, "version": version, "platform": platform,
        "source_commit": args.source_commit, "files": {},
    }
    created_engine = None
    try:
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
        verify(pending, platform, args.source_commit, args.tag, metadata_path)
        created_engine, _bytes, _sha = release_update_metadata.create_engine_archive(
            args.payload, args.output
        )
        os.link(pending, output)  # Write once; never replace a concurrent or existing package.
        pending.unlink()
        return output
    except BaseException:
        try:
            pending.unlink()
        except FileNotFoundError:
            pass
        if created_engine is not None:
            try:
                created_engine.unlink()
            except FileNotFoundError:
                pass
        raise


def verify(path, platform, source_commit, tag, metadata_path=None):
    seen = {}
    manifest = None
    native_record = None
    identity_bytes = None
    engine_relative = target_path(platform, "engine.json")
    metadata_file = Path(metadata_path or DEFAULT_UPDATE_METADATA)
    metadata = release_update_metadata.load_release_metadata(metadata_file)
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
                if relative in ("manifest.json", target_path(platform, NATIVE_RECORD), engine_relative):
                    if item.size > 4 * 1024 * 1024:
                        raise PackagerError(f"oversized package record: {relative}")
                    data = stream.read()
                    if relative == "manifest.json":
                        if manifest is not None:
                            raise PackagerError("multiple package manifests")
                        manifest = json.loads(data)
                    elif relative == target_path(platform, NATIVE_RECORD):
                        native_record = read_native_record(data, platform, source_commit)
                    else:
                        if identity_bytes is not None:
                            raise PackagerError("multiple engine identity records")
                        identity_bytes = data
                    digest = hashlib.sha256(data).hexdigest()
                else:
                    digest = hashlib.file_digest(stream, "sha256").hexdigest()
            seen[item.name] = {"mode": item.mode, "bytes": item.size, "sha256": digest}

    if manifest is None or native_record is None or identity_bytes is None:
        raise PackagerError("missing package manifest, engine identity or native build record")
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

    try:
        identity = json.loads(identity_bytes)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise PackagerError(f"malformed engine.json: {error}") from error
    validate_identity_contract(identity, platform, manifest["version"], metadata)
    engine_prefix = "" if linux(platform) else "Utterlane.app/Contents/MacOS/"
    archived_engine = {}
    for name, info in seen.items():
        relative = name.removeprefix(f"{root}/")
        if relative.startswith(engine_prefix):
            payload_relative = relative.removeprefix(engine_prefix)
            if payload_relative.startswith("crispasr/"):
                archived_engine[payload_relative] = info
    expected_engine = {entry["path"]: entry for entry in identity["files"]}
    if set(archived_engine) != set(expected_engine):
        missing = sorted(set(expected_engine) - set(archived_engine))
        extra = sorted(set(archived_engine) - set(expected_engine))
        raise PackagerError(
            f"engine archive inventory differs (missing {missing}, extra {extra})"
        )
    for relative, entry in expected_engine.items():
        actual = archived_engine[relative]
        if (
            actual["bytes"] != entry["bytes"]
            or actual["sha256"] != entry["sha256"]
            or actual["mode"] != entry["mode"]
        ):
            raise PackagerError(f"{relative}: engine inventory bytes, SHA-256 or mode differ")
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
        command.add_argument("--update-metadata", type=Path, default=DEFAULT_UPDATE_METADATA)
    args = parser.parse_args()
    try:
        if args.command == "assemble":
            print(assemble(args))
        else:
            print(json.dumps(verify(args.archive, args.platform, args.source_commit, args.tag, args.update_metadata)))
    except (OSError, EOFError, ValueError, KeyError, TypeError, tarfile.TarError, PackagerError) as error:
        parser.exit(1, f"Unix package refused: {error}\n")


if __name__ == "__main__":
    main()
