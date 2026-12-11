# SPDX-License-Identifier: Apache-2.0
"""Verify extracted native dependencies, run local witnesses, and record release assets."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tarfile
import wave

from build_unix_release import native_environment
import package_unix as package
from package_windows import MODEL_PIN, REPOSITORY_ROOT as ROOT, load_model_pins, sha256_file


HOST_LIBRARY_PREFIXES = ("/lib/", "/lib64/", "/usr/lib/", "/usr/lib64/")
MACOS_SYSTEM_PREFIXES = ("/usr/lib/", "/System/Library/")
SPEECH_FIXTURE = ROOT / "crates/desktop/tests/fixtures/jfk-inaugural-1961-ask-what.wav"


def inspect(command, env):
    result = subprocess.run(
        list(map(str, command)), env=env, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, text=True, timeout=60, check=True,
    )
    return result.stdout


def elf_runpaths(output):
    needed = re.findall(r"\(NEEDED\).*?\[([^]]*)\]", output)
    if any("/" in dependency for dependency in needed):
        raise ValueError(f"absolute or private-path ELF dependency: {needed}")
    paths = []
    for path in re.findall(r"\((?:RPATH|RUNPATH)\).*?\[([^]]*)\]", output):
        paths.extend(path.split(":"))
    if any(path not in ("$ORIGIN", "${ORIGIN}") for path in paths):
        raise ValueError(f"non-relocatable ELF loader path: {paths}")
    return paths


def version_tuple(text):
    # The tools omit a zero patch component on some binaries.
    return tuple(int(part) for part in (text + ".0.0").split(".")[:3])


def macho_metadata(output, floor):
    commands = re.split(r"^Load command \d+", output, flags=re.MULTILINE)
    versions = []
    for command in commands:
        if "cmd LC_BUILD_VERSION" in command:
            versions.extend(re.findall(r"^\s*minos\s+([\d.]+)\s*$", command, flags=re.MULTILINE))
        elif "cmd LC_VERSION_MIN_MACOSX" in command:
            versions.extend(re.findall(r"^\s*version\s+([\d.]+)\s*$", command, flags=re.MULTILINE))
    if len(versions) != 1 or version_tuple(versions[0]) > version_tuple(floor):
        raise ValueError(f"Mach-O deployment target does not fit {floor}: {versions}")
    paths = re.findall(r"\bpath\s+(\S+)\s+\(offset \d+\)", "\n".join(
        command for command in commands
        if "cmd LC_RPATH" in command
    ))
    if any(path not in ("@loader_path", "@executable_path") for path in paths):
        raise ValueError(f"non-relocatable Mach-O loader path: {paths}")
    return versions[0], paths


def private_library(name):
    return any(re.match(rf"lib{family}[.]", name) for family in (
        *package.ENGINE_LIBRARIES, *package.CODEC_LIBRARIES,
    ))


def audit_elf(binary, root, env):
    header = inspect(["readelf", "-W", "-h", "-l", "-d", "--version-info", binary], env)
    if not re.search(r"Machine:\s+Advanced Micro Devices X86-64", header) or not re.search(r"Class:\s+ELF64", header):
        raise ValueError(f"{binary.name}: expected an ELF64 x86_64 binary")
    elf_runpaths(header)
    interpreter = re.search(r"Requesting program interpreter:\s+([^]]+)", header)
    if interpreter and not interpreter[1].startswith(HOST_LIBRARY_PREFIXES):
        raise ValueError(f"{binary.name}: non-system ELF interpreter {interpreter[1]}")
    dependencies = inspect(["ldd", "-r", binary], env)
    if re.search(r"not found|undefined symbol", dependencies):
        raise ValueError(f"{binary.name}: unresolved ELF dependency\n{dependencies}")
    system = set()
    bundled = set()
    for name, location in re.findall(r"^\s*(\S+)\s+=>\s+(/\S.*?)\s+\(0x", dependencies, re.MULTILINE):
        resolved = Path(location).resolve()
        if resolved.is_relative_to(root):
            bundled.add(f"{name} -> {resolved.relative_to(root)}")
        elif private_library(name) or not str(resolved).startswith(HOST_LIBRARY_PREFIXES):
            raise ValueError(f"{binary.name}: dependency escaped package: {name} -> {location}")
        else:
            system.add(f"{name} -> {resolved}")
    versions = header.partition("Version needs section")[2]
    return {
        "interpreter": interpreter[1] if interpreter else None,
        "required_abi_symbols": sorted(set(re.findall(r"Name: ((?:GLIBCXX|GLIBC|CXXABI)_[\d.]+)\b", versions))),
        "system_dependencies": sorted(system), "bundled_dependencies": sorted(bundled),
    }


def audit_macho(binary, root, executable, architecture, env):
    if inspect(["lipo", "-archs", binary], env).split() != [architecture]:
        raise ValueError(f"{binary.name}: expected a single {architecture} Mach-O slice")
    floor, rpaths = macho_metadata(inspect(["otool", "-l", binary], env), package.MACOS_DEPLOYMENT_TARGET)
    links = inspect(["otool", "-L", binary], env).splitlines()[1:]
    system = set()
    bundled = set()
    prefixes = {"@loader_path": binary.parent, "@executable_path": executable.parent}
    for line in links:
        dependency = line.strip().split(" (compatibility version ", 1)[0]
        if dependency.startswith(MACOS_SYSTEM_PREFIXES):
            if private_library(Path(dependency).name):
                raise ValueError(f"{binary.name}: unexpected system resolution for {dependency}")
            system.add(dependency)
            continue
        token, _, name = dependency.partition("/")
        candidates = [prefixes[path] / name for path in rpaths] if token == "@rpath" else (
            [prefixes[token] / name] if token in prefixes else []
        )
        for candidate in candidates:
            resolved = candidate.resolve()
            if resolved.is_relative_to(root) and resolved.is_file():
                bundled.add(f"{dependency} -> {resolved.relative_to(root)}")
                break
        else:
            raise ValueError(f"{binary.name}: non-relocatable Mach-O dependency {dependency}")
    return {"minimum_os": floor, "system_dependencies": sorted(system), "bundled_dependencies": sorted(bundled)}


def asset(path):
    return {"bytes": path.stat().st_size, "sha256": sha256_file(path)}


def verify_sources(path, expected_record):
    seen = set()
    expected = {data["archive"]: data for name, data in expected_record["inputs"].items()
                if not name.endswith("_model")}
    with tarfile.open(path, "r|gz") as archive:
        for member in archive:
            if (not member.isreg() or member.name in seen
                    or member.name not in expected.keys() | {"sources.json"}):
                raise ValueError(f"unexpected corresponding-source archive member: {member.name}")
            seen.add(member.name)
            with archive.extractfile(member) as stream:
                if member.name == "sources.json":
                    if json.load(stream) != expected_record:
                        raise ValueError("source archive record differs from native runtime record")
                else:
                    evidence = expected[member.name]
                    if (member.size != evidence["bytes"]
                            or hashlib.file_digest(stream, "sha256").hexdigest() != evidence["sha256"]):
                        raise ValueError(f"corresponding-source hash mismatch: {member.name}")
    if seen != expected.keys() | {"sources.json"}:
        raise ValueError("corresponding-source archive is incomplete")


def speech_request(path):
    with wave.open(str(path), "rb") as source:
        frames = source.getnframes()
        rate = source.getframerate()
        channels = source.getnchannels()
        if (rate, channels, source.getsampwidth()) != (16000, 1, 2):
            raise ValueError("invalid format for the resident speech fixture")
        # Header mirrors the 12-byte read_request header in the Rust worker.
        return struct.pack("<IIHBB", frames * channels, rate, channels, 2, 1) + b"en" + source.readframes(frames)


def speech_text(output):
    ready, _, remaining = output.partition(b"\n")
    if re.fullmatch(rb"READY [0-9]+", ready):
        while remaining:
            line, _, remaining = remaining.partition(b"\n")
            if re.fullmatch(rb"PROGRESS \d+ \d+", line):
                continue
            length = re.fullmatch(rb"TEXT ([0-9]+)", line)
            if length and len(remaining) == int(length[1]):
                return remaining
            break
    raise ValueError("invalid terminal TEXT frame from resident speech worker")


def witness(executable, resources, relocated, platform, env):
    work = executable.parent
    engine = work / "crispasr"
    codec = work / "utterlane-audio-codec"
    def programs(*command):
        return subprocess.run(
            list(map(str, command)), cwd=relocated, env=env, check=True, timeout=180, capture_output=True,
        )

    if b"utterlane [--data-dir" not in programs(executable, "--help").stdout:
        raise ValueError("relocated app did not return the expected command help")
    models = load_model_pins(MODEL_PIN)
    speech = resources / models["speech"].package_path
    speaker = resources / models["speaker"].package_path
    programs(engine / "crispasr", "--no-prints", "--dry-run-resolve", "--model", speech)
    subprocess.run(
        [sys.executable, "-B", str(ROOT / "native/audio-codec/tests/protocol.py"), str(codec), "-v"],
        cwd=relocated, env=env, timeout=240, check=True,
    )
    subprocess.run(
        [sys.executable, "-B", str(ROOT / "native/speaker-stream/tests/protocol.py"),
         str(engine / "utterlane-speaker-stream"), str(speaker), env["UTTERLANE_SPEAKER_SMOKE_WAV"]],
        cwd=relocated, env=env, timeout=240, check=True,
    )
    library = "libcrispasr.so" if package.linux(platform) else "libcrispasr.dylib"
    result = subprocess.run(
        list(map(str, (engine / "utterlane-speech-worker", engine / library, speech, "parakeet", 4))),
        input=speech_request(SPEECH_FIXTURE), cwd=relocated, env=env, check=True, timeout=180, capture_output=True,
    )
    if not re.search(rb"ask what you can do for your country", speech_text(result.stdout), re.IGNORECASE):
        raise ValueError("relocated speech worker did not transcribe the known local clip")


def verify_runtime(args):
    manifest = package.verify(args.archive, args.platform, args.source_commit, args.tag, MODEL_PIN)
    root = args.relocate / f"{package.PREFIX}-{manifest['version']}-{args.platform}"
    args.relocate.mkdir()
    root = root.resolve()
    with tarfile.open(args.archive) as archive:
        archive.extractall(args.relocate, filter="data")
    native_record_path = root / package.target_path(args.platform, package.NATIVE_RECORD)
    record = json.loads(native_record_path.read_bytes())
    verify_sources(args.sources, record)
    executable = root / package.target_path(args.platform, "utterlane")
    env = native_environment(args.platform)
    dependencies = {}
    plasma_plugin = None
    if package.linux(args.platform):
        package_files = inspect(["dpkg-query", "-L", "layer-shell-qt"], env).splitlines()
        plasma_plugin = next((name for name in package_files if "/wayland-shell-integration/" in name
                              and name.endswith(".so") and Path(name).is_file()), None)
        if not plasma_plugin:
            raise ValueError("the Plasma Wayland layer-shell plugin is missing")
    for name, info in manifest["files"].items():
        if info["mode"] != 0o755 and not re.search(r"\.so(?:\.\d+)*$|\.dylib$", name):
            continue
        binary = root / name
        if package.linux(args.platform):
            dependencies[name] = audit_elf(binary, root, env)
        else:
            architecture = "arm64" if args.platform == "macos-arm64" else "x86_64"
            dependencies[name] = audit_macho(binary, root, executable, architecture, env)
    witness(executable, native_record_path.parent.parent, root, args.platform, env)
    receipt = {
        "schema": 1, "version": manifest["version"], "platform": args.platform,
        "source_commit": args.source_commit, "runner": record["runner"], "runner_image": record["runner_image"],
        "files": {args.archive.name: asset(args.archive), args.sources.name: asset(args.sources)},
        "native_linkage": dependencies,
        "plasma_host_plugin_on_runner": plasma_plugin,
        "witnesses": ["app command help", "CrispASR model probe", "resident clip recognition",
                      "speaker worker protocol", "codec worker protocol without optional generator"],
    }
    with args.receipt.open("x", encoding="utf-8") as stream:
        json.dump(receipt, stream, indent=2, sort_keys=True)
        stream.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", required=True, choices=package.PLATFORMS)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--tag")
    for name in ("archive", "sources", "relocate", "receipt"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    try:
        verify_runtime(parser.parse_args())
    except (OSError, EOFError, KeyError, ValueError, tarfile.TarError, package.PackagerError,
            subprocess.SubprocessError) as error:
        parser.exit(1, f"Native runtime verification failed: {error}\n")


if __name__ == "__main__":
    main()
