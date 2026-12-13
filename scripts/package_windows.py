# SPDX-License-Identifier: Apache-2.0
"""Assemble and verify a complete Windows x64 release folder for Utterlane Desktop.

The application and the bundled speech engine discover their helpers by exact filename beside the executable, not through PATH or an installer registry. A release folder is therefore only useful when every one of those files exists at the exact relative path the code expects. This script refuses to write a package until the complete input set is present, records byte sizes and SHA-256 digests in manifest.json, optionally writes a ZIP archive, and can verify an assembled folder without modifying it.

The four FFmpeg DLLs are required because the pinned Windows FFmpeg SDK is a shared build: utterlane-audio-codec.exe cannot start without its matching avcodec, avformat, avutil and swresample libraries beside it. Shipping the worker alone would make codec features appear available and then fail at the first import or M4A export. Qualification against the pinned SDK hashes remains the job of native/audio-codec/README.md and its pin file.

The CrispASR bundle is three complete engines, one per CPU instruction-set tier. The application launches the most capable engine the host CPU supports and falls back to the generic x86-64 one, so a package built on an AVX-512 runner still starts on a CPU without AVX-512. Each tier is a full copy because the executables import ggml-cpu.dll by name from their own directory; the packager refuses a package whose tiers share one binary.

A release package never carries speech or speaker model weights. The application obtains a model only when the user asks for one, directly from its Hugging Face repository at a pinned revision, and verifies the complete size and SHA-256 against the runtime catalog pin in crates/local-asr/src/catalog.rs. Shipping the same 781 MB of weights here inflated the 0.31.1-0.32.2 archives to about 810-847 MB without making first run work: the application looked beside itself for helpers but never for models. The packager therefore refuses any .gguf input, any .gguf that reaches the build tree, and any manifest or folder entry that names one.

Python 3.9 or later is sufficient for this script; the Unix packagers require 3.11 for tomllib.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import uuid
import zipfile


# The application resolves this exact filename beside itself in crates/local-asr/src/media.rs.
APP_EXE_NAME = "utterlane.exe"
# The same module resolves this exact worker name; the loader then needs the shared FFmpeg DLLs beside it.
CODEC_EXE_NAME = "utterlane-audio-codec.exe"
# Keep in step with native/audio-codec/ffmpeg-windows-x64.toml [dll_sha256]. The names are not resolved by Rust code but by the Windows loader when the worker starts.
FFMPEG_RUNTIME_DLLS = (
    "avcodec-62.dll",
    "avformat-62.dll",
    "avutil-60.dll",
    "swresample-6.dll",
)
# Every file of one complete bundled engine. A tier is a full copy because the
# executables import ggml-cpu.dll by name and Windows resolves that name beside
# the executable; only the instruction set compiled into the build differs.
CRISPASR_ENGINE_FILES = (
    "crispasr.dll",
    "crispasr.exe",
    "ggml.dll",
    "ggml-base.dll",
    "ggml-cpu.dll",
    "msvcp140.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "vcomp140.dll",
    "utterlane-speech-worker.exe",
    "utterlane-speaker-stream.exe",
)
# Optimized engine tiers, by package subdirectory under crispasr/. The generic
# x86-64 baseline stays directly in crispasr/, which is also the layout older
# packages used. Keep in step with crates/local-asr/src/cpu.rs (CpuTier), the
# native/tiers/*.cmake tier files and the release workflow.
CRISPASR_TIERS = ("avx2", "avx512")
# The complete working CrispASR bundle. crates/local-asr/src/lib.rs resolves
# crispasr/crispasr.exe (or one tier deeper), resident.rs resolves
# utterlane-speech-worker.exe and speaker_stream.rs resolves
# utterlane-speaker-stream.exe beside the chosen engine. The remaining files are
# the engine's own runtime and notices.
CRISPASR_REQUIRED = (
    *CRISPASR_ENGINE_FILES,
    "LICENSE.txt",
    "THIRD_PARTY_NOTICES.txt",
)
PACKAGE_PREFIX = "Utterlane-Desktop"
PLATFORM = "windows-x64"
SCHEMA = 1
REPOSITORY_ROOT = Path(__file__).resolve().parents[1]
GPL_LICENSE_SOURCE = REPOSITORY_ROOT / "licenses" / "GPL-3.0-only.txt"
# The approved FFmpeg distribution notice set, captured from the pinned SDK and the maintained source inventory. A missing file is a packaging refusal, not a warning.
FFMPEG_NOTICE_DIR = REPOSITORY_ROOT / "native" / "audio-codec" / "licenses"
FFMPEG_SOURCE_RECORD = REPOSITORY_ROOT / "native" / "audio-codec" / "ffmpeg-windows-x64-source-record.txt"
FFMPEG_SOURCE_INVENTORY = REPOSITORY_ROOT / "native" / "audio-codec" / "ffmpeg-windows-x64-sources.json"
FFMPEG_NOTICE_FILES = (
    ("FFmpeg-LGPL-3.0.txt", "licenses/FFmpeg-LGPL-3.0.txt", "FFmpeg LGPL v3 license text from the pinned SDK"),
    ("FFmpeg-LICENSE.md", "licenses/FFmpeg-LICENSE.md", "FFmpeg licensing explanation at the pinned revision"),
    ("FFmpeg-build.txt", "licenses/FFmpeg-build.txt", "captured FFmpeg build configuration"),
    ("FFmpeg-THIRD-PARTY-NOTICES.txt", "licenses/FFmpeg-THIRD-PARTY-NOTICES.txt", "third-party component notices"),
    ("FFmpeg-Builds-MIT.txt", "licenses/FFmpeg-Builds-MIT.txt", "FFmpeg-Builds build-tooling license"),
)
# A release package must never contain model weights. The runtime catalog pin in
# crates/local-asr/src/catalog.rs is the only authority for a model's provenance;
# the packager enforces the rule here rather than trusting a caller to omit them.
MODEL_WEIGHT_SUFFIX = ".gguf"
VERSION_PATTERN = re.compile(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?")
COMMIT_PATTERN = re.compile(r"[0-9a-f]{7,40}")
HASH_CHUNK = 1024 * 1024


class PackagerError(Exception):
    """A refusal that must leave the output directory without a package."""


class PreflightError(PackagerError):
    def __init__(self, problems: list[str]):
        self.problems = problems
        super().__init__(f"{len(problems)} required item(s) are missing or unusable")


class VerificationError(PackagerError):
    def __init__(self, problems: list[str]):
        self.problems = problems
        super().__init__(f"{len(problems)} verification problem(s)")


@dataclass(frozen=True)
class SourceFile:
    """One input copied to an exact package-relative destination."""

    source: Path
    destination: str
    role: str


@dataclass(frozen=True)
class PackageSpec:
    version: str
    exe: Path
    codec: Path
    crispasr_dir: Path
    output_root: Path
    source_commit: str
    source_url: str
    source_dirty: bool
    make_zip: bool

    @property
    def folder_name(self) -> str:
        return f"{PACKAGE_PREFIX}-{self.version}-{PLATFORM}"

    @property
    def package_dir(self) -> Path:
        return self.output_root / self.folder_name

    @property
    def zip_path(self) -> Path:
        return self.output_root / f"{self.folder_name}.zip"


@dataclass(frozen=True)
class BuildResult:
    package_dir: Path
    manifest_path: Path
    file_count: int
    total_bytes: int
    zip_path: Path | None
    zip_sha256: str | None


def sha256_file(path: Path) -> str:
    """Hash a file without loading a potentially large binary into memory."""
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(HASH_CHUNK):
            digest.update(chunk)
    return digest.hexdigest()


def human_bytes(count: int) -> str:
    value = float(count)
    for unit in ("B", "KiB", "MiB", "GiB"):
        if value < 1024 or unit == "GiB":
            return f"{value:.0f} {unit}" if unit == "B" else f"{value:.1f} {unit}"
        value /= 1024
    raise AssertionError("unreachable")


def is_model_weight(name: str) -> bool:
    """True for a package-relative path that names model weights.

    The rule is enforced by name, on every path a release could publish, because
    a release must never carry a GGUF file. The check does not inspect content:
    an unrelated file renamed to a non-weight name is not a model-weight case.
    """
    return name.lower().endswith(MODEL_WEIGHT_SUFFIX)


def write_utf8(path: Path, text: str) -> None:
    """Write deterministic UTF-8 text with LF endings on every host."""
    with path.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)


def git(repository: Path, *arguments: str) -> str | None:
    """Return stripped Git output, or None when Git cannot answer."""
    try:
        completed = subprocess.run(
            ["git", "-C", str(repository), *arguments],
            check=False,
            capture_output=True,
            text=True,
        )
    except OSError:
        return None
    if completed.returncode != 0:
        return None
    return completed.stdout.strip()


def default_source_commit() -> str | None:
    value = git(REPOSITORY_ROOT, "rev-parse", "HEAD")
    if value and COMMIT_PATTERN.fullmatch(value):
        return value
    return None


def default_source_url() -> str | None:
    """Normalise the origin remote into a browsable HTTPS repository URL."""
    remote = git(REPOSITORY_ROOT, "config", "--get", "remote.origin.url")
    if not remote:
        return None
    if remote.startswith("git@") and ":" in remote:
        host, path = remote[4:].split(":", 1)
        remote = f"https://{host}/{path}"
    elif remote.startswith("ssh://"):
        without_scheme = remote[len("ssh://") :]
        if "@" in without_scheme:
            without_scheme = without_scheme.split("@", 1)[1]
        host, _, path = without_scheme.partition("/")
        remote = f"https://{host}/{path}"
    remote = remote.removesuffix(".git").rstrip("/")
    if remote.startswith(("https://", "http://")):
        return remote
    return None


def source_is_dirty() -> bool:
    value = git(REPOSITORY_ROOT, "status", "--porcelain", "--untracked-files=normal")
    return bool(value)


def required_sources(spec: PackageSpec) -> list[SourceFile]:
    """Describe every file the release must contain, in stable order."""
    sources = [
        SourceFile(spec.exe, APP_EXE_NAME, "Windows application executable"),
        SourceFile(spec.codec, CODEC_EXE_NAME, "FFmpeg audio codec worker"),
    ]
    sources.extend(
        SourceFile(spec.codec.parent / name, name, "FFmpeg runtime library for the codec worker")
        for name in FFMPEG_RUNTIME_DLLS
    )
    sources.extend(
        SourceFile(spec.crispasr_dir / name, f"crispasr/{name}", "bundled CrispASR runtime file")
        for name in CRISPASR_REQUIRED
    )
    for tier in CRISPASR_TIERS:
        sources.extend(
            SourceFile(
                spec.crispasr_dir / tier / name,
                f"crispasr/{tier}/{name}",
                f"bundled CrispASR {tier} engine, selected at startup when this CPU supports it",
            )
            for name in CRISPASR_ENGINE_FILES
        )
    sources.append(SourceFile(GPL_LICENSE_SOURCE, "LICENSE", "GPL-3.0-only license text"))
    sources.extend(
        SourceFile(FFMPEG_NOTICE_DIR / name, destination, role)
        for name, destination, role in FFMPEG_NOTICE_FILES
    )
    sources.append(SourceFile(FFMPEG_SOURCE_RECORD, "licenses/FFmpeg-SOURCE.txt", "FFmpeg source record"))
    sources.append(
        SourceFile(FFMPEG_SOURCE_INVENTORY, "licenses/FFmpeg-SOURCE-INVENTORY.json", "FFmpeg source inventory")
    )
    return sources


def preflight(spec: PackageSpec, sources: list[SourceFile]) -> None:
    """Check every input and output precondition before creating anything.

    All problems are collected so an operator sees one complete list instead of fixing files one run at a time.
    """
    problems: list[str] = []
    destinations: set[str] = set()

    for item in sources:
        if not item.source.exists():
            problems.append(f"{item.destination}: missing ({item.source})")
            continue
        if not item.source.is_file():
            problems.append(f"{item.destination}: not a regular file ({item.source})")
            continue
        if item.source.stat().st_size == 0:
            problems.append(f"{item.destination}: empty file ({item.source})")
            continue

    for item in sources:
        if item.destination in destinations:
            problems.append(f"{item.destination}: duplicate destination in the manifest")
        destinations.add(item.destination)
        # Model weights belong to the runtime download path, never to a release
        # package. Refusing before anything is written keeps a mistake out of a
        # published archive even if a future input set adds one.
        if is_model_weight(item.destination) or is_model_weight(item.source.name):
            problems.append(f"{item.destination}: model weights are never packaged ({item.source})")

    # The tiers must be three different builds. A loop or copy-paste mistake that
    # reuses one ggml-cpu.dll would ship the AVX-512 engine in the baseline
    # directory and reproduce the very regression this package layout prevents,
    # while every file-existence and archive check still passed.
    distinct: dict[str, str] = {}
    for tier in ("", *CRISPASR_TIERS):
        module = spec.crispasr_dir / tier / "ggml-cpu.dll" if tier else spec.crispasr_dir / "ggml-cpu.dll"
        if module.is_file():
            distinct[f"crispasr/{tier + '/' if tier else ''}ggml-cpu.dll"] = sha256_file(module)
    if len(set(distinct.values())) != len(distinct):
        problems.append(
            "the three engine tiers must ship three different ggml-cpu.dll builds: "
            + ", ".join(sorted(distinct))
        )

    if spec.package_dir.exists():
        problems.append(f"{spec.package_dir}: output package already exists; choose another --out or remove it explicitly")
    if spec.make_zip and spec.zip_path.exists():
        problems.append(f"{spec.zip_path}: output archive already exists; choose another --out or remove it explicitly")

    if problems:
        raise PreflightError(problems)


def notice_text(spec: PackageSpec) -> str:
    tree = f"{spec.source_url}/tree/{spec.source_commit}"
    archive = f"{spec.source_url}/archive/{spec.source_commit}.tar.gz"
    return f"""UTTERLANE DESKTOP {spec.version} - WINDOWS X64

