# SPDX-License-Identifier: Apache-2.0
"""Fixture tests for scripts/package_windows.py.

No real application binary, model, FFmpeg SDK or network access is used. Each test builds its own small artifact tree, then drives the script exactly as a release operator would.
"""
from __future__ import annotations

import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import sys

import pytest


REPOSITORY = Path(__file__).resolve().parents[1]
SCRIPT = REPOSITORY / "scripts" / "package_windows.py"
COMMIT = "0123456789abcdef0123456789abcdef01234567"
SOURCE_URL = "https://example.invalid/utterlane-desktop"
VERSION = "1.2.3"
FOLDER = f"Utterlane-Desktop-{VERSION}-windows-x64"


def load_packager():
    """Load the entry point as a module so fixtures share its exact filename constants."""
    specification = importlib.util.spec_from_file_location("package_windows_under_test", SCRIPT)
    assert specification is not None and specification.loader is not None
    module = importlib.util.module_from_spec(specification)
    sys.modules[specification.name] = module
    specification.loader.exec_module(module)
    return module


PACKAGER = load_packager()
REQUIRED = {
    "utterlane.exe": None,
    "utterlane-audio-codec.exe": None,
    **{name: None for name in PACKAGER.FFMPEG_RUNTIME_DLLS},
    **{f"crispasr/{name}": None for name in PACKAGER.CRISPASR_REQUIRED},
}
# Repository-side licence, notice and source-record inputs. Each tuple is (checkout-relative path, source, package destination).
REPOSITORY_FILES = [
    ("licenses/GPL-3.0-only.txt", PACKAGER.GPL_LICENSE_SOURCE, "LICENSE"),
    *[
        (f"native/audio-codec/licenses/{name}", PACKAGER.FFMPEG_NOTICE_DIR / name, destination)
        for name, destination, _role in PACKAGER.FFMPEG_NOTICE_FILES
    ],
    ("native/audio-codec/ffmpeg-windows-x64-source-record.txt", PACKAGER.FFMPEG_SOURCE_RECORD, "licenses/FFmpeg-SOURCE.txt"),
    ("native/audio-codec/ffmpeg-windows-x64-sources.json", PACKAGER.FFMPEG_SOURCE_INVENTORY, "licenses/FFmpeg-SOURCE-INVENTORY.json"),
]
PACKAGE_NOTICE_SET = {destination for _relative, _source, destination in REPOSITORY_FILES}


def fill(path: Path, marker: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(f"{marker} fixture\n".encode("utf-8") * 8)


class Artifacts:
    """Paths to one complete synthetic input set."""

    def __init__(self, root: Path):
        self.root = root
        self.exe = root / PACKAGER.APP_EXE_NAME
        self.codec = root / PACKAGER.CODEC_EXE_NAME
        self.crispasr = root / "crispasr"
        fill(self.exe, "application")
        fill(self.codec, "codec")
        for name in PACKAGER.FFMPEG_RUNTIME_DLLS:
            fill(root / name, name)
        for name in PACKAGER.CRISPASR_REQUIRED:
            fill(self.crispasr / name, name)

    def by_relative_path(self, relative: str) -> Path:
        if relative == "utterlane.exe":
            return self.exe
        if relative == "utterlane-audio-codec.exe":
            return self.codec
        if relative.startswith("crispasr/"):
            return self.crispasr / relative.split("/", 1)[1]
        return self.root / relative

    def package_arguments(self, output: Path) -> list[str]:
        return [
            "--exe", str(self.exe),
            "--codec", str(self.codec),
            "--crispasr-dir", str(self.crispasr),
            "--version", VERSION,
            "--out", str(output),
            "--source-commit", COMMIT,
            "--source-url", SOURCE_URL,
        ]


@pytest.fixture
def artifacts(tmp_path: Path) -> Artifacts:
    return Artifacts(tmp_path / "artifacts")


def run(*arguments: str, program: Path = SCRIPT) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-B", str(program), *arguments],
        cwd=REPOSITORY,
        capture_output=True,
        text=True,
    )


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_complete_tree_packages_and_verifies(artifacts: Artifacts, tmp_path: Path) -> None:
    output = tmp_path / "release"
    result = run(*artifacts.package_arguments(output), "--zip")
    assert result.returncode == 0, result.stderr

    package = output / FOLDER
    assert package.is_dir()
    manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
    assert manifest["version"] == VERSION
    assert manifest["source_commit"] == COMMIT
    assert manifest["source_url"] == SOURCE_URL
    assert manifest["package"] == FOLDER

    expected = set(REQUIRED) | {"NOTICE", "README.txt"} | PACKAGE_NOTICE_SET
    assert {entry["path"] for entry in manifest["files"]} == expected
    for entry in manifest["files"]:
        path = package / entry["path"]
        assert path.is_file()
        assert entry["bytes"] == path.stat().st_size
        assert entry["sha256"] == digest(path)

    assert (package / "LICENSE").read_bytes() == (REPOSITORY / "licenses" / "GPL-3.0-only.txt").read_bytes()
    assert (package / "licenses" / "FFmpeg-LGPL-3.0.txt").read_bytes() == (REPOSITORY / "native" / "audio-codec" / "licenses" / "FFmpeg-LGPL-3.0.txt").read_bytes()
    assert (package / "licenses" / "FFmpeg-THIRD-PARTY-NOTICES.txt").is_file()
    source_record = (package / "licenses" / "FFmpeg-SOURCE.txt").read_text(encoding="utf-8")
    assert "f20d214787c8032f8f5427e88363e4dec0eb9d41307f34c016a1c76ac466a8fe" in source_record
    assert f"{PACKAGER.CODEC_EXE_NAME}: {artifacts.codec.stat().st_size} bytes, SHA-256 {digest(artifacts.codec)}" in source_record
    assert "GPL-3.0-only" in (package / "NOTICE").read_text(encoding="utf-8")
    assert "LGPL v3" in (package / "NOTICE").read_text(encoding="utf-8")
    assert f"{SOURCE_URL}/tree/{COMMIT}" in (package / "README.txt").read_text(encoding="utf-8")

    archive = output / f"{FOLDER}.zip"
    assert archive.is_file()
    printed = [line.split("ZIP SHA-256:", 1)[1].strip() for line in result.stdout.splitlines() if "ZIP SHA-256:" in line]
    assert printed == [digest(archive)]

    verified = run("--verify-only", str(package))
    assert verified.returncode == 0, verified.stderr
    assert "Verified" in verified.stdout


