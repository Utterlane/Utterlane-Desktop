# SPDX-License-Identifier: Apache-2.0
"""Build and verify a complete local Utterlane Desktop release for the current host.

This is the local release entry point. It orchestrates the existing pinned
recipes instead of replacing them: Windows x64 builds use the build-scratch
Cargo lanes, the native/tiers CMake configuration and the existing Windows
codec, packaging and verification helpers; Linux and macOS dispatch to the
existing native Unix build and runtime verification recipes on their matching
hosts. The Windows x64 path is offline and uses only existing pinned local
inputs; Unix dispatch preserves the existing recipe's approved acquisition
behavior. It never installs tools, publishes, signs, tags or bumps a version.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass, field
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform as host
import re
import shutil
import subprocess
import sys
import time
from types import SimpleNamespace
from typing import Any, Sequence
from urllib.parse import urlparse
import uuid
import zipfile

if __package__:
    from . import build_scratch, package_unix, package_windows, release_update_metadata, windows_codec_release
else:
    import build_scratch
    import package_unix
    import package_windows
    import release_update_metadata
    import windows_codec_release


ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
# Must match the release workflow and Desktop CI toolchain pin.
RUST_TOOLCHAIN = "1.100.1"
# A conservative new-lane seed; the measured peak is recorded in peak.json for
# later admissions, as documented in docs/build-scratch.md.
DEFAULT_PEAK_BYTES = 12 * 1024**3
DEFAULT_JOBS = min(8, os.cpu_count() or 1)
PLATFORMS = ("windows-x64", "linux-x64", "macos-arm64", "macos-x64")
WINDOWS_TIERS = ("baseline", "avx2", "avx512")
TIER_DIRECTORIES = {"baseline": "", "avx2": "avx2", "avx512": "avx512"}
TIER_SWITCHES = {"baseline": None, "avx2": "AdvancedVectorExtensions2", "avx512": "AdvancedVectorExtensions512"}
CRISPASR_RUNTIME_FILES = ("crispasr.exe", "crispasr.dll", "ggml.dll", "ggml-base.dll", "ggml-cpu.dll")
MSVC_RUNTIME_FILES = ("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll")
SPEECH_WORKER_NAME = "utterlane-speech-worker.exe"
SPEAKER_WORKER_NAME = "utterlane-speaker-stream.exe"
# These assertions mirror the release workflow and native/crispasr-windows-tier.cmake.
EXPECTED_TIER_CACHE = {
    "GGML_NATIVE": "OFF",
    "GGML_OPENMP": "OFF",
    "CMAKE_DISABLE_FIND_PACKAGE_OpenMP": "TRUE",
    "GGML_BACKEND_DL": "OFF",
    "GGML_CPU_KLEIDIAI": "OFF",
    "GGML_LLAMAFILE": "ON",
    "CRISPASR_MEL_BLAS": "OFF",
    **{f"GGML_{name}": "OFF" for name in (
        "CUDA", "VULKAN", "METAL", "BLAS", "HIP", "SYCL", "MUSA", "RPC", "WEBGPU",
    )},
}
VERSION_PATTERN = re.compile(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?")
COMMIT_PATTERN = re.compile(r"[0-9a-f]{40}")
SHA256_PATTERN = re.compile(r"[0-9a-f]{64}")
MODEL_WEIGHT_SUFFIX = ".gguf"


class ReleaseError(Exception):
    """A refused or failed local release run."""


class PreflightError(ReleaseError):
    def __init__(self, problems: list[str]):
        self.problems = problems
        super().__init__(f"{len(problems)} preflight problem(s)")


@dataclass
class ReleaseContext:
    root: Path
    platform: str
    host_platform: str
    output: Path
    scratch: Path
    store: Path
    inputs_root: Path
    version: str
    source_commit: str
    source_url: str
    toolchain: dict[str, Any]
    inputs: dict[str, Any]
    pin: dict[str, Any] = field(default_factory=dict)
    scratch_lane: str = ""
    admission: dict[str, Any] = field(default_factory=dict)
    peak_bytes: int = DEFAULT_PEAK_BYTES
    reserve_bytes: int = build_scratch.RESERVE
    jobs: int = DEFAULT_JOBS
    variant: str = "default"
    warnings: list[str] = field(default_factory=list)


def now_utc() -> str:
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")


def json_write(path: Path, data: Any) -> None:
    """Atomically replace a receipt so an interrupted write leaves a complete old file."""
    path.parent.mkdir(parents=True, exist_ok=True)
    staging = path.with_name(f".{uuid.uuid4().hex}.tmp")
    staging.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    staging.replace(path)


def detect_host_platform(system: str | None = None, machine: str | None = None) -> str:
    system = system or host.system()
    machine = (machine or host.machine()).lower()
    if system == "Windows" and machine in ("amd64", "x86_64"):
        return "windows-x64"
    if system == "Linux" and machine in ("x86_64", "amd64"):
        return "linux-x64"
    if system == "Darwin" and machine in ("arm64", "aarch64"):
        return "macos-arm64"
    if system == "Darwin" and machine in ("x86_64", "amd64"):
        return "macos-x64"
    raise ReleaseError(f"unsupported native release host: {system} {machine}")


def executable(name: str) -> str:
    return shutil.which(name) or ""


def run_capture(command: Sequence[str], *, cwd: Path | None = None, env: dict[str, str] | None = None) -> str:
    completed = subprocess.run(
        list(map(str, command)), cwd=cwd, env=env, check=False,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    if completed.returncode != 0:
        raise ReleaseError(f"command failed ({completed.returncode}): {' '.join(map(str, command))}\n{completed.stdout[-2000:]}")
    return completed.stdout


def expected_release_outputs(root: Path, platform: str, version: str, output: Path) -> dict[str, Path]:
    engine_id_value = release_update_metadata.engine_id(
        package_unix.CRISPASR_REVISION, package_unix.GGML_REVISION
    )
    engine_archive = output / release_update_metadata.engine_archive_name(engine_id_value, platform)
    if platform == "windows-x64":
        prefix = f"Utterlane-Desktop-{version}-{platform}"
        return {
            "package_dir": output / prefix,
            "zip": output / f"{prefix}.zip",
            "receipt": output / f"{prefix}-release-receipt.json",
            "engine_archive": engine_archive,
        }
    prefix = f"Utterlane-Desktop-{version}-{platform}"
    return {
        "archive": output / f"{prefix}.tar.gz",
        "sources": output / f"{prefix}-sources.tar.gz",
        "receipt": output / f"{prefix}-release-manifest.json",
        "engine_archive": engine_archive,
    }


def release_lane_id(root: Path, project: Path, platform: str, version: str, commit: str, variant: str) -> str:
    key = [str(project), str(root.resolve()), "local-release", platform, version, commit, variant]
    return hashlib.sha256(build_scratch.json_bytes(key)).hexdigest()


def environment_program_files_x86() -> Path:
    for key, value in os.environ.items():
        if key.casefold() == "programfiles(x86)".casefold() and value:
            return Path(value)
    return Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)"))


def vs_crt_directory(toolchain: dict[str, Any]) -> Path | None:
    vs = toolchain.get("visual_studio")
    if not vs:
        return None
    redist = Path(vs) / "VC" / "Redist" / "MSVC"
    if not redist.is_dir():
        return None
    versions = [entry for entry in redist.iterdir() if entry.is_dir() and re.fullmatch(r"\d+(?:\.\d+)+", entry.name)]
    if not versions:
        return None
    version_dir = max(versions, key=lambda path: tuple(int(part) for part in path.name.split(".")))
    candidates = [entry for entry in (version_dir / "x64").glob("Microsoft.VC*.CRT") if entry.is_dir()]
    return sorted(candidates)[0] if candidates else None


def check_toolchain(root: Path, platform: str) -> dict[str, Any]:
    """Verify the existing release toolchain and record its exact versions."""
    problems: list[str] = []
    tools: dict[str, Any] = {"python": sys.version.split()[0]}
    if sys.version_info < (3, 11):
        problems.append(f"Python 3.11 or later is required (found {sys.version.split()[0]}); this script does not install tools")
    git_path = executable("git")
    if not git_path:
        problems.append("git was not found on PATH")
    else:
        tools["git"] = git_path
    env = dict(os.environ, RUSTUP_AUTO_INSTALL="0", PYTHONDONTWRITEBYTECODE="1")
    for name in ("cargo", "rustc"):
        path = executable(name)
        if not path:
            problems.append(f"{name} was not found on PATH")
            continue
        try:
            output = run_capture([path, f"+{RUST_TOOLCHAIN}", "--version"], env=env).strip()
        except ReleaseError as error:
            problems.append(f"Rust toolchain {RUST_TOOLCHAIN} is not available via {name}: {error}")
            continue
        expected = f"{name} {RUST_TOOLCHAIN} "
        if not output.startswith(expected):
            problems.append(f"{name} resolved to {output!r}; expected {expected.strip()!r}")
        tools[name] = output.splitlines()[0]
    cmake_path = executable("cmake")
    if not cmake_path:
        problems.append("cmake was not found on PATH")
    else:
        try:
            tools["cmake"] = run_capture([cmake_path, "--version"]).splitlines()[0]
        except ReleaseError as error:
            problems.append(str(error))
    if platform == "windows-x64":
        if os.name != "nt":
            problems.append("windows-x64 release builds require a native Windows host")
        vswhere = environment_program_files_x86() / "Microsoft Visual Studio" / "Installer" / "vswhere.exe"
        if not vswhere.is_file():
            problems.append(f"vswhere not found: {vswhere}")
        else:
            try:
                vs = run_capture([
                    str(vswhere), "-latest", "-products", "*",
                    "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                    "-property", "installationPath",
                ]).strip()
            except ReleaseError as error:
                problems.append(str(error))
                vs = ""
            if not vs:
                problems.append("Visual Studio C++ x64 build tools not found")
            else:
                tools["visual_studio"] = vs
                crt = vs_crt_directory(tools)
                if not crt:
                    problems.append("MSVC x64 CRT redistributable directory not found")
                else:
                    missing = [name for name in MSVC_RUNTIME_FILES if not (crt / name).is_file()]
                    if missing:
                        problems.append(f"MSVC CRT redistributable missing {', '.join(missing)} in {crt}")
                    else:
                        tools["msvc_crt"] = str(crt)
                        tools["msvc_crt_files"] = {
                            name: package_windows.sha256_file(crt / name) for name in MSVC_RUNTIME_FILES
                        }
    else:
        for name in ("cc", "make"):
            path = executable(name)
            if path:
                tools[name] = path
            else:
                problems.append(f"{name} was not found on PATH")
        if platform == "linux-x64":
            for name in ("pkg-config", "patchelf", "readelf", "ldd"):
                if not executable(name):
                    problems.append(f"{name} was not found on PATH")
        else:
            for name in ("xcodebuild", "otool", "lipo"):
                if not executable(name):
                    problems.append(f"{name} was not found on PATH")
    if problems:
        raise PreflightError(problems)
    return tools


def pin_archive_name(section: dict[str, Any]) -> str:
    return Path(urlparse(section["url"]).path).name


def resolve_codec_archive(pin: dict[str, Any], store: Path, section_name: str, explicit: Path | None) -> tuple[Path | None, list[str]]:
    """Resolve a pinned local codec archive without weakening size/SHA-256 checks.

    No download occurs here: an explicit file wins, otherwise the established
    release store is searched read-only for the exact pinned filename. Every
    candidate is verified with windows_codec_release.verify_archive.
    """
    section = pin[section_name]
    expected_name = pin_archive_name(section)
    label = "codec runtime archive" if section_name == "runtime" else "codec corresponding-source bundle"
    if explicit is not None:
        candidates = [build_scratch.checked_path(explicit)]
        if not candidates[0].is_file():
            return None, [f"{label} missing: {candidates[0]} (pinned name {expected_name}, {section['bytes']} bytes, SHA-256 {section['sha256']})"]
    else:
        if not store.is_dir():
            return None, [
                f"{label} missing: pinned {expected_name} not found because release store does not exist: {store}; "
                f"pass --codec-{'runtime-zip' if section_name == 'runtime' else 'source-bundle'} PATH"
            ]
        candidates = sorted(
            path for path in store.rglob(expected_name)
            if path.is_file() and not path.is_symlink()
        )
        if not candidates:
            return None, [
                f"{label} missing: {expected_name} not found under {store}; expected {section['bytes']} bytes, "
                f"SHA-256 {section['sha256']}, from {section['url']}; "
                f"pass --codec-{'runtime-zip' if section_name == 'runtime' else 'source-bundle'} PATH"
            ]
    failures: list[str] = []
    for candidate in candidates:
        try:
            windows_codec_release.verify_archive(candidate, section)
            return candidate, []
        except (OSError, ValueError) as error:
            failures.append(f"{candidate}: {error}")
    return None, [
        f"{label} changed or unusable; pinned {expected_name} requires {section['bytes']} bytes and SHA-256 "
        f"{section['sha256']} ({'; '.join(failures)})"
    ]


def git_output(path: Path, *arguments: str) -> tuple[int, str]:
    completed = subprocess.run(
        ["git", "-C", str(path), *arguments], check=False,
        capture_output=True, text=True,
    )
    return completed.returncode, completed.stdout.strip()


def verify_crispasr_source(
    source: Path,
    revision: str | None = None,
    ggml_revision: str | None = None,
) -> list[str]:
    """Verify the local pinned CrispASR checkout and its initialized submodules."""
    revision = revision or package_unix.CRISPASR_REVISION
    ggml_revision = ggml_revision or package_unix.GGML_REVISION
    problems: list[str] = []
    if not source.is_dir():
        return [f"CrispASR source directory missing: {source}"]
    code, head_sha = git_output(source, "rev-parse", "HEAD")
    if code != 0 or head_sha != revision:
        problems.append(f"CrispASR source revision mismatch at {source}: expected {revision}, got {head_sha or 'unknown'}")
    code, tree_line = git_output(source, "ls-tree", "HEAD", "ggml")
    expected_gitlink = tree_line.split()[2] if len(tree_line.split()) >= 3 else ""
    if expected_gitlink != ggml_revision:
        problems.append(f"CrispASR ggml gitlink mismatch: expected {ggml_revision}, got {expected_gitlink or 'missing'}")
    ggml = source / "ggml"
    code, ggml_head = git_output(ggml, "rev-parse", "HEAD")
    if code != 0 or ggml_head != ggml_revision:
        problems.append(f"ggml submodule revision mismatch at {ggml}: expected {ggml_revision}, got {ggml_head or 'unknown'}")
    c2pa = source / "third_party" / "c2pa-audio"
    code, c2pa_line = git_output(source, "ls-tree", "HEAD", "third_party/c2pa-audio")
    c2pa_gitlink = c2pa_line.split()[2] if len(c2pa_line.split()) >= 3 else ""
    if not c2pa_gitlink or not (c2pa / "CMakeLists.txt").is_file():
        problems.append(f"CrispASR c2pa-audio submodule is not populated: {c2pa}")
    else:
        code, c2pa_head = git_output(c2pa, "rev-parse", "HEAD")
        if code != 0 or c2pa_head != c2pa_gitlink:
            problems.append(f"c2pa-audio submodule revision mismatch at {c2pa}: expected {c2pa_gitlink}, got {c2pa_head or 'unknown'}")
    # The cached source checkout may carry CRLF conversion on a text file; any
    # other tracked difference is refused.
    completed = subprocess.run(
        ["git", "-C", str(source), "diff", "--ignore-space-at-eol", "--quiet", "HEAD", "--", "."],
        check=False, capture_output=True, text=True,
    )
    if completed.returncode != 0:
        problems.append(f"CrispASR tracked files differ from pinned revision {revision} at {source}")
    required = (
        "src/nemotron3_diar.cpp",
        "ggml/CMakeLists.txt",
        "third_party/c2pa-audio/CMakeLists.txt",
        "LICENSE",
        "THIRD_PARTY_NOTICES.txt",
    )
    for relative in required:
        if not (source / relative).is_file():
            problems.append(f"CrispASR source missing {relative}: {source / relative}")
    return problems


def resolve_crispasr_source(inputs_root: Path, explicit: Path | None) -> tuple[Path | None, list[str]]:
    revision = package_unix.CRISPASR_REVISION
    if explicit is not None:
        candidates = [build_scratch.checked_path(explicit)]
    elif inputs_root.is_dir():
        candidates = sorted(
            path for path in inputs_root.iterdir()
            if path.is_dir() and path.name.startswith("crispasr-")
        )
    else:
        candidates = []
    if not candidates:
        return None, [
            f"CrispASR source checkout missing under {inputs_root}; expected pinned revision {revision} "
            f"(ggml {package_unix.GGML_REVISION}); pass --crispasr-source PATH"
        ]
    failures: list[str] = []
    for candidate in candidates:
        problems = verify_crispasr_source(candidate, revision)
        if not problems:
            return candidate, []
        failures.append(f"{candidate}: {'; '.join(problems)}")
    return None, [f"CrispASR pinned source changed or uninitialized: {'; '.join(failures)}"]


def reject_model_weight_input(path: Path, label: str) -> list[str]:
    if str(path).casefold().endswith(MODEL_WEIGHT_SUFFIX):
        return [f"{label}: model weights are never release inputs or outputs ({path})"]
    return []


def contains_checkout(storage: build_scratch.BuildStorage, path: Path) -> bool:
    return build_scratch.overlaps(path, storage.scratch) or build_scratch.overlaps(path, storage.store)


def prepare(args: argparse.Namespace, *, host_platform: str | None = None) -> ReleaseContext:
    """Run all read-only preflight checks and return the verified plan inputs."""
    root = ROOT
    problems: list[str] = []
    try:
        detected = detect_host_platform()
    except ReleaseError as error:
        raise PreflightError([str(error)]) from error
    platform = args.platform or detected
    if platform not in PLATFORMS:
        problems.append(f"unsupported platform {platform}; choose one of {', '.join(PLATFORMS)}")
    elif platform != detected:
        problems.append(
            f"wrong host: requested {platform}, but this host is {detected} ({host.system()} {host.machine()}); "
            "native release builds are not cross-compiled"
        )
    actual_host = host_platform or detected
    if platform == "windows-x64" and actual_host != "windows-x64":
        problems.append(f"wrong host: windows-x64 release requires a Windows x64 host, not {actual_host}")

    output = build_scratch.checked_path(args.output)
    if output.exists():
        problems.append(f"output path already exists; choose a fresh --output directory: {output}")
    scratch = build_scratch.checked_path(args.scratch)
    store = build_scratch.checked_path(args.store)
    inputs_root = build_scratch.checked_path(args.inputs_root) if args.inputs_root else store.parent / "build-inputs"
    storage: build_scratch.BuildStorage | None = None
    try:
        storage = build_scratch.BuildStorage(root, scratch, store)
    except (build_scratch.Refused, OSError, ValueError) as error:
        problems.append(f"scratch/store configuration refused: {error}")
    if storage is not None:
        if build_scratch.overlaps(output, storage.checkout) or build_scratch.overlaps(output, storage.project):
            problems.append(f"output path must be outside every registered checkout and Git metadata: {output}")
        if build_scratch.overlaps(output, storage.scratch):
            problems.append(f"output path must be outside disposable build scratch: {output}")
        if build_scratch.overlaps(output, storage.store):
            problems.append(f"output path must not modify the established release store: {output}")

    for label, value in (
        ("--output", args.output),
        ("--crispasr-source", args.crispasr_source),
        ("--codec-runtime-zip", args.codec_runtime_zip),
        ("--codec-source-bundle", args.codec_source_bundle),
    ):
        if value is not None:
            problems.extend(reject_model_weight_input(Path(value), label))

    source_commit = package_windows.default_source_commit(root)
    if not source_commit or not COMMIT_PATTERN.fullmatch(source_commit):
        problems.append("cannot resolve a full 40-character Git HEAD for this checkout")
        source_commit = source_commit or ""
    source_url = (args.source_url or package_windows.default_source_url(root) or "").rstrip("/")
    if not source_url.startswith(("https://", "http://")):
        problems.append("cannot determine the source URL; pass --source-url with an http(s) repository URL")
    if package_windows.source_is_dirty(root):
        status = package_windows.git(root, "status", "--porcelain", "--untracked-files=normal") or "unreadable status"
        problems.append(f"release builds require a clean checkout; commit or remove local changes first: {status}")

    version = ""
    try:
        version = package_unix.release_version(root / "crates/desktop/Cargo.toml")
    except (OSError, ValueError, package_windows.PackagerError) as error:
        problems.append(f"cannot derive the Desktop release version: {error}")
    if version and not VERSION_PATTERN.fullmatch(version):
        problems.append(f"crates/desktop/Cargo.toml has a non-release version: {version}")

    toolchain: dict[str, Any] = {}
    try:
        toolchain = check_toolchain(root, platform)
    except PreflightError as error:
        problems.extend(error.problems)

    metadata_path = root / "native" / "release-update.json"
    try:
        update_metadata = release_update_metadata.load_release_metadata(metadata_path)
        if version:
            release_update_metadata.validate_release_compatibility(update_metadata, version)
    except (OSError, ValueError) as error:
        problems.append(f"release update metadata {metadata_path}: {error}")

    pin: dict[str, Any] = {}
    inputs: dict[str, Any] = {}
    if platform == "windows-x64":
        try:
            pin = json.loads(windows_codec_release.PIN.read_bytes())
        except (OSError, ValueError) as error:
            problems.append(f"cannot read the Windows codec pin {windows_codec_release.PIN}: {error}")
        if pin:
            runtime_zip, runtime_problems = resolve_codec_archive(pin, store, "runtime", args.codec_runtime_zip)
            source_bundle, source_problems = resolve_codec_archive(pin, store, "sources", args.codec_source_bundle)
            problems.extend(runtime_problems)
            problems.extend(source_problems)
            crispasr, crispasr_problems = resolve_crispasr_source(inputs_root, args.crispasr_source)
            problems.extend(crispasr_problems)
            inputs = {
                "crispasr_source": str(crispasr) if crispasr else None,
                "crispasr_repository": package_unix.CRISPASR_REPOSITORY,
                "crispasr_revision": package_unix.CRISPASR_REVISION,
                "ggml_repository": package_unix.GGML_REPOSITORY,
                "ggml_revision": package_unix.GGML_REVISION,
                "codec_runtime_zip": str(runtime_zip) if runtime_zip else None,
                "codec_source_bundle": str(source_bundle) if source_bundle else None,
                "codec_pin": str(windows_codec_release.PIN),
                "update_metadata": str(metadata_path),
            }
    else:
        try:
            import tomllib
            with package_unix.CODEC_PIN.open("rb") as stream:
                pin = tomllib.load(stream)
            if __package__:
                from . import build_unix_release
            else:
                import build_unix_release
            build_unix_release.admit(pin, platform)
            build_unix_release.native_environment(platform)
        except (OSError, ValueError, TypeError, Exception) as error:
            if isinstance(error, PreflightError):
                problems.extend(error.problems)
            else:
                problems.append(f"Unix codec/native admission refused: {error}")
        inputs = {"unix_codec_pin": str(package_unix.CODEC_PIN), "update_metadata": str(metadata_path)}

    if problems:
        raise PreflightError(problems)

    lane = release_lane_id(root, storage.project, platform, version, source_commit, args.variant)
    lane_dir = storage.scratch / "lanes" / lane
    peak_file = lane_dir / "peak.json"
    try:
        admission = build_scratch.BuildStorage.admission(
            lane_dir, peak_file,
            SimpleNamespace(peak_bytes=args.peak_bytes, reserve_bytes=args.reserve_bytes),
        )
    except (build_scratch.Refused, OSError, ValueError) as error:
        raise PreflightError([f"scratch admission refused: {error}"]) from error
    if not admission["admitted"]:
        shortfall = admission["required_free_bytes"] - admission["baseline_free_bytes"]
        raise PreflightError([
            f"scratch admission refused on {admission['volume_probe']}: free {admission['baseline_free_bytes']} bytes, "
            f"required {admission['required_free_bytes']} (peak {admission['peak_budget_bytes']} + reserve "
            f"{admission['reserve_bytes']}); shortfall {shortfall} bytes"
        ])

    warnings: list[str] = []
    if platform == "windows-x64":
        build_path = storage.scratch / "lanes" / lane / ("0" * 32) / "builds" / "speaker-avx512"
        if len(str(build_path)) > 170:
            warnings.append(
                f"Windows scratch path is long ({len(str(build_path))} characters to a native build root); "
                "the MSVC link step can fail with LNK1104 above the 260-character limit. Use a short local "
                r"scratch root directly under %TEMP% such as %TEMP%\u (a nested folder or drive mapping can still exceed it), "
                "never a drive root (see COMMON_PITFALLS.md)."
            )

    return ReleaseContext(
        root=root, platform=platform, host_platform=detected, output=output,
        scratch=storage.scratch, store=storage.store, inputs_root=inputs_root,
        version=version, source_commit=source_commit, source_url=source_url,
        toolchain=toolchain, inputs=inputs, pin=pin, scratch_lane=lane, admission=admission,
        peak_bytes=args.peak_bytes, reserve_bytes=args.reserve_bytes, jobs=args.jobs, variant=args.variant,
        warnings=warnings,
    )


def windows_build_plan(ctx: ReleaseContext) -> dict[str, Any]:
    target = "<release-scratch-target>"
    root = ctx.root
    app_args = ["build", "--release", "--manifest-path", "crates/iced-app/Cargo.toml", "--bin", "utterlane"]
    worker_args = ["build", "--release", "--manifest-path", "crates/local-asr/Cargo.toml", "--bin", "utterlane-speech-worker"]
    updater_args = ["build", "--release", "--manifest-path", "crates/updater/Cargo.toml", "--bin", "utterlane-updater"]
    def wrapper(cargo_args: list[str]) -> list[str]:
        return [
            sys.executable, "-B", str(root / "scripts/build_scratch.py"),
            "--scratch", str(ctx.scratch), "--store", str(ctx.store),
            "run", "--peak-bytes", str(ctx.peak_bytes), "--reserve-bytes", str(ctx.reserve_bytes),
            "--toolchain", RUST_TOOLCHAIN, "--variant", ctx.variant, "--", *cargo_args,
        ]
    steps: list[dict[str, Any]] = [{
        "name": "stage-codec",
        "command": [
            sys.executable, "-B", str(root / "scripts/windows_codec_release.py"),
            "--stage", f"{target}/codec-stage",
            "--runtime-zip", ctx.inputs["codec_runtime_zip"],
            "--source-bundle", ctx.inputs["codec_source_bundle"],
        ],
    }, {
        "name": "build-app",
        "kind": "cargo",
        "wrapper_command": wrapper(app_args),
        "cargo_arguments": ["cargo", f"+{RUST_TOOLCHAIN}", "build", "--locked", "--offline", "--release",
                            "--manifest-path", "crates/iced-app/Cargo.toml", "--bin", "utterlane"],
    }, {
        "name": "build-speech-worker",
        "kind": "cargo",
        "wrapper_command": wrapper(worker_args),
        "cargo_arguments": ["cargo", f"+{RUST_TOOLCHAIN}", "build", "--locked", "--offline", "--release",
                            "--manifest-path", "crates/local-asr/Cargo.toml", "--bin", "utterlane-speech-worker"],
    }, {
        "name": "build-updater",
        "kind": "cargo",
        "wrapper_command": wrapper(updater_args),
        "cargo_arguments": ["cargo", f"+{RUST_TOOLCHAIN}", "build", "--locked", "--offline", "--release",
                            "--manifest-path", "crates/updater/Cargo.toml", "--bin", "utterlane-updater"],
    }]
    crispasr = ctx.inputs["crispasr_source"]
    for tier in WINDOWS_TIERS:
        engine_build = f"{target}/builds/crispasr-{tier}"
        speaker_build = f"{target}/builds/speaker-{tier}"
        steps.append({
            "name": f"build-engine-{tier}",
            "tier": tier,
            "configure": [
                "cmake", "-C", str(root / "native/tiers" / f"{tier}.cmake"),
                "-S", crispasr, "-B", engine_build, "-A", "x64",
                "-DCMAKE_BUILD_TYPE=Release", "-DBUILD_SHARED_LIBS=ON",
                "-DCRISPASR_BUILD_TESTS=OFF", "-DCRISPASR_BUILD_SERVER=OFF",
                f"-DCMAKE_PROJECT_crispasr_INCLUDE={root / 'native/crispasr-windows-icon.cmake'}",
            ],
            "build": ["cmake", "--build", engine_build, "--config", "Release",
                      "--target", "crispasr-cli", "--target", "crispasr-lib", "-j", str(ctx.jobs)],
            "speaker_configure": [
                "cmake", "-S", str(root / "native/speaker-stream"), "-B", speaker_build, "-A", "x64",
                "-DCMAKE_BUILD_TYPE=Release", f"-DCRISPASR_SOURCE={crispasr}", f"-DUTTERLANE_CPU_TIER={tier}",
            ],
            "speaker_build": ["cmake", "--build", speaker_build, "--config", "Release",
                              "--target", "utterlane-speaker-stream", "-j", str(ctx.jobs)],
        })
    steps.extend([
        {"name": "stage-crispasr-bundle"},
        {"name": "package-windows", "reuse": ["scripts/package_windows.py PackageSpec/build", "scripts/release_update_metadata.py"]},
        {"name": "verify-windows-package", "checks": [
            "package_windows.verify folder and exact manifest destination set including utterlane-updater.exe and engine.json",
            "engine.json identity and inventory verification",
            "engine-only archive identity, modes and no weights verification",
            "windows_codec_release.verify_packaged_codec against pin",
            "ZIP round trip and extracted folder verification",
            "native/audio-codec/tests/protocol.py on extracted worker",
            "forbidden .gguf scan of folder, manifest, ZIP and engine archive",
            "SHA-256 release receipt",
        ], "reuse": [
            "scripts/package_windows.py", "scripts/release_update_metadata.py",
            "scripts/windows_codec_release.py", "native/audio-codec/tests/protocol.py",
        ]},
    ])
    return {"steps": steps, "outputs": {key: str(path) for key, path in expected_release_outputs(ctx.root, ctx.platform, ctx.version, ctx.output).items()}}


def unix_build_plan(ctx: ReleaseContext) -> dict[str, Any]:
    batch = "<release-batch>"
    work = ctx.scratch / "unix-build" / batch / "work"
    relocate = ctx.scratch / "unix-verify" / batch / "relocated package"
    outputs = expected_release_outputs(ctx.root, ctx.platform, ctx.version, ctx.output)
    steps = [{
        "name": "build-unix-release",
        "command": [
            sys.executable, "-B", str(ctx.root / "scripts/build_unix_release.py"),
            "build", "--platform", ctx.platform, "--scratch", str(work), "--output", str(ctx.output),
            "--update-metadata", str(ctx.root / "native/release-update.json"),
        ],
    }, {
        "name": "verify-unix-runtime",
        "command": [
            sys.executable, "-B", str(ctx.root / "scripts/verify_unix_runtime.py"),
            "--platform", ctx.platform,
            "--archive", str(outputs["archive"]), "--sources", str(outputs["sources"]),
            "--receipt", str(outputs["receipt"]), "--relocate", str(relocate),
            "--source-commit", ctx.source_commit,
        ],
    }]
    return {"steps": steps, "outputs": {key: str(path) for key, path in outputs.items()}}


def build_plan(ctx: ReleaseContext) -> dict[str, Any]:
    plan = windows_build_plan(ctx) if ctx.platform == "windows-x64" else unix_build_plan(ctx)
    return {
        "schema": 1,
        "platform": ctx.platform,
        "host_platform": ctx.host_platform,
        "version": ctx.version,
        "source_commit": ctx.source_commit,
        "source_url": ctx.source_url,
        "checkout": str(ctx.root),
        "output": str(ctx.output),
        "scratch": str(ctx.scratch),
        "store": str(ctx.store),
        "scratch_lane": ctx.scratch_lane,
        "admission": ctx.admission,
        "tools": ctx.toolchain,
        "inputs": ctx.inputs,
        "jobs": ctx.jobs,
        "warnings": ctx.warnings,
        **plan,
    }


def parse_cmake_cache(text: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for line in text.splitlines():
        match = re.match(r"^([^:#=]+):[^=]+=(.*)$", line)
        if match:
            values[match.group(1)] = match.group(2)
    return values


def validate_tier_build(build: Path, tier: str) -> dict[str, Any]:
    """Assert the preloaded tier options and the actual ggml-cpu compiler switch."""
    cache_path = build / "CMakeCache.txt"
    if not cache_path.is_file():
        raise ReleaseError(f"{tier}: CMakeCache.txt was not produced at {cache_path}")
    cache = parse_cmake_cache(cache_path.read_text(encoding="utf-8"))
    expected = {"UTTERLANE_CPU_TIER": tier, **EXPECTED_TIER_CACHE}
    for key in sorted(expected):
        actual = cache.get(key)
        if actual != expected[key]:
            raise ReleaseError(f"CrispASR {tier} cache {key} is {actual!r}, expected {expected[key]!r}")
    projects = sorted(build.rglob("ggml-cpu.vcxproj"))
    if not projects:
        raise ReleaseError(f"CrispASR {tier} produced no ggml-cpu.vcxproj under {build}")
    project_text = projects[0].read_text(encoding="utf-8")
    switch = TIER_SWITCHES[tier]
    if switch:
        if f">{switch}<" not in project_text:
            raise ReleaseError(f"ggml-cpu for {tier} does not enable {switch}")
    elif re.search(r">AdvancedVectorExtensions", project_text):
        raise ReleaseError("the baseline engine enables an enhanced instruction set")
    return {
        "cache": {key: cache[key] for key in sorted(expected)},
        "project": str(projects[0]),
        "compile_switch": switch or "default x64 (SSE2)",
    }


def validate_speaker_build(build: Path, tier: str) -> dict[str, Any]:
    cache_path = build / "CMakeCache.txt"
    if not cache_path.is_file():
        raise ReleaseError(f"speaker {tier}: CMakeCache.txt was not produced at {cache_path}")
    cache = parse_cmake_cache(cache_path.read_text(encoding="utf-8"))
    for key in ("UTTERLANE_CPU_TIER", "GGML_OPENMP", "GGML_NATIVE", "CMAKE_DISABLE_FIND_PACKAGE_OpenMP"):
        expected = tier if key == "UTTERLANE_CPU_TIER" else EXPECTED_TIER_CACHE[key]
        if cache.get(key) != expected:
            raise ReleaseError(f"speaker {tier} cache {key} is {cache.get(key)!r}, expected {expected!r}")
    return {"cache": {key: cache.get(key) for key in ("UTTERLANE_CPU_TIER", "GGML_OPENMP", "GGML_NATIVE")}}


def tail_lines(path: Path, count: int = 80) -> str:
    try:
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return ""
    return "\n".join(lines[-count:])


class ReleaseRun:
    """Isolated native/build lane with admission, evidence logs and a build-scratch close-compatible receipt."""

    def __init__(self, ctx: ReleaseContext, batch: str | None = None):
        self.ctx = ctx
        self.storage = build_scratch.BuildStorage(ctx.root, ctx.scratch, ctx.store)
        self.lane_dir = self.storage.scratch / "lanes" / ctx.scratch_lane
        self.batch = batch or uuid.uuid4().hex
        self.target = self.lane_dir / self.batch
        self.receipt = self.lane_dir / f"{self.batch}.json"
        self.logs = self.target / "logs"
        self.baseline_free = 0
        self.minimum_free = 0
        self.started = now_utc()
        self.peak_budget = self.ctx.peak_bytes
        self.coordinator_held = False
        self.data: dict[str, Any] = {}

    @property
    def target_name(self) -> str:
        return "<release-scratch-target>"

    def allocate(self) -> None:
        args = SimpleNamespace(peak_bytes=self.ctx.peak_bytes, reserve_bytes=self.ctx.reserve_bytes)
        with build_scratch.coordinator(self.storage.scratch):
            self.storage.check_writer()
            admission = self.storage.admission(self.lane_dir, self.lane_dir / "peak.json", args)
            if not admission["admitted"]:
                raise ReleaseError(
                    f"scratch admission refused before allocation: free {admission['baseline_free_bytes']}, "
                    f"required {admission['required_free_bytes']}"
                )
            self.lane_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
            self.target.mkdir(mode=0o700)
            target_id = build_scratch.identity(build_scratch.checked_path(self.target))
            self.baseline_free = admission["baseline_free_bytes"]
            self.minimum_free = self.baseline_free
            self.peak_budget = admission["peak_budget_bytes"]
            self.data = {
                "schema": 1,
                "project": str(self.storage.project),
                "checkout": str(self.storage.checkout),
                "lane": self.ctx.scratch_lane,
                "batch": self.batch,
                "target": str(self.target),
                "target_id": target_id,
                "receipt": str(self.receipt),
                "pins": [],
                "releases": {},
                "runs": [],
                "admission": admission,
                "peak_budget_bytes": admission["peak_budget_bytes"],
                "reserve_bytes": admission["reserve_bytes"],
                "baseline_free_bytes": self.baseline_free,
                "platform": self.ctx.platform,
                "version": self.ctx.version,
                "source_commit": self.ctx.source_commit,
                "source_url": self.ctx.source_url,
                "toolchain": self.ctx.toolchain,
                "inputs": self.ctx.inputs,
                "status": "unresolved",
                "reason": "Local release build in progress.",
            }
            # Fill the first run record at allocation so close can verify identity and exit later.
            self.data["runs"].append({
                "kind": "local-release",
                "source_head": self.ctx.source_commit,
                "started_at": self.started,
                "command": ["scripts/build_release.py", "build", "--platform", self.ctx.platform, "--output", str(self.ctx.output)],
                "temp": str(self.target / ".batch-tmp"),
                "exit_code": None,
            })
            (self.target / ".batch-tmp").mkdir(exist_ok=True)
            self.data["target_id"] = build_scratch.identity(build_scratch.checked_path(self.target))
            build_scratch.write_json(self.receipt, self.data)
            self.logs.mkdir()

    def sample_free(self) -> int:
        free = shutil.disk_usage(self.target).free
        self.minimum_free = min(self.minimum_free, free)
        return free

    def save(self) -> None:
        elapsed = max(0, int((datetime.now(timezone.utc) - datetime.fromisoformat(self.started)).total_seconds()))
        peak = max(0, self.baseline_free - self.minimum_free)
        self.data.update(
            status=self.data.get("status", "unresolved"),
            reason=self.data.get("reason", "Local release build in progress."),
            updated_at=now_utc(),
            elapsed_seconds=elapsed,
            minimum_free_bytes=self.minimum_free,
            observed_peak_bytes=peak,
        )
        build_scratch.write_json(self.receipt, self.data)
        lane_dir = self.lane_dir
        lane_dir.mkdir(parents=True, exist_ok=True)
        if self.coordinator_held:
            self._save_peak(peak)
        else:
            with build_scratch.coordinator(self.storage.scratch):
                self._save_peak(peak)

    def _save_peak(self, peak: int) -> None:
        peak_file = self.lane_dir / "peak.json"
        historical = 0
        if peak_file.is_file():
            try:
                historical = int(build_scratch.read_json(peak_file).get("peak_budget_bytes", 0))
            except (OSError, ValueError, TypeError):
                historical = 0
        self.peak_budget = max(self.peak_budget, historical)
        self.data["peak_budget_bytes"] = max(peak, self.ctx.peak_bytes, self.peak_budget)
        build_scratch.write_json(
            peak_file,
            {"peak_budget_bytes": self.data["peak_budget_bytes"]},
        )

    def set_step(self, name: str, **fields: Any) -> None:
        entry = {"name": name, "finished_at": now_utc(), **fields}
        self.data.setdefault("steps", []).append(entry)
        self.save()

    def run_command(
        self, name: str, command: Sequence[str], *, log_name: str,
        cwd: Path | None = None, env: dict[str, str] | None = None, sample: bool = True,
    ) -> subprocess.CompletedProcess[str]:
        log_path = self.logs / f"{log_name}.log"
        print(f"[release] {name}: {' '.join(map(str, command))}", flush=True)
        started = time.monotonic()
        temporary = self.target / ".batch-tmp"
        run_env = dict(os.environ)
        if env:
            run_env.update(env)
        # Lane overrides come after caller/ambient values so Unix ambient TMPDIR
        # cannot escape the registered target.
        run_env.update(
            TMP=str(temporary), TEMP=str(temporary), TMPDIR=str(temporary),
            RUSTUP_AUTO_INSTALL="0", PYTHONDONTWRITEBYTECODE="1",
        )
        with log_path.open("wb") as log:
            process = subprocess.Popen(
                list(map(str, command)), cwd=cwd or self.ctx.root, env=run_env,
                stdout=log, stderr=subprocess.STDOUT,
            )
            while process.poll() is None:
                if sample:
                    self.sample_free()
                try:
                    process.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    pass
        self.sample_free()
        duration = round(time.monotonic() - started, 2)
        self.set_step(name, command=list(map(str, command)), exit_code=process.returncode,
                      duration_seconds=duration, log=str(log_path))
        if process.returncode != 0:
            raise ReleaseError(f"{name} failed with exit code {process.returncode}; log {log_path}\n{tail_lines(log_path)}")
        return subprocess.CompletedProcess(command, process.returncode, "", "")

    def run_cargo_batch(self, name: str, cargo_args: list[str], log_name: str) -> dict[str, Any]:
        command = [
            sys.executable, "-B", str(self.ctx.root / "scripts/build_scratch.py"),
            "--scratch", str(self.ctx.scratch), "--store", str(self.ctx.store),
            "run", "--peak-bytes", str(self.ctx.peak_bytes), "--reserve-bytes", str(self.ctx.reserve_bytes),
            "--toolchain", RUST_TOOLCHAIN, "--variant", self.ctx.variant, "--", *cargo_args,
        ]
        log_path = self.logs / f"{log_name}.log"
        result_path = self.logs / f"{log_name}.stdout.json"
        print(f"[release] {name}: {' '.join(map(str, command))}", flush=True)
        started = time.monotonic()
        # Write the result to a file instead of a PIPE. A Windows PIPE blocks the
        # child at about 4 KiB when this parent waits without draining it, which
        # is below the size of a build-scratch result with real paths.
        with log_path.open("wb") as log, result_path.open("wb") as result_file:
            process = subprocess.Popen(
                command, cwd=self.ctx.root, env=dict(os.environ, PYTHONDONTWRITEBYTECODE="1"),
                stdout=result_file, stderr=log,
            )
            while process.poll() is None:
                self.sample_free()
                try:
                    process.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    pass
        self.sample_free()
        duration = round(time.monotonic() - started, 2)
        stdout = result_path.read_text(encoding="utf-8", errors="replace")
        try:
            result = json.loads(stdout)
        except json.JSONDecodeError as error:
            raise ReleaseError(
                f"{name}: build-scratch returned invalid JSON: {error}; stderr {log_path}; stdout {result_path}\n"
                f"{tail_lines(log_path)}"
            ) from error
        self.set_step(name, command=command, exit_code=process.returncode,
                      duration_seconds=duration, log=str(log_path), result=str(result_path),
                      target=result.get("target"), receipt=result.get("receipt"),
                      observed_peak_bytes=result.get("observed_peak_bytes"),
                      admitted=result.get("admitted"))
        if not result.get("admitted", True):
            required = result.get("required_free_bytes")
            free = result.get("baseline_free_bytes")
            shortfall = (required - free) if isinstance(required, int) and isinstance(free, int) else "unknown"
            raise ReleaseError(
                f"{name}: Cargo batch admission refused: free {free} bytes, required {required}, "
                f"shortfall {shortfall} bytes; details {result_path}"
            )
        if process.returncode != 0 or result.get("exit_code") != 0:
            raise ReleaseError(
                f"{name} failed with exit code {process.returncode}; log {log_path}; result {result_path}\n"
                f"{tail_lines(log_path)}"
            )
        self.data.setdefault("cargo_receipts", []).append({
            "name": name, "receipt": result.get("receipt"), "target": result.get("target"),
            "observed_peak_bytes": result.get("observed_peak_bytes"),
        })
        return result

    def finish(self, *, status: str, reason: str) -> None:
        # The build-scratch receipt's single overall exit_code stays None while
        # the release lane is live, so close cannot remove a target still in use.
        # Per-command results remain in steps with their own exit_code fields.
        self.data["runs"][-1]["exit_code"] = 0 if status == "open" else 1
        self.data["runs"][-1]["finished_at"] = now_utc()
        self.data.update(status=status, reason=reason)
        self.save()


def engine_version_from_probe_log(logs: Path) -> str:
    """Parse the baseline engine --version log into the canonical version."""
    return release_update_metadata.parse_engine_version_output(
        (logs / "smoke-engine-baseline.log").read_bytes().decode("utf-8")
    )


def stage_windows_crispasr_bundle(ctx: ReleaseContext, run: ReleaseRun, speech_worker: Path) -> dict[str, Any]:
    source = Path(ctx.inputs["crispasr_source"])
    storage = run.storage
    args = SimpleNamespace(peak_bytes=ctx.peak_bytes, reserve_bytes=ctx.reserve_bytes)
    crt = Path(ctx.toolchain["msvc_crt"])
    stage = run.target / "crispasr-stage"
    hashes: dict[str, str] = {}
    validations: dict[str, Any] = {}
    written_writer = False
    with build_scratch.coordinator(storage.scratch):
        run.coordinator_held = True
        try:
            storage.check_writer()
            admission = storage.admission(run.lane_dir, run.lane_dir / "peak.json", args)
            if not admission["admitted"]:
                raise ReleaseError(f"scratch admission refused before native builds: free {admission['baseline_free_bytes']}, required {admission['required_free_bytes']}")
            run.peak_budget = max(run.peak_budget, admission["peak_budget_bytes"])
            run.data["peak_budget_bytes"] = run.peak_budget
            build_scratch.write_json(storage.writer, {"receipt": str(run.receipt)})
            written_writer = True
            # The bundle root is passed directly as package_windows --crispasr-dir;
            # the package destinations add the crispasr/ prefix themselves.
            shape = stage
            shape.mkdir(parents=True)
            for tier in WINDOWS_TIERS:
                engine_build = run.target / "builds" / f"crispasr-{tier}"
                speaker_build = run.target / "builds" / f"speaker-{tier}"
                run.run_command(
                    f"configure-engine-{tier}",
                    [
                        "cmake", "-C", ctx.root / "native/tiers" / f"{tier}.cmake",
                        "-S", source, "-B", engine_build, "-A", "x64",
                        "-DCMAKE_BUILD_TYPE=Release", "-DBUILD_SHARED_LIBS=ON",
                        "-DCRISPASR_BUILD_TESTS=OFF", "-DCRISPASR_BUILD_SERVER=OFF",
                        f"-DCMAKE_PROJECT_crispasr_INCLUDE={ctx.root / 'native/crispasr-windows-icon.cmake'}",
                    ],
                    log_name=f"configure-engine-{tier}",
                )
                validations[f"engine-{tier}"] = validate_tier_build(engine_build, tier)
                run.run_command(
                    f"build-engine-{tier}",
                    ["cmake", "--build", engine_build, "--config", "Release",
                     "--target", "crispasr-cli", "--target", "crispasr-lib", "-j", str(ctx.jobs)],
                    log_name=f"build-engine-{tier}",
                )
                tier_dir = shape / TIER_DIRECTORIES[tier] if TIER_DIRECTORIES[tier] else shape
                tier_dir.mkdir(parents=True, exist_ok=True)
                runtime_dir = engine_build / "bin" / "Release"
                for name in CRISPASR_RUNTIME_FILES:
                    origin = runtime_dir / name
                    if not origin.is_file():
                        raise ReleaseError(f"CrispASR {tier} did not produce {name} at {origin}")
                    shutil.copy2(origin, tier_dir / name)
                hashes[tier] = package_windows.sha256_file(tier_dir / "ggml-cpu.dll")
                run.sample_free()
            if len(set(hashes.values())) != len(WINDOWS_TIERS):
                raise ReleaseError(f"the engine tiers are not three distinct builds: {hashes}")
            for tier in WINDOWS_TIERS:
                speaker_build = run.target / "builds" / f"speaker-{tier}"
                run.run_command(
                    f"configure-speaker-{tier}",
                    [
                        "cmake", "-S", ctx.root / "native/speaker-stream", "-B", speaker_build, "-A", "x64",
                        "-DCMAKE_BUILD_TYPE=Release", f"-DCRISPASR_SOURCE={source}",
                        f"-DUTTERLANE_CPU_TIER={tier}",
                    ],
                    log_name=f"configure-speaker-{tier}",
                )
                validations[f"speaker-{tier}"] = validate_speaker_build(speaker_build, tier)
                run.run_command(
                    f"build-speaker-{tier}",
                    ["cmake", "--build", speaker_build, "--config", "Release",
                     "--target", "utterlane-speaker-stream", "-j", str(ctx.jobs)],
                    log_name=f"build-speaker-{tier}",
                )
                worker = speaker_build / "Release" / SPEAKER_WORKER_NAME
                if not worker.is_file():
                    raise ReleaseError(f"speaker worker {tier} was not produced at {worker}")
                tier_dir = shape / TIER_DIRECTORIES[tier] if TIER_DIRECTORIES[tier] else shape
                shutil.copy2(worker, tier_dir / SPEAKER_WORKER_NAME)
                run.sample_free()
            for tier in WINDOWS_TIERS:
                tier_dir = shape / TIER_DIRECTORIES[tier] if TIER_DIRECTORIES[tier] else shape
                for name in MSVC_RUNTIME_FILES:
                    shutil.copy2(crt / name, tier_dir / name)
                shutil.copy2(speech_worker, tier_dir / SPEECH_WORKER_NAME)
                expected = set(CRISPASR_RUNTIME_FILES) | set(MSVC_RUNTIME_FILES) | {SPEECH_WORKER_NAME, SPEAKER_WORKER_NAME}
                missing = sorted(name for name in expected if not (tier_dir / name).is_file())
                if missing:
                    raise ReleaseError(f"staged CrispASR {tier} missing {', '.join(missing)}")
                # The CLI --version path is before the CPU ISA guard, so every
                # tier can be smoke-tested on this build host.
                run.run_command(
                    f"smoke-engine-{tier}", [tier_dir / "crispasr.exe", "--version"],
                    log_name=f"smoke-engine-{tier}",
                )
            shutil.copy2(source / "LICENSE", shape / "LICENSE.txt")
            shutil.copy2(source / "THIRD_PARTY_NOTICES.txt", shape / "THIRD_PARTY_NOTICES.txt")
            for notice in ("LICENSE.txt", "THIRD_PARTY_NOTICES.txt"):
                if not (shape / notice).is_file():
                    raise ReleaseError(f"staged CrispASR notice missing: {notice}")
            try:
                engine_version = engine_version_from_probe_log(run.logs)
            except (OSError, ValueError) as error:
                raise ReleaseError(f"CrispASR baseline version probe returned an invalid version: {error}") from error
            run.sample_free()
        finally:
            if written_writer:
                storage.writer.unlink(missing_ok=True)
            run.coordinator_held = False
    run.set_step(
        "stage-crispasr-bundle", stage=str(stage), ggml_cpu_sha256=hashes,
        validations=validations, engine_version=engine_version,
    )
    return {"stage": stage, "hashes": hashes, "validations": validations, "version": engine_version}


def verify_no_model_weights_in_package(package: Path, zip_path: Path | None = None) -> None:
    hits = sorted(
        path.relative_to(package).as_posix() for path in package.rglob("*")
        if path.is_file() and path.name.casefold().endswith(MODEL_WEIGHT_SUFFIX)
    )
    manifest = package / "manifest.json"
    if manifest.is_file():
        entries = json.loads(manifest.read_bytes()).get("files", [])
        hits.extend(entry.get("path", "") for entry in entries if str(entry.get("path", "")).casefold().endswith(MODEL_WEIGHT_SUFFIX))
    if zip_path is not None and zip_path.is_file():
        with zipfile.ZipFile(zip_path) as archive:
            hits.extend(name for name in archive.namelist() if name.casefold().endswith(MODEL_WEIGHT_SUFFIX))
    if hits:
        raise ReleaseError(f"model weights are never packaged: {', '.join(sorted(set(hits)))}")


def extract_verified_zip(zip_path: Path, destination: Path, folder_name: str) -> Path:
    destination.mkdir(parents=True)
    seen: set[str] = set()
    with zipfile.ZipFile(zip_path) as archive:
        for info in archive.infolist():
            raw = info.filename
            if not raw or "\\" in raw or ":" in raw or raw.startswith("/"):
                raise ReleaseError(f"unsafe ZIP entry: {raw}")
            is_directory = info.is_dir()
            name = raw.rstrip("/") if is_directory else raw
            parts = name.split("/")
            if not name or any(part in ("", ".", "..") for part in parts):
                raise ReleaseError(f"unsafe ZIP entry: {raw}")
            if parts[0] != folder_name or len(parts) < 2:
                raise ReleaseError(f"ZIP entry outside release folder {folder_name}: {raw}")
            if (info.external_attr >> 16) & 0o170000 == 0o120000:
                raise ReleaseError(f"ZIP entry must not be a symbolic link: {raw}")
            folded = name.casefold()
            if folded in seen:
                raise ReleaseError(f"duplicate or case-colliding ZIP entry: {raw}")
            seen.add(folded)
            target = destination.joinpath(*parts)
            if is_directory:
                target.mkdir(parents=True, exist_ok=True)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(info) as source, target.open("wb") as output:
                shutil.copyfileobj(source, output)
    return destination / folder_name


def verify_windows_release(ctx: ReleaseContext, run: ReleaseRun, spec: package_windows.PackageSpec, result: package_windows.BuildResult) -> dict[str, Any]:
    manifest, file_count, total_bytes = package_windows.verify(result.package_dir)
    if manifest.get("version") != ctx.version or manifest.get("source_commit") != ctx.source_commit:
        raise ReleaseError("manifest version or source commit differs from the release identity")
    if manifest.get("source_dirty"):
        raise ReleaseError("package manifest records a dirty source tree")
    expected_paths = {item.destination for item in package_windows.required_sources(spec)} | {"NOTICE", "README.txt", "engine.json"}
    actual_paths = {entry["path"] for entry in manifest["files"]}
    if actual_paths != expected_paths:
        missing = sorted(expected_paths - actual_paths)
        extra = sorted(actual_paths - expected_paths)
        raise ReleaseError(f"package manifest destination set differs (missing {missing}, extra {extra})")
    verify_no_model_weights_in_package(result.package_dir, result.zip_path)
    windows_codec_release.verify_packaged_codec(ctx.pin, result.package_dir)
    if result.zip_path is None:
        raise ReleaseError("Windows release must include the verified ZIP archive")
    if result.engine_archive_path is None:
        raise ReleaseError("Windows release must include the verified engine-only archive")
    archive_sha = package_windows.sha256_file(result.zip_path)
    if archive_sha != result.zip_sha256:
        raise ReleaseError(f"ZIP SHA-256 changed after packaging: expected {result.zip_sha256}, got {archive_sha}")
    output_dir = getattr(ctx, "output", Path(result.engine_archive_path).parent)
    expected_engine_archive = expected_release_outputs(
        ctx.root, ctx.platform, ctx.version, Path(output_dir)
    )["engine_archive"]
    engine_archive = Path(result.engine_archive_path)
    if engine_archive != expected_engine_archive or not engine_archive.is_file():
        raise ReleaseError(
            f"engine archive differs from the expected output path: {engine_archive} (expected {expected_engine_archive})"
        )
    archive_identity, engine_archive_bytes, engine_archive_sha256 = (
        release_update_metadata.read_engine_archive_identity(engine_archive)
    )
    if (
        engine_archive_bytes != result.engine_archive_bytes
        or engine_archive_sha256 != result.engine_archive_sha256
    ):
        raise ReleaseError("engine archive bytes or SHA-256 changed after packaging")
    package_identity = json.loads((result.package_dir / "engine.json").read_text(encoding="utf-8"))
    release_update_metadata.validate_engine_identity(package_identity)
    release_update_metadata.verify_engine_identity(result.package_dir, package_identity)
    if archive_identity != package_identity:
        raise ReleaseError("engine archive identity differs from the packaged engine.json")
    metadata = release_update_metadata.load_release_metadata(Path(spec.update_metadata))
    release_update_metadata.validate_release_compatibility(metadata, ctx.version)
    if package_identity["min_app_version"] != metadata["engine_min_app_version"]:
        raise ReleaseError("packaged engine identity min_app_version differs from release metadata")
    if (
        package_identity["crispasr_revision"],
        package_identity["ggml_revision"],
    ) != (package_unix.CRISPASR_REVISION, package_unix.GGML_REVISION):
        raise ReleaseError("packaged engine identity revisions differ from the pinned release revisions")
    extracted_root = run.target / "verify-zip"
    if extracted_root.exists():
        raise ReleaseError(f"ZIP verification directory already exists: {extracted_root}")
    extracted = extract_verified_zip(result.zip_path, extracted_root, spec.folder_name)
    extracted_manifest, extracted_count, extracted_bytes = package_windows.verify(extracted)
    if extracted_manifest != manifest or extracted_count != file_count or extracted_bytes != total_bytes:
        raise ReleaseError("extracted ZIP verification differs from the assembled package")
    windows_codec_release.verify_packaged_codec(ctx.pin, extracted)
    folder_files = sorted(path.relative_to(result.package_dir).as_posix() for path in result.package_dir.rglob("*") if path.is_file())
    zip_files = sorted(path.relative_to(extracted).as_posix() for path in extracted.rglob("*") if path.is_file())
    if folder_files != zip_files:
        raise ReleaseError("ZIP file list differs from the assembled folder")
    protocol_command = [
        sys.executable, "-B", str(ctx.root / "native/audio-codec/tests/protocol.py"),
        str(extracted / package_windows.CODEC_EXE_NAME),
    ]
    run.run_command("verify-codec-protocol", protocol_command, log_name="verify-codec-protocol")
    return {
        "manifest": manifest,
        "file_count": file_count,
        "total_bytes": total_bytes,
        "zip_bytes": result.zip_path.stat().st_size,
        "zip_sha256": archive_sha,
        "codec_protocol_log": str(run.logs / "verify-codec-protocol.log"),
        "extracted": str(extracted),
        "engine_archive": str(engine_archive),
        "engine_archive_bytes": engine_archive_bytes,
        "engine_archive_sha256": engine_archive_sha256,
        "engine_identity": archive_identity,
        "verifications": {
            "package_manifest": "passed",
            "extracted_zip_manifest": "passed",
            "codec_pin": "passed",
            "codec_protocol": "passed",
            "no_model_weights": "passed",
            "engine_identity": "passed",
            "engine_archive": "passed",
        },
    }


def build_windows(ctx: ReleaseContext) -> dict[str, Any]:
    run = ReleaseRun(ctx)
    run.allocate()
    try:
        # Stage the pinned codec first so missing or changed pins stop the longest work early.
        codec_stage = run.target / "codec-stage"
        print("[release] stage-codec: verifying pinned Windows codec archives", flush=True)
        windows_codec_release.stage(ctx.pin, Path(ctx.inputs["codec_runtime_zip"]), Path(ctx.inputs["codec_source_bundle"]), codec_stage)
        run.sample_free()
        run.set_step("stage-codec", stage=str(codec_stage), files=len(list(codec_stage.rglob("*"))))
        app_result = run.run_cargo_batch(
            "build-app",
            ["build", "--release", "--manifest-path", "crates/iced-app/Cargo.toml", "--bin", "utterlane"],
            "build-app",
        )
        worker_result = run.run_cargo_batch(
            "build-speech-worker",
            ["build", "--release", "--manifest-path", "crates/local-asr/Cargo.toml", "--bin", "utterlane-speech-worker"],
            "build-speech-worker",
        )
        updater_result = run.run_cargo_batch(
            "build-updater",
            ["build", "--release", "--manifest-path", "crates/updater/Cargo.toml", "--bin", "utterlane-updater"],
            "build-updater",
        )
        app_exe = Path(app_result["target"]) / "release" / package_windows.APP_EXE_NAME
        speech_worker = Path(worker_result["target"]) / "release" / SPEECH_WORKER_NAME
        updater_exe = Path(updater_result["target"]) / "release" / package_windows.UPDATER_EXE_NAME
        if not app_exe.is_file():
            raise ReleaseError(f"release application was not produced: {app_exe}")
        if not speech_worker.is_file():
            raise ReleaseError(f"release speech worker was not produced: {speech_worker}")
        if not updater_exe.is_file():
            raise ReleaseError(f"release updater helper was not produced: {updater_exe}")
        staged = stage_windows_crispasr_bundle(ctx, run, speech_worker)
        if package_windows.source_is_dirty(ctx.root):
            raise ReleaseError("checkout became dirty during the release build; refusing to package")
        spec = package_windows.PackageSpec(
            version=ctx.version, exe=app_exe.resolve(),
            codec=(codec_stage / package_windows.CODEC_EXE_NAME).resolve(),
            crispasr_dir=staged["stage"].resolve(), output_root=ctx.output.resolve(),
            source_commit=ctx.source_commit, source_url=ctx.source_url,
            source_dirty=False, make_zip=True,
            updater=updater_exe.resolve(), engine_version=staged["version"],
            crispasr_revision=package_unix.CRISPASR_REVISION,
            ggml_revision=package_unix.GGML_REVISION,
            update_metadata=(ctx.root / "native" / "release-update.json").resolve(),
        )
        result = package_windows.build(spec)
        run.sample_free()
        run.set_step("package-windows", package_dir=str(result.package_dir), zip_path=str(result.zip_path),
                     file_count=result.file_count, total_bytes=result.total_bytes, zip_sha256=result.zip_sha256,
                     engine_archive_path=str(result.engine_archive_path),
                     engine_archive_bytes=result.engine_archive_bytes,
                     engine_archive_sha256=result.engine_archive_sha256,
                     engine_id=(result.engine_identity or {}).get("engine_id"))
        verification = verify_windows_release(ctx, run, spec, result)
        outputs = expected_release_outputs(ctx.root, ctx.platform, ctx.version, ctx.output)
        receipt = {
            "schema": 1,
            "platform": ctx.platform,
            "version": ctx.version,
            "source_commit": ctx.source_commit,
            "source_url": ctx.source_url,
            "built_utc": now_utc(),
            "outputs": {key: str(path) for key, path in outputs.items()},
            "package_dir": str(result.package_dir),
            "zip": str(result.zip_path),
            "zip_bytes": verification["zip_bytes"],
            "zip_sha256": verification["zip_sha256"],
            "engine_archive": {
                "path": verification["engine_archive"],
                "bytes": verification["engine_archive_bytes"],
                "sha256": verification["engine_archive_sha256"],
            },
            "engine_identity": verification["engine_identity"],
            "manifest_files": verification["file_count"],
            "package_bytes": verification["total_bytes"],
            "manifest_version": verification["manifest"]["version"],
            "source_dirty": verification["manifest"]["source_dirty"],
            "model_weights": "none",
            "engine_tiers": {
                tier: {
                    "ggml_cpu_sha256": staged["hashes"][tier],
                    "validation": staged["validations"][f"engine-{tier}"],
                    "speaker_validation": staged["validations"][f"speaker-{tier}"],
                }
                for tier in WINDOWS_TIERS
            },
            "codec_pin": str(windows_codec_release.PIN),
            "codec_pin_payload_sha256": {
                name: record.get("sha256") for name, record in sorted(ctx.pin.get("payload", {}).items())
            },
            "codec_protocol": {"exit_code": 0, "log": verification["codec_protocol_log"]},
            "verifications": verification["verifications"],
            "toolchain": ctx.toolchain,
            "inputs": ctx.inputs,
            "crispasr_pins": {
                "repository": package_unix.CRISPASR_REPOSITORY,
                "revision": package_unix.CRISPASR_REVISION,
                "ggml_repository": package_unix.GGML_REPOSITORY,
                "ggml_revision": package_unix.GGML_REVISION,
            },
            "scratch": {
                "lane": ctx.scratch_lane,
                "target": str(run.target),
                "receipt": str(run.receipt),
                "cargo_batches": run.data.get("cargo_receipts", []),
            },
            "manual_gates": [
                "code signing",
                "model-dependent recognition and live speaker labels after a user-selected model download",
                "release publication and full native packaging on every published target",
            ],
        }
        json_write(outputs["receipt"], receipt)
        run.set_step("write-receipt", receipt=str(outputs["receipt"]))
        run.finish(status="open", reason="Local Windows release built and verified; inspect evidence and retain or close with scripts/build_scratch.py.")
        return {"platform": ctx.platform, "outputs": {key: str(path) for key, path in outputs.items()},
                "receipt": receipt, "build_receipt": str(run.receipt), "scratch_target": str(run.target)}
    except BaseException as error:
        try:
            run.finish(status="unresolved", reason=f"Local Windows release failed: {error}")
        except Exception:
            pass
        raise


def build_unix(ctx: ReleaseContext) -> dict[str, Any]:
    outputs = expected_release_outputs(ctx.root, ctx.platform, ctx.version, ctx.output)
    run = ReleaseRun(ctx)
    run.allocate()
    try:
        work_parent = run.target / "unix"
        work = work_parent / "work"
        work_parent.mkdir(parents=True)
        ctx.output.parent.mkdir(parents=True, exist_ok=True)
        relocate_parent = run.target / "unix-verify"
        relocate = relocate_parent / "relocated package"
        relocate_parent.mkdir()
        env = dict(os.environ, RUSTUP_TOOLCHAIN=RUST_TOOLCHAIN, CARGO_INCREMENTAL="0", PYTHONDONTWRITEBYTECODE="1")
        storage = run.storage
        args = SimpleNamespace(peak_bytes=ctx.peak_bytes, reserve_bytes=ctx.reserve_bytes)
        written_writer = False
        with build_scratch.coordinator(storage.scratch):
            run.coordinator_held = True
            try:
                storage.check_writer()
                admission = storage.admission(run.lane_dir, run.lane_dir / "peak.json", args)
                if not admission["admitted"]:
                    raise ReleaseError(
                        f"scratch admission refused before Unix build: free {admission['baseline_free_bytes']}, "
                        f"required {admission['required_free_bytes']}"
                    )
                run.peak_budget = max(run.peak_budget, admission["peak_budget_bytes"])
                run.data["peak_budget_bytes"] = run.peak_budget
                build_scratch.write_json(storage.writer, {"receipt": str(run.receipt)})
                written_writer = True
                run.run_command(
                    "build-unix-release",
                    [sys.executable, "-B", str(ctx.root / "scripts/build_unix_release.py"),
                     "build", "--platform", ctx.platform, "--scratch", str(work), "--output", str(ctx.output),
                     "--update-metadata", str(ctx.root / "native" / "release-update.json")],
                    log_name="build-unix-release", env=env,
                )
                run.run_command(
                    "verify-unix-runtime",
                    [sys.executable, "-B", str(ctx.root / "scripts/verify_unix_runtime.py"),
                     "--platform", ctx.platform, "--archive", str(outputs["archive"]),
                     "--sources", str(outputs["sources"]), "--receipt", str(outputs["receipt"]),
                     "--relocate", str(relocate), "--source-commit", ctx.source_commit],
                    log_name="verify-unix-runtime", env=env,
                )
            finally:
                if written_writer:
                    storage.writer.unlink(missing_ok=True)
                run.coordinator_held = False
        missing = [str(path) for path in outputs.values() if not path.is_file()]
        if missing:
            raise ReleaseError(f"Unix release outputs missing after verification: {', '.join(missing)}")
        run.finish(status="open", reason="Local Unix release built and verified; inspect evidence and retain or close with scripts/build_scratch.py.")
        return {
            "platform": ctx.platform, "outputs": {key: str(path) for key, path in outputs.items()},
            "build_receipt": str(run.receipt), "scratch_target": str(run.target),
            "logs": {"build": str(run.logs / "build-unix-release.log"),
                     "verify": str(run.logs / "verify-unix-runtime.log")},
        }
    except BaseException as error:
        try:
            run.finish(status="unresolved", reason=f"Local Unix release failed: {error}")
        except Exception:
            pass
        raise


def build_release(ctx: ReleaseContext) -> dict[str, Any]:
    if ctx.platform == "windows-x64":
        return build_windows(ctx)
    return build_unix(ctx)


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(description=__doc__)
    result.add_argument("command", choices=("plan", "build"))
    result.add_argument("--platform", choices=PLATFORMS, default=None,
                        help="native release target; defaults to the current host platform")
    result.add_argument("--output", type=Path, required=True,
                        help="new directory receiving the release artifacts (outside the checkout, store and scratch)")
    result.add_argument("--scratch", type=Path, default=None,
                        help="private local build scratch root (defaults to the build-scratch project root)")
    result.add_argument("--store", type=Path, default=None,
                        help="read-only established release store used to resolve pinned local codec archives")
    result.add_argument("--inputs-root", type=Path, default=None,
                        help="directory holding pinned build-input checkouts (default: <store parent>/build-inputs)")
    result.add_argument("--crispasr-source", type=Path,
                        help="existing pinned CrispASR checkout with initialized ggml and c2pa-audio submodules")
    result.add_argument("--codec-runtime-zip", type=Path,
                        help="existing pinned Windows codec runtime ZIP (offline; verified against the codec pin)")
    result.add_argument("--codec-source-bundle", type=Path,
                        help="existing pinned Windows codec corresponding-source bundle (offline; verified against the pin)")
    result.add_argument("--source-url", help="http(s) repository URL embedded in package notices; defaults to origin")
    result.add_argument("--peak-bytes", type=int, default=DEFAULT_PEAK_BYTES,
                        help=f"conservative or measured scratch peak budget (default {DEFAULT_PEAK_BYTES})")
    result.add_argument("--reserve-bytes", type=int, default=build_scratch.RESERVE,
                        help=f"free-space reserve admitted with the peak (default {build_scratch.RESERVE})")
    result.add_argument("--jobs", type=int, default=DEFAULT_JOBS,
                        help="parallel native build jobs (default min(8, CPU count))")
    result.add_argument("--variant", default="default", help="build-scratch lane variant label")
    return result


def resolve_defaults(args: argparse.Namespace) -> None:
    scratch_default, store_default = build_scratch.default_roots()
    if args.scratch is None:
        args.scratch = scratch_default
    if args.store is None:
        args.store = store_default
    if args.peak_bytes < 1 or args.reserve_bytes < 1 or args.jobs < 1:
        raise ReleaseError("--peak-bytes, --reserve-bytes and --jobs must be positive")


def report_preflight_failure(error: PreflightError) -> None:
    print("Preflight failed; no release build was started.", file=sys.stderr)
    print(f"{len(error.problems)} problem(s):", file=sys.stderr)
    for problem in error.problems:
        print(f"  - {problem}", file=sys.stderr)


def main(argv: list[str] | None = None) -> int:
    arguments = parser().parse_args(argv)
    try:
        resolve_defaults(arguments)
    except ReleaseError as error:
        print(f"Release build refused: {error}", file=sys.stderr)
        return 1
    try:
        context = prepare(arguments)
    except PreflightError as error:
        report_preflight_failure(error)
        return 1
    except (OSError, ValueError, build_scratch.Refused) as error:
        print(f"Preflight failed; no release build was started: {error}", file=sys.stderr)
        return 1
    plan = build_plan(context)
    if arguments.command == "plan":
        print(json.dumps(plan, indent=2, sort_keys=True))
        return 0
    for warning in context.warnings:
        print(f"Warning: {warning}", file=sys.stderr)
    try:
        result = build_release(context)
    except (ReleaseError, OSError, ValueError, subprocess.SubprocessError,
            package_windows.PackagerError, build_scratch.Refused) as error:
        print(f"Local release build failed: {error}", file=sys.stderr)
        return 1
    print(f"Local release built and verified for {result['platform']}")
    for name, path in result["outputs"].items():
        print(f"  {name}: {path}")
    if "receipt" in result and isinstance(result["receipt"], dict):
        print(f"  zip_sha256: {result['receipt']['zip_sha256']}")
        print(f"  manifest_files: {result['receipt']['manifest_files']}")
    if "build_receipt" in result:
        print(f"  build_receipt: {result['build_receipt']}")
        print(f"  scratch_target: {result['scratch_target']}")
    if "logs" in result:
        for name, path in result["logs"].items():
            print(f"  {name}_log: {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