Distribution license
  utterlane.exe links crates/platform-actions under GPL-3.0-only. It is distributed under GPL-3.0-only; the complete license text is in LICENSE. Other original Utterlane production source retains its Apache-2.0 grant.

Corresponding source for this build
  Source commit: {spec.source_commit}
  {tree}
  {archive}

  This is the corresponding source for the exact binaries in this package. If the location becomes unavailable, the distributor must provide the same source on request, as GPL-3.0-only requires.

Bundled components
  - CrispASR engine and helpers: MIT. See crispasr/LICENSE.txt and crispasr/THIRD_PARTY_NOTICES.txt.
    The package carries three complete engines, and the application launches the most capable one
    this CPU supports: crispasr/ (generic x86-64 baseline), crispasr/avx2/ (AVX2, FMA, F16C, BMI2)
    and crispasr/avx512/ (AVX-512F). A machine that supports neither optimized tier still runs the
    baseline engine, so no package requires AVX2 or AVX-512.
  - utterlane-audio-codec.exe: original Apache-2.0 source in native/audio-codec.
  - FFmpeg shared libraries ({", ".join(FFMPEG_RUNTIME_DLLS)}): LGPL v3 build. The complete LGPL text is in licenses/FFmpeg-LGPL-3.0.txt. The build configuration, third-party notices, upstream source index and exact SDK checksum are in licenses/FFmpeg-build.txt, licenses/FFmpeg-THIRD-PARTY-NOTICES.txt, licenses/FFmpeg-SOURCE-INVENTORY.json and licenses/FFmpeg-SOURCE.txt.