@pytest.mark.parametrize("relative", sorted(REQUIRED))
def test_each_missing_required_file_refuses_without_package(artifacts: Artifacts, tmp_path: Path, relative: str) -> None:
    artifacts.by_relative_path(relative).unlink()
    output = tmp_path / "release"

    result = run(*artifacts.package_arguments(output))

    assert result.returncode == 1
    assert relative in result.stderr
    assert "Preflight failed; no package was written." in result.stderr
    assert not (output / FOLDER).exists()
    assert not output.exists()


@pytest.mark.parametrize("relative", sorted(relative for relative, _source, _destination in REPOSITORY_FILES))
def test_each_missing_repository_notice_or_source_file_refuses(
    artifacts: Artifacts, tmp_path: Path, relative: str
) -> None:
    """Every GPL, FFmpeg licence, notice, source-record and inventory file is a required input."""
    isolated = tmp_path / "isolated-repository"
    (isolated / "scripts").mkdir(parents=True)
    copied = isolated / "scripts" / "package_windows.py"
    shutil.copy2(SCRIPT, copied)
    destination = ""
    for repository_relative, source, package_destination in REPOSITORY_FILES:
        if repository_relative == relative:
            destination = package_destination
            continue
        target = isolated / repository_relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)
    output = tmp_path / "release"

    result = run(*artifacts.package_arguments(output), program=copied)

    assert result.returncode == 1
    assert f"{destination}: missing" in result.stderr
    assert "Preflight failed; no package was written." in result.stderr
    assert not output.exists()


def test_verify_only_reports_hash_mismatch(artifacts: Artifacts, tmp_path: Path) -> None:
    output = tmp_path / "release"
    assert run(*artifacts.package_arguments(output)).returncode == 0
    package = output / FOLDER

    target = package / "crispasr" / "ggml.dll"
    changed = bytearray(target.read_bytes())
    changed[0] ^= 0xFF
    target.write_bytes(changed)

    result = run("--verify-only", str(package))

    assert result.returncode == 1
    assert "crispasr/ggml.dll" in result.stderr
    assert "SHA-256 mismatch" in result.stderr


def test_verify_only_reports_size_mismatch(artifacts: Artifacts, tmp_path: Path) -> None:
    output = tmp_path / "release"
    assert run(*artifacts.package_arguments(output)).returncode == 0
    package = output / FOLDER

    (package / "utterlane.exe").write_bytes(b"MZ")

    result = run("--verify-only", str(package))

    assert result.returncode == 1
    assert "utterlane.exe: size mismatch" in result.stderr


def test_verify_only_rejects_unlisted_file(artifacts: Artifacts, tmp_path: Path) -> None:
    output = tmp_path / "release"
    assert run(*artifacts.package_arguments(output)).returncode == 0
    package = output / FOLDER

    (package / "stray-debug.dll").write_bytes(b"not part of the release")

    result = run("--verify-only", str(package))

    assert result.returncode == 1
    assert "stray-debug.dll: unexpected file" in result.stderr


def test_existing_package_is_never_overwritten(artifacts: Artifacts, tmp_path: Path) -> None:
    output = tmp_path / "release"
    arguments = artifacts.package_arguments(output)
    assert run(*arguments).returncode == 0

    result = run(*arguments)

    assert result.returncode == 1
    assert "already exists" in result.stderr
