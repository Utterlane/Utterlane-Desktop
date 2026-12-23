# SPDX-License-Identifier: Apache-2.0
"""Build a native Unix release in a fresh runner scratch root after input admission."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import platform as host
import re
import shutil
import subprocess
import sys
import tarfile
import tomllib
from urllib.request import urlopen

if __package__:
    from . import package_unix as package
    from . import release_update_metadata
    from .package_windows import REPOSITORY_ROOT as ROOT, sha256_file
else:
    import package_unix as package
    import release_update_metadata
    from package_windows import REPOSITORY_ROOT as ROOT, sha256_file


PUBLIC_DESKTOP = "https://github.com/Utterlane/Utterlane-Desktop"
SWAY_LOCK = ROOT / "native/wayland-hud/Cargo.lock"
UPDATER_MANIFEST = ROOT / "crates/updater/Cargo.toml"
UPDATER_BINARY = "utterlane-updater"
LINUX_DEPS = (
    "libasound2-dev", "libwayland-dev", "libx11-dev", "libxcb1-dev", "libxkbcommon-dev",
    "libxkbcommon-x11-dev", "pkg-config", "patchelf", "qt6-base-dev", "qt6-declarative-dev",
    "qt6-wayland", "liblayershellqtinterface-dev", "layer-shell-qt", "qml6-module-qtquick",
    "qml6-module-qtquick-controls", "qml6-module-qtquick-templates",
    "qml6-module-qtquick-layouts", "qml6-module-qtqml-workerscript",
)


def run(*args, cwd=ROOT, capture=False, env=None):
    result = subprocess.run(
        list(map(str, args)), cwd=cwd, env=env, check=True, text=True,
        stdout=subprocess.PIPE if capture else None,
    )
    return result.stdout.strip() if capture else None


def git(root, *args):
    return run("git", "-C", root, *args, capture=True)


def checkout(repository, revision, path):
    run("git", "init", "-q", path)
    run("git", "-C", path, "fetch", "--depth=1", "--no-tags", repository, revision)
    run("git", "-C", path, "checkout", "--detach", "FETCH_HEAD")
    if git(path, "rev-parse", "HEAD") != revision:
        raise ValueError(f"{path.name}: checkout does not match the source pin")


def download(url, output, size, digest):
    with urlopen(url, timeout=90) as response, output.open("xb") as destination:
        remaining = size
        while remaining:
            data = response.read(min(remaining, 1024 * 1024))
            if not data:
                break
            destination.write(data)
            remaining -= len(data)
        if remaining or response.read(1):
            raise ValueError(f"{output.name}: wrong download size")
    if sha256_file(output) != digest:
        raise ValueError(f"{output.name}: wrong download SHA-256")


def codec_options(pin, prefix, platform):
    options = [f"--prefix={prefix}", *pin["ffmpeg"]["configure"]]
    if not package.linux(platform):
        options.append("--install-name-dir=@loader_path")
    return options


def admit(pin, platform):
    if not pin["redistribution_approved"] or platform not in pin["platforms"]:
        raise ValueError("Unix codec redistribution is not approved in native/audio-codec/ffmpeg-unix.toml")
    if package.linux(platform) and not SWAY_LOCK.is_file():
        raise ValueError("Linux helper Cargo.lock is not admitted; resolve and review the pinned wlroots inputs first")


def native_environment(platform):
    arm = platform == "macos-arm64"
    expected = ("Linux" if package.linux(platform) else "Darwin", "arm64" if arm else "x86_64")
    if (host.system(), host.machine()) != expected:
        raise ValueError(f"{platform} expects a native {expected[0]} {expected[1]} runner")
    env = os.environ.copy()
    env.update(CARGO_INCREMENTAL="0", PYTHONDONTWRITEBYTECODE="1")
    for variable in ("LD_LIBRARY_PATH", "LD_PRELOAD", "DYLD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH",
                     "DYLD_INSERT_LIBRARIES"):
        env.pop(variable, None)
    if not package.linux(platform):
        env["MACOSX_DEPLOYMENT_TARGET"] = package.MACOS_DEPLOYMENT_TARGET
    return env


def copy(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, destination)


def stage_libraries(source, destination, names, platform):
    extension = ".so" if package.linux(platform) else ".dylib"
    for name in names:
        stem = f"lib{name}"
        pattern = rf"{stem}\.so(?:\.\d+)*" if package.linux(platform) else rf"{stem}(?:\.\d+)*\.dylib"
        # Materialize the SONAME/install-name aliases in the archive so it
        # works with extractors that do not restore Unix symlinks.
        for library in source.glob(f"{stem}*"):
            if re.fullmatch(pattern, library.name):
                copy(library, destination / library.name)
        if not (destination / f"{stem}{extension}").is_file():
            raise ValueError(f"{stem}: missing library in {source}")


def build_codec(pin, platform, work, payload, env, jobs):
    ffmpeg = work / "ffmpeg"
    source = pin["ffmpeg"]
    checkout(source["repository"], source["revision"], ffmpeg)
    if git(ffmpeg, "rev-parse", "HEAD^{tree}") != source["tree"]:
        raise ValueError("FFmpeg source tree does not match its pin")

    amr = pin["opencore_amr"]
    amr_archive = work / f"opencore-amr-{amr['version']}.tar.gz"
    download(amr["url"], amr_archive, amr["bytes"], amr["sha256"])
    with tarfile.open(amr_archive) as archive:
        archive.extractall(work, filter="data")
    amr_source = work / f"opencore-amr-{amr['version']}"
    amr_prefix = work / "amr-sdk"
    run("./configure", f"--prefix={amr_prefix}", "--disable-shared", "--enable-static",
        cwd=amr_source, env={**env, "CFLAGS": "-fPIC", "CXXFLAGS": "-fPIC"})
    run("make", f"-j{jobs}", cwd=amr_source, env=env)
    run("make", "install", cwd=amr_source, env=env)

    sdk = work / "ffmpeg-sdk"
    ffmpeg_env = {**env, "PKG_CONFIG_LIBDIR": str(amr_prefix / "lib/pkgconfig"), "PKG_CONFIG_PATH": ""}
    options = codec_options(pin, sdk, platform)
    run("./configure", *options, cwd=ffmpeg, env=ffmpeg_env)
    config = (ffmpeg / "config.h").read_text()
    components = (ffmpeg / "config_components.h").read_text()
    for marker in ('#define CONFIG_GPL 0', '#define CONFIG_NONFREE 0', '#define CONFIG_VERSION3 1'):
        if marker not in config:
            raise ValueError(f"FFmpeg configuration lost {marker}")
    for marker in ("LIBOPENCORE_AMRNB_DECODER", "LIBOPENCORE_AMRWB_DECODER", "AAC_ENCODER"):
        if f"#define CONFIG_{marker} 1" not in components:
            raise ValueError(f"FFmpeg configuration lost {marker}")
    run("make", f"-j{jobs}", cwd=ffmpeg, env=ffmpeg_env)
    run("make", "install", cwd=ffmpeg, env=ffmpeg_env)

    codec = work / "codec"
    stage = work / "codec-install"
    run("cmake", "-S", ROOT / "native/audio-codec", "-B", codec,
        "-DCMAKE_BUILD_TYPE=Release", f"-DFFMPEG_ROOT={sdk}", "-DBUILD_TESTING=OFF", env=env)
    run("cmake", "--build", codec, "--parallel", jobs, env=env)
    run("cmake", "--install", codec, "--prefix", stage, env=env)
    copy(stage / "bin/utterlane-audio-codec", payload / "utterlane-audio-codec")
    stage_libraries(sdk / "lib", payload, package.CODEC_LIBRARIES, platform)
    if package.linux(platform):
        for binary in (payload / "utterlane-audio-codec", *sorted(payload.glob("lib*.so*"))):
            run("patchelf", "--set-rpath", "$ORIGIN", binary, env=env)

    notices = payload / "licenses"
    copy(ffmpeg / "COPYING.LGPLv3", notices / "FFmpeg-COPYING.LGPLv3")
    copy(ffmpeg / "LICENSE.md", notices / "FFmpeg-LICENSE.md")
    copy(amr_source / "LICENSE", notices / "OpenCORE-COPYING.txt")
    (notices / "OpenCORE-NOTICE.txt").write_text(
        "OpenCORE AMR: Copyright (C) 1998-2009 PacketVideo and (C) 2009 Martin Storsjö. "
        "The sources include 3GPP TS 26.073 and TS 26.173 derived material and patent notices. "
        f"Retain the notices in the exact source at {amr['url']}.\n", encoding="utf-8")
    (notices / "FFmpeg-THIRD-PARTY-NOTICES.txt").write_text(
        "This software is based in part on the work of the Independent JPEG Group. "
        "No changes were made to FFmpeg's IJG-derived files. "
        "OpenCORE AMR is compiled into the shared LGPLv3 libavcodec; see OpenCORE-COPYING.txt "
        "and OpenCORE-NOTICE.txt. See FFmpeg-LICENSE.md and the matching source for file-level notices.\n",
        encoding="utf-8")
    (notices / "FFmpeg-build.txt").write_text(
        "configure " + " ".join(options) + "\n\n" + config + "\n" + components, encoding="utf-8")
    return ffmpeg, amr_archive


def build_engine(work, payload, platform, env, jobs):
    source = work / "crispasr"
    checkout(package.CRISPASR_REPOSITORY, package.CRISPASR_REVISION, source)
    run("git", "-C", source, "submodule", "update", "--init", "--depth=1",
        "--", "ggml", "third_party/c2pa-audio")
    if git(source / "ggml", "rev-parse", "HEAD") != package.GGML_REVISION:
        raise ValueError("ggml source does not match the release pin")
    origin = "$ORIGIN" if package.linux(platform) else "@loader_path"
    # Do not let the runner's AVX level or extra packages become required on a
    # recipient's machine. The codec helper owns compressed-media decoding.
    flags = [
        "-DCMAKE_BUILD_TYPE=Release", "-DGGML_NATIVE=OFF", "-DGGML_OPENMP=OFF",
        "-DCMAKE_DISABLE_FIND_PACKAGE_OpenMP=TRUE", "-DGGML_METAL=OFF", "-DGGML_BLAS=OFF",
        "-DGGML_BACKEND_DL=OFF", "-DFETCHCONTENT_FULLY_DISCONNECTED=ON",
    ]
    if platform == "macos-arm64":
        flags.append("-DGGML_CPU_ARM_ARCH=armv8-a")
    else:
        flags.extend(f"-DGGML_{feature}=OFF" for feature in (
            "SSE42", "AVX", "AVX_VNNI", "AVX2", "FMA", "F16C", "BMI2", "AVX512", "AVX512_VBMI",
            "AVX512_VNNI", "AVX512_BF16", "AMX_TILE", "AMX_INT8", "AMX_BF16",
        ))
    library_dir = work / "engine-libraries"
    engine = work / "engine"
    run("cmake", "-S", source, "-B", engine, *flags,
        f"-DCMAKE_LIBRARY_OUTPUT_DIRECTORY={library_dir}", f"-DCMAKE_INSTALL_RPATH={origin}",
        "-DCMAKE_BUILD_WITH_INSTALL_RPATH=ON", "-DBUILD_SHARED_LIBS=ON",
        "-DCRISPASR_BUILD_TESTS=OFF", "-DCRISPASR_BUILD_SERVER=OFF",
        "-DCRISPASR_OPUS=OFF", "-DCRISPASR_AMR=OFF", "-DCRISPASR_MEL_BLAS=OFF",
        "-DCRISPASR_NO_C2PA_NATIVE=ON", env=env)
    run("cmake", "--build", engine, "--target", "crispasr-cli", "crispasr-lib", "--parallel", jobs, env=env)
    directory = payload / "crispasr"
    copy(engine / "bin/crispasr", directory / "crispasr")
    stage_libraries(library_dir, directory, package.ENGINE_LIBRARIES, platform)
    speaker = work / "speaker"
    run("cmake", "-S", ROOT / "native/speaker-stream", "-B", speaker, *flags,
        f"-DCRISPASR_SOURCE={source}", env=env)
    run("cmake", "--build", speaker, "--target", "utterlane-speaker-stream", "--parallel", jobs, env=env)
    copy(speaker / "utterlane-speaker-stream", directory / "utterlane-speaker-stream")
    copy(source / "LICENSE", payload / "licenses/CrispASR-LICENSE.txt")
    copy(source / "THIRD_PARTY_NOTICES.txt", payload / "licenses/CrispASR-THIRD-PARTY-NOTICES.txt")
    # Engine-only archives carry the notices inside the engine tree beside the binaries.
    copy(source / "LICENSE", directory / "LICENSE.txt")
    copy(source / "THIRD_PARTY_NOTICES.txt", directory / "THIRD_PARTY_NOTICES.txt")
    engine_version = release_update_metadata.parse_engine_version_output(
        run(directory / "crispasr", "--version", capture=True, env=env)
    )
    return source, engine_version


def build_rust_and_hud(payload, work, env, platform, jobs):
    target = work / "cargo-target"
    env = {**env, "CARGO_TARGET_DIR": str(target)}
    manifest = ROOT / "crates/iced-app/Cargo.toml"
    worker = ROOT / "crates/local-asr/Cargo.toml"
    vendor = work / "vendor"
    sync = ["--sync", worker, "--sync", UPDATER_MANIFEST]
    if package.linux(platform):
        sync.extend(("--sync", SWAY_LOCK.with_name("Cargo.toml")))
    generated = run("cargo", "vendor", "--locked", "--versioned-dirs",
                    "--manifest-path", manifest, *sync, vendor, capture=True, env=env)
    config = work / "cargo-vendor.toml"
    config.write_text(generated, encoding="utf-8")
    vendor_config = tomllib.loads(generated)
    vendor_source = vendor_config["source"]["vendored-sources"]
    if Path(vendor_source["directory"]).resolve() != vendor or not vendor.is_dir():
        raise ValueError("Cargo did not produce the expected exact vendored source tree")

    license_index = []
    for crate in sorted(vendor.iterdir()):
        with (crate / "Cargo.toml").open("rb") as stream:
            metadata = tomllib.load(stream)["package"]
        license_file = metadata.get("license-file")
        if not metadata.get("license") and not license_file:
            raise ValueError(f"{crate.name}: vendored package has no license record")
        if license_file and (not (crate / license_file).resolve().is_relative_to(crate)
                             or not (crate / license_file).is_file()):
            raise ValueError(f"{crate.name}: declared vendored license file is missing")
        license_index.append({
            "directory": crate.name, "name": metadata["name"], "version": metadata["version"],
            "license": metadata.get("license"), "license_file": license_file,
            "notices": sorted(p.name for p in crate.iterdir() if p.is_file()
                              and p.name.upper().startswith(("LICENSE", "COPYING", "NOTICE"))),
        })
    index = work / "cargo-license-index.json"
    index.write_text(json.dumps(license_index, indent=2) + "\n", encoding="utf-8")
    portable = work / "cargo-source-config.toml"
    portable.write_text(re.sub(r'^directory = .+$', 'directory = "vendor"', generated, flags=re.MULTILINE),
                        encoding="utf-8")
    cargo_sources = work / "cargo-vendor.tar.gz"
    with tarfile.open(cargo_sources, "x:gz", compresslevel=1) as archive:
        archive.add(vendor, arcname="vendor")
        archive.add(portable, arcname=".cargo/config.toml")
        archive.add(index, arcname=index.name)

    for manifest, binary in (
        (manifest, "utterlane"),
        (worker, "utterlane-speech-worker"),
        (UPDATER_MANIFEST, UPDATER_BINARY),
    ):
        feature = ["--features", "wlroots-hud"] if package.linux(platform) and binary == "utterlane" else []
        run("cargo", "--config", config, "build", "--release", "--locked", "--offline", "--manifest-path", manifest,
            "--bin", binary, *feature, env=env)
    copy(target / "release/utterlane", payload / "utterlane")
    copy(target / "release/utterlane-speech-worker", payload / "crispasr/utterlane-speech-worker")
    copy(target / "release" / UPDATER_BINARY, payload / UPDATER_BINARY)
    if not package.linux(platform):
        return cargo_sources

    sway = payload / "native/wayland-hud"
    run("cargo", "--config", config, "build", "--release", "--locked", "--offline",
        "--manifest-path", SWAY_LOCK.with_name("Cargo.toml"),
        "--features", "wlroots-hud", env=env)
    copy(target / "release/utterlane-wlroots-hud", sway / "utterlane-wlroots-hud")
    for name in ("manifest.json", "stage.py"):
        copy(SWAY_LOCK.parent / name, sway / name)

    gnome = payload / "hud/gnome/utterlane-hud@utterlane.github.io.zip"
    gnome.parent.mkdir(parents=True)
    run(sys.executable, "-B", ROOT / "native/gnome-hud/package_extension.py", gnome,
        "--publisher-sha256", sha256_file(payload / "utterlane"), env=env)
    kde = work / "kde"
    kde_source = ROOT / "native/kde-hud"
    run("cmake", "-S", kde_source, "-B", kde, "-DCMAKE_BUILD_TYPE=Release", env=env)
    run("cmake", "--build", kde, "--target", "utterlane-kde-hud", "--parallel", jobs, env=env)
    kde_payload = payload / "hud/kde"
    copy(kde / "utterlane-kde-hud", kde_payload / "utterlane-kde-hud")
    for name in ("manifest.json", "lifecycle.py", "Surface.qml", "HudView.qml", "view-state.js"):
        copy(kde_source / name, kde_payload / name)
    copy(ROOT / "crates/LICENSE-APACHE", kde_payload / "LICENSE-APACHE")
    return cargo_sources


def record_sources(output, payload, work, crispasr, ffmpeg, amr_archive, cargo_sources, identity, platform, env):
    version, commit = identity
    source_dir = work / "source-bundles"
    source_dir.mkdir()
    inputs = {}
    for name, location, url in (
        ("desktop", ROOT, PUBLIC_DESKTOP),
        ("crispasr", crispasr, package.CRISPASR_REPOSITORY),
        ("ggml", crispasr / "ggml", package.GGML_REPOSITORY),
        ("c2pa_audio", crispasr / "third_party/c2pa-audio", package.C2PA_REPOSITORY),
        ("ffmpeg", ffmpeg, "https://github.com/FFmpeg/FFmpeg.git"),
    ):
        revision = git(location, "rev-parse", "HEAD")
        archive = source_dir / f"{name}-{revision}.tar.gz"
        run("git", "-C", location, "archive", "--format=tar.gz", f"--prefix={name}/",
            f"--output={archive}", revision)
        inputs[name] = {
            "revision": revision, "tree": git(location, "rev-parse", "HEAD^{tree}"), "source": url,
            "archive": archive.name, "bytes": archive.stat().st_size, "sha256": sha256_file(archive),
        }
    copy(amr_archive, source_dir / amr_archive.name)
    with package.CODEC_PIN.open("rb") as stream:
        amr = tomllib.load(stream)["opencore_amr"]
    inputs["opencore_amr"] = {**amr, "archive": amr_archive.name}
    inputs["rust_dependencies"] = {
        "archive": cargo_sources.name, "bytes": cargo_sources.stat().st_size,
        "sha256": sha256_file(cargo_sources),
    }
    toolchain = {"rustc": run("rustc", "--version", capture=True, env=env),
                 "cc": run("cc", "--version", capture=True, env=env).splitlines()[0],
                 "cmake": run("cmake", "--version", capture=True, env=env).splitlines()[0]}
    if package.linux(platform):
        toolchain["system_packages"] = run("dpkg-query", "-W", "-f=${binary:Package} ${Version}\\n",
                                            *LINUX_DEPS, capture=True, env=env).splitlines()
    else:
        toolchain["xcode"] = run("xcodebuild", "-version", capture=True, env=env)
        toolchain["deployment_target"] = env["MACOSX_DEPLOYMENT_TARGET"]
    record = {
        "schema": 1, "version": version, "source_commit": commit, "platform": platform,
        "runner": env.get("ImageOS", host.system()), "runner_image": env.get("ImageVersion", "local"),
        "host_os": host.platform(), "toolchain": toolchain, "inputs": inputs,
    }
    (source_dir / "sources.json").write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
    copy(source_dir / "sources.json", payload / package.NATIVE_RECORD)
    filename = f"{package.PREFIX}-{version}-{platform}-sources.tar.gz"
    with tarfile.open(output / filename, "x:gz", compresslevel=1) as archive:
        for path in sorted(source_dir.iterdir()):
            archive.add(path, arcname=path.name, recursive=False)
        archive.add(cargo_sources, arcname=cargo_sources.name, recursive=False)


def build(args, pin):
    admit(pin, args.platform)
    env = native_environment(args.platform)
    if git(ROOT, "status", "--porcelain", "--untracked-files=normal"):
        raise ValueError("native package builds require a clean source checkout")
    version = package.release_version(ROOT / "crates/desktop/Cargo.toml")
    commit = git(ROOT, "rev-parse", "HEAD")
    tag = env.get("GITHUB_REF_NAME") if env.get("GITHUB_REF_TYPE") == "tag" else None
    package.check_identity(args.platform, version, commit, tag)
    if env.get("GITHUB_SHA", commit) != commit:
        raise ValueError("source checkout differs from the runner event")
    metadata_path = Path(getattr(args, "update_metadata", None) or release_update_metadata.DEFAULT_METADATA)
    metadata = release_update_metadata.load_release_metadata(metadata_path)
    release_update_metadata.validate_release_compatibility(metadata, version)
    work = args.scratch.resolve()
    if work.is_relative_to(ROOT):
        raise ValueError("native release scratch must be outside the source checkout")
    work.mkdir()
    args.output.mkdir()
    payload = work / "payload"
    payload.mkdir()
    jobs = min(8, os.cpu_count() or 1)

    cargo_sources = build_rust_and_hud(payload, work, env, args.platform, jobs)
    crispasr, engine_version = build_engine(work, payload, args.platform, env, jobs)
    ffmpeg, amr_archive = build_codec(pin, args.platform, work, payload, env, jobs)
    identity = release_update_metadata.build_engine_identity(
        payload, args.platform, engine_version,
        package.CRISPASR_REVISION, package.GGML_REVISION, metadata,
    )
    release_update_metadata.write_engine_identity(payload, identity)
    release_update_metadata.verify_engine_identity(payload, identity)
    record_sources(args.output, payload, work, crispasr, ffmpeg, amr_archive, cargo_sources,
                   (version, commit), args.platform, env)
    runtime_archive = package.assemble(argparse.Namespace(
        platform=args.platform, payload=payload, output=args.output,
        cargo_manifest=ROOT / "crates/desktop/Cargo.toml", source_commit=commit, tag=tag,
        update_metadata=metadata_path,
    ))
    engine_archive = args.output / release_update_metadata.engine_archive_name(
        identity["engine_id"], args.platform
    )
    if not engine_archive.is_file():
        raise ValueError(f"engine archive was not written: {engine_archive}")
    print(runtime_archive)
    print(engine_archive)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("plan", "admit", "build"))
    parser.add_argument("--platform", required=True, choices=package.PLATFORMS)
    parser.add_argument("--scratch", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--update-metadata", type=Path, default=release_update_metadata.DEFAULT_METADATA)
    args = parser.parse_args()
    with package.CODEC_PIN.open("rb") as stream:
        pin = tomllib.load(stream)
    try:
        if args.command == "plan":
            print(json.dumps({
                "platform": args.platform,
                "codec": pin,
                "linux_build_dependencies": LINUX_DEPS,
                "update_metadata": str(args.update_metadata),
            }, indent=2))
        elif args.command == "admit":
            admit(pin, args.platform)
        else:
            if args.scratch is None or args.output is None:
                parser.error("build requires --scratch and --output in fresh runner-owned directories")
            build(args, pin)
    except (OSError, ValueError, subprocess.SubprocessError, package.PackagerError) as error:
        parser.exit(1, f"Unix release build refused: {error}\n")


if __name__ == "__main__":
    main()