Model weights
  No speech or speaker model is included in this package. The application downloads a model only after an
  explicit choice in Settings, from the pinned Hugging Face repository and revision, and verifies its complete
  size and SHA-256 before use. A model keeps its own terms; the repository's native/models/licenses/ folder
  records the license text and model card for the models the catalog offers.
"""


def readme_text(spec: PackageSpec) -> str:
    tree = f"{spec.source_url}/tree/{spec.source_commit}"
    return f"""Utterlane Desktop {spec.version} - Windows x64
============================================================

Run utterlane.exe from this folder. Keep the folder together: the application looks for its speech engine and codec helpers beside the executable, never on PATH.

Contents
  utterlane.exe                  Main application.
  utterlane-audio-codec.exe      FFmpeg worker for compressed imports and M4A export.
  avcodec/avformat/avutil/swresample DLLs
                                 Shared libraries the codec worker loads at startup.
  crispasr/                      Generic x86-64 CrispASR engine, speech worker, speaker worker and notices.
  crispasr/avx2/, crispasr/avx512/
                                 The same engine built for newer CPUs. The application launches the
                                 best one this CPU can run and falls back to the generic engine, so
                                 no AVX2 or AVX-512 support is required.
  licenses/                      FFmpeg licenses, build configuration, third-party notices,
                                 source record and source inventory.
  LICENSE                        GPL-3.0-only license text.
  NOTICE                         Distribution terms and corresponding-source pointer.
  manifest.json                  Byte size and SHA-256 for every packaged file.

Models
  No model weights are included. On first use, Settings -> Models offers a catalog download from the
  pinned Hugging Face repository, verified by complete size and SHA-256, or you can select a local GGUF
  file you already have. Recognition works offline once a model is available.

License and source
  utterlane.exe is GPL-3.0-only because it links crates/platform-actions. The corresponding source for this build is:
    {tree}

  See NOTICE for the other bundled components and their terms.
"""


def source_record_text(spec: PackageSpec, package_root: Path) -> str:
    """Append the exact packaged worker and DLL receipts to the committed source record."""
    template = FFMPEG_SOURCE_RECORD.read_text(encoding="utf-8").rstrip()
    lines = [
        template,
        "",
        "Packaged binaries",
        f"  Package version: {spec.version}",
        f"  Source commit: {spec.source_commit}",
    ]
    for name in (CODEC_EXE_NAME, *FFMPEG_RUNTIME_DLLS):
        path = package_root / name
        lines.append(f"  {name}: {path.stat().st_size} bytes, SHA-256 {sha256_file(path)}")
    return "\n".join(lines) + "\n"


def build(spec: PackageSpec) -> BuildResult:
    """Preflight, assemble in a temporary sibling, then publish by rename."""
    sources = required_sources(spec)
    preflight(spec, sources)

    root_existed = spec.output_root.exists()
    spec.output_root.mkdir(parents=True, exist_ok=True)

    temporary = spec.output_root / f".{spec.folder_name}.tmp-{uuid.uuid4().hex}"
    temporary_zip = spec.output_root / f".{spec.folder_name}.zip.tmp-{uuid.uuid4().hex}"
    try:
        temporary.mkdir()
        for item in sources:
            destination = temporary / item.destination
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(item.source, destination)

        # Defence in depth: the preflight rejected weight destinations, but the
        # assembled tree is what becomes the release. Refuse before any generated
        # file or manifest is written so a rogue input cannot be published.
        weights = sorted(
            path.relative_to(temporary).as_posix()
            for path in temporary.rglob("*")
            if path.is_file() and is_model_weight(path.name)
        )
        if weights:
            raise PackagerError(f"model weights are never packaged: {', '.join(weights)}")

        write_utf8(temporary / "NOTICE", notice_text(spec))
        write_utf8(temporary / "README.txt", readme_text(spec))
        write_utf8(temporary / "licenses" / "FFmpeg-SOURCE.txt", source_record_text(spec, temporary))

        entries = []
        total_bytes = 0
        packaged = (path for path in temporary.rglob("*") if path.is_file() and path.name != "manifest.json")
        for path in sorted(packaged, key=lambda item: item.relative_to(temporary).as_posix()):
            relative = path.relative_to(temporary).as_posix()
            size = path.stat().st_size
            total_bytes += size
            entries.append({"path": relative, "bytes": size, "sha256": sha256_file(path)})

        manifest = {
            "schema": SCHEMA,
            "package": spec.folder_name,
            "version": spec.version,
            "platform": PLATFORM,
            "source_commit": spec.source_commit,
            "source_url": spec.source_url,
            "source_dirty": spec.source_dirty,
            "built_utc": datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z"),
            "files": entries,
        }
        write_utf8(temporary / "manifest.json", json.dumps(manifest, indent=2) + "\n")

        zip_sha256 = None
        if spec.make_zip:
            write_zip(temporary, temporary_zip, spec.folder_name)
            zip_sha256 = sha256_file(temporary_zip)

        # Publish only after the folder and optional archive are complete. A rename on the same volume leaves no partially populated package directory.
        os.replace(temporary, spec.package_dir)
        if spec.make_zip:
            os.replace(temporary_zip, spec.zip_path)

        return BuildResult(
            package_dir=spec.package_dir,
            manifest_path=spec.package_dir / "manifest.json",
            file_count=len(entries),
            total_bytes=total_bytes,
            zip_path=spec.zip_path if spec.make_zip else None,
            zip_sha256=zip_sha256,
        )
    except BaseException:
        shutil.rmtree(temporary, ignore_errors=True)
        try:
            temporary_zip.unlink()
        except FileNotFoundError:
            pass
        if not root_existed:
            try:
                spec.output_root.rmdir()
            except OSError:
                pass
        raise


def write_zip(source_dir: Path, archive_path: Path, archive_root: str) -> None:
    """Write the archive with the release folder as its single top-level directory."""
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        packaged = (path for path in source_dir.rglob("*") if path.is_file())
        for path in sorted(packaged, key=lambda item: item.relative_to(source_dir).as_posix()):
            relative = path.relative_to(source_dir).as_posix()
            archive.write(path, f"{archive_root}/{relative}")


def is_safe_relative(value: object) -> bool:
    if not isinstance(value, str) or not value:
        return False
    if "\\" in value or value.startswith("/"):
        return False
    parts = value.split("/")
    return all(part not in ("", ".", "..") for part in parts)


def verify(root: Path) -> tuple[dict, int, int]:
    """Compare every manifest entry with the folder and reject unlisted files."""
    manifest_path = root / "manifest.json"
    if not manifest_path.is_file():
        raise VerificationError([f"manifest.json: missing from {root}"])
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise VerificationError([f"manifest.json: cannot be read ({error})"]) from error

    entries = manifest.get("files")
    if not isinstance(entries, list) or not entries:
        raise VerificationError(["manifest.json: files must be a non-empty list"])

    problems: list[str] = []
    expected: set[str] = {"manifest.json"}
    verified_bytes = 0

    for entry in entries:
        if not isinstance(entry, dict) or not is_safe_relative(entry.get("path")):
            problems.append(f"manifest.json: unsafe or invalid path entry {entry!r}")
            continue
        relative = entry["path"]
        expected.add(relative)
        path = root / relative
        if is_model_weight(relative):
            problems.append(f"{relative}: model weights are never packaged")
            continue
        if not path.is_file():
            problems.append(f"{relative}: missing")
            continue
        size = path.stat().st_size
        if not isinstance(entry.get("bytes"), int) or size != entry["bytes"]:
            problems.append(f"{relative}: size mismatch (manifest {entry.get('bytes')}, file {size})")
            continue
        if not isinstance(entry.get("sha256"), str):
            problems.append(f"{relative}: manifest has no valid SHA-256")
            continue
        actual = sha256_file(path)
        if actual != entry["sha256"]:
            problems.append(f"{relative}: SHA-256 mismatch (manifest {entry['sha256']}, file {actual})")
            continue
        verified_bytes += size

    present = (path for path in root.rglob("*") if path.is_file())
    for path in sorted(present, key=lambda item: item.relative_to(root).as_posix()):
        relative = path.relative_to(root).as_posix()
        if is_model_weight(relative):
            problems.append(f"{relative}: model weights are never packaged")
        elif relative not in expected:
            problems.append(f"{relative}: unexpected file not listed in manifest.json")

    if problems:
        raise VerificationError(problems)
    return manifest, len(entries), verified_bytes


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(
        description="Assemble or verify a complete Utterlane Desktop Windows x64 release folder.",
        epilog="Preflight checks every runtime file before writing anything; a failed run leaves no package directory.",
    )
    result.add_argument("--exe", type=Path, help="release utterlane.exe to package")
    result.add_argument("--codec", type=Path, help="utterlane-audio-codec.exe built from native/audio-codec; its four FFmpeg DLLs must be beside it")
    result.add_argument("--crispasr-dir", type=Path, help="working CrispASR bundle: the generic engine beside its avx2/ and avx512/ engine directories")
    result.add_argument("--version", help="release version, for example 0.30.0")
    result.add_argument("--out", type=Path, help="directory that receives Utterlane-Desktop-<version>-windows-x64")
    result.add_argument("--zip", action="store_true", help="also write and hash the release ZIP")
    result.add_argument("--source-commit", help="source commit for the binaries; defaults to Git HEAD")
    result.add_argument("--source-url", help="repository URL used in NOTICE and README; defaults to origin")
    result.add_argument("--verify-only", type=Path, metavar="DIR", help="verify an assembled folder against its manifest.json without modifying it")
    return result


def resolve_spec(arguments: argparse.Namespace) -> PackageSpec:
    missing_inputs = [
        name
        for name, value in (
            ("--exe", arguments.exe),
            ("--codec", arguments.codec),
            ("--crispasr-dir", arguments.crispasr_dir),
            ("--version", arguments.version),
            ("--out", arguments.out),
        )
        if value is None
    ]
    if missing_inputs:
        raise PackagerError(f"missing required packaging input(s): {', '.join(missing_inputs)}")
    if not VERSION_PATTERN.fullmatch(arguments.version):
        raise PackagerError(f"--version must be a plain version such as 0.30.0, not {arguments.version!r}")

    commit = arguments.source_commit or default_source_commit()
    if not commit or not COMMIT_PATTERN.fullmatch(commit):
        raise PackagerError("cannot determine the source commit; pass --source-commit with a 7-40 character lowercase Git hash")
    url = (arguments.source_url or default_source_url() or "").rstrip("/")
    if not url.startswith(("https://", "http://")):
        raise PackagerError("cannot determine the source URL; pass --source-url with an http(s) repository URL")

    return PackageSpec(
        version=arguments.version,
        exe=arguments.exe.expanduser().resolve(),
        codec=arguments.codec.expanduser().resolve(),
        crispasr_dir=arguments.crispasr_dir.expanduser().resolve(),
        output_root=arguments.out.expanduser().resolve(),
        source_commit=commit,
        source_url=url,
        # An explicit --source-commit names the binaries' source, but it must not hide packaging from a dirty worktree.
        source_dirty=source_is_dirty(),
        make_zip=arguments.zip,
    )


def report_preflight_failure(error: PreflightError) -> None:
    print("Preflight failed; no package was written.", file=sys.stderr)
    print(f"{len(error.problems)} required item(s) are missing or unusable:", file=sys.stderr)
    for problem in error.problems:
        print(f"  - {problem}", file=sys.stderr)


def report_verification_failure(error: VerificationError) -> None:
    print("Verification failed.", file=sys.stderr)
    print(f"{len(error.problems)} problem(s):", file=sys.stderr)
    for problem in error.problems:
        print(f"  - {problem}", file=sys.stderr)


def main(argv: list[str] | None = None) -> int:
    arguments = parser().parse_args(argv)

    if arguments.verify_only is not None:
        packaging_arguments = [
            arguments.exe,
            arguments.codec,
            arguments.crispasr_dir,
            arguments.version,
            arguments.out,
        ]
        if any(value is not None for value in packaging_arguments) or arguments.zip:
            parser().error("--verify-only cannot be combined with packaging inputs")
        try:
            manifest, count, total = verify(arguments.verify_only.expanduser().resolve())
        except VerificationError as error:
            report_verification_failure(error)
            return 1
        print(f"Verified {count} files ({human_bytes(total)}) in {arguments.verify_only.expanduser().resolve()}")
        print(f"  version {manifest.get('version')}  source {manifest.get('source_commit')}")
        return 0

    try:
        spec = resolve_spec(arguments)
    except PackagerError as error:
        print(f"Refused: {error}", file=sys.stderr)
        return 1

    try:
        result = build(spec)
    except PreflightError as error:
        report_preflight_failure(error)
        return 1
    except PackagerError as error:
        print(f"Refused: {error}", file=sys.stderr)
        return 1
    except OSError as error:
        print(f"Packaging failed; no complete package was published: {error}", file=sys.stderr)
        return 1

    if spec.source_dirty:
        print("Warning: the worktree had uncommitted changes; manifest.json records source_dirty=true.", file=sys.stderr)
    print(f"Package written: {result.package_dir}")
    print(f"  files {result.file_count}  bytes {result.total_bytes} ({human_bytes(result.total_bytes)})")
    print(f"  manifest {result.manifest_path}")
    if result.zip_path is not None:
        print(f"  zip {result.zip_path}")
        print(f"  ZIP SHA-256: {result.zip_sha256}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
