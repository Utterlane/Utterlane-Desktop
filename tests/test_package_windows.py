# SPDX-License-Identifier: Apache-2.0
"""Fixture tests for scripts/package_windows.py.

No real application binary, model weight, FFmpeg SDK or network access is used. Each test builds its own small artifact tree, then drives the script exactly as a release operator would.
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile

from scripts import package_unix as UNIX_PIN
from scripts import package_windows as PACKAGER
from scripts import release_update_metadata as METADATA
from scripts import windows_codec_release as CODEC


REPOSITORY = Path(__file__).resolve().parents[1]
SCRIPT = REPOSITORY / "scripts" / "package_windows.py"
COMMIT = "0123456789abcdef0123456789abcdef01234567"
SOURCE_URL = "https://example.invalid/utterlane-desktop"
VERSION = "1.2.3"
FOLDER = f"Utterlane-Desktop-{VERSION}-windows-x64"
ENGINE_VERSION = "CrispASR 1.2.3"
CRISPASR_REVISION = UNIX_PIN.CRISPASR_REVISION
GGML_REVISION = UNIX_PIN.GGML_REVISION
ENGINE_ID = METADATA.engine_id(CRISPASR_REVISION, GGML_REVISION)


REQUIRED = {
    "utterlane.exe": None,
    "utterlane-updater.exe": None,
    "utterlane-audio-codec.exe": None,
    **{name: None for name in PACKAGER.FFMPEG_RUNTIME_DLLS},
    **{name: None for name, _role in PACKAGER.FFMPEG_NOTICE_FILES},
    **{f"crispasr/{name}": None for name in PACKAGER.CRISPASR_REQUIRED},
    **{
        f"crispasr/{tier}/{name}": None
        for tier in PACKAGER.CRISPASR_TIERS
        for name in PACKAGER.CRISPASR_ENGINE_FILES
    },
}


def fill(path: Path, marker: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(f"{marker} fixture\n".encode("utf-8") * 8)


class Artifacts:
    """Paths to one complete synthetic input set."""

    def __init__(self, root: Path):
        self.root = root
        self.exe = root / PACKAGER.APP_EXE_NAME
        self.updater = root / PACKAGER.UPDATER_EXE_NAME
        self.codec = root / PACKAGER.CODEC_EXE_NAME
        self.crispasr = root / "crispasr"
        fill(self.exe, "application")
        fill(self.updater, "updater helper")
        fill(self.codec, "codec")
        for name in PACKAGER.FFMPEG_RUNTIME_DLLS:
            fill(root / name, name)
        for name, _role in PACKAGER.FFMPEG_NOTICE_FILES:
            fill(root / name, name)
        # A separate, checkout-local pin exercises release verification without weakening the production CLI.
        self.codec_pin = json.loads(CODEC.PIN.read_bytes())
        for name, record in self.codec_pin["payload"].items():
            path = root / name
            record.update(bytes=path.stat().st_size, sha256=digest(path))
        notice = root / CODEC.OPENCORE_NOTICE
        self.codec_pin["opencore_notice"].update(bytes=notice.stat().st_size, sha256=digest(notice))
        for name, data in CODEC.source_notices(self.codec_pin).items():
            (root / name).write_bytes(data)
        for name in PACKAGER.CRISPASR_REQUIRED:
            fill(self.crispasr / name, name)
        # A tier must be a different build in every directory, as the packager
        # now refuses a package whose tiers share one ggml-cpu.dll.
        for tier in PACKAGER.CRISPASR_TIERS:
            for name in PACKAGER.CRISPASR_ENGINE_FILES:
                fill(self.crispasr / tier / name, f"{tier}-{name}")

    def by_relative_path(self, relative: str) -> Path:
        if relative == "utterlane.exe":
            return self.exe
        if relative == "utterlane-updater.exe":
            return self.updater
        if relative == "utterlane-audio-codec.exe":
            return self.codec
        if relative.startswith("crispasr/"):
            return self.crispasr / relative.split("/", 1)[1]
        return self.root / relative

    def package_arguments(self, output: Path) -> list[str]:
        return [
            "--exe", str(self.exe),
            "--updater", str(self.updater),
            "--codec", str(self.codec),
            "--crispasr-dir", str(self.crispasr),
            "--version", VERSION,
            "--engine-version", ENGINE_VERSION,
            "--crispasr-revision", CRISPASR_REVISION,
            "--ggml-revision", GGML_REVISION,
            "--out", str(output),
            "--source-commit", COMMIT,
            "--source-url", SOURCE_URL,
        ]


def run(*arguments: str, program: Path = SCRIPT) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-B", str(program), *arguments],
        cwd=REPOSITORY,
        capture_output=True,
        text=True,
    )


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class PackageTests(unittest.TestCase):
    """Drive the real packaging script against synthetic release inputs."""

    def setUp(self) -> None:
        workspace = tempfile.TemporaryDirectory(prefix="utterlane-package-fixture-")
        self.addCleanup(workspace.cleanup)
        self.tmp_path = Path(workspace.name).resolve()
        self.artifacts = Artifacts(self.tmp_path / "artifacts")
        checkout = self.tmp_path / "fixture-checkout"
        self.fixture_checkout = checkout
        self.fixture_script = checkout / "scripts" / SCRIPT.name
        self.fixture_script.parent.mkdir(parents=True)
        shutil.copy2(SCRIPT, self.fixture_script)
        shutil.copy2(Path(CODEC.__file__), self.fixture_script.parent)
        shutil.copy2(Path(METADATA.__file__), self.fixture_script.parent)
        shutil.copy2(REPOSITORY / "scripts" / "package_unix.py", self.fixture_script.parent)
        license_file = checkout / PACKAGER.GPL_LICENSE_SOURCE.relative_to(REPOSITORY)
        license_file.parent.mkdir()
        shutil.copy2(PACKAGER.GPL_LICENSE_SOURCE, license_file)
        metadata_file = checkout / "native" / "release-update.json"
        metadata_file.parent.mkdir(parents=True)
        shutil.copy2(REPOSITORY / "native" / "release-update.json", metadata_file)
        pin = checkout / CODEC.PIN.relative_to(REPOSITORY)
        pin.parent.mkdir(parents=True)
        pin.write_text(json.dumps(self.artifacts.codec_pin), encoding="utf-8")

    def run_package(self, *arguments: str) -> subprocess.CompletedProcess[str]:
        return run(*arguments, program=self.fixture_script)

    def test_complete_tree_packages_and_verifies(self) -> None:
        output = self.tmp_path / "release"
        result = self.run_package(*self.artifacts.package_arguments(output), "--zip")
        self.assertEqual(result.returncode, 0, result.stderr)

        package = output / FOLDER
        self.assertTrue(package.is_dir())
        manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["version"], VERSION)
        self.assertEqual(manifest["source_commit"], COMMIT)
        self.assertEqual(manifest["source_url"], SOURCE_URL)
        self.assertEqual(manifest["package"], FOLDER)

        expected = set(REQUIRED) | {"LICENSE", "NOTICE", "README.txt", "engine.json"}
        self.assertEqual({entry["path"] for entry in manifest["files"]}, expected)
        for entry in manifest["files"]:
            path = package / entry["path"]
            self.assertTrue(path.is_file())
            self.assertEqual(entry["bytes"], path.stat().st_size)
            self.assertEqual(entry["sha256"], digest(path))

        identity = json.loads((package / "engine.json").read_text(encoding="utf-8"))
        self.assertEqual(identity["engine_id"], ENGINE_ID)
        self.assertEqual(identity["version"], ENGINE_VERSION)
        self.assertEqual(identity["platform"], "windows-x64")
        self.assertEqual(identity["min_app_version"], "0.51.0")
        self.assertEqual(identity["crispasr_revision"], CRISPASR_REVISION)
        self.assertEqual(identity["ggml_revision"], GGML_REVISION)
        self.assertEqual(
            identity["files"],
            METADATA.build_engine_identity(
                package, "windows-x64", ENGINE_VERSION, CRISPASR_REVISION,
                GGML_REVISION, METADATA.load_release_metadata(REPOSITORY / "native" / "release-update.json"),
            )["files"],
        )
        METADATA.verify_engine_identity(package, identity)
        expected_engine_archive = output / f"Utterlane-CrispASR-{ENGINE_ID}-windows-x64.zip"
        self.assertTrue(expected_engine_archive.is_file())
        archive_identity, archive_bytes, archive_sha = METADATA.read_engine_archive_identity(expected_engine_archive)
        self.assertEqual(archive_identity, identity)
        self.assertEqual(archive_bytes, expected_engine_archive.stat().st_size)
        self.assertEqual(archive_sha, digest(expected_engine_archive))
        self.assertIn(f"Engine archive SHA-256: {archive_sha}", result.stdout)
        with zipfile.ZipFile(expected_engine_archive) as archive:
            names = archive.namelist()
            self.assertFalse([name for name in names if name.lower().endswith(".gguf")])
            self.assertIn(f"Utterlane-CrispASR-{ENGINE_ID}-windows-x64/engine.json", names)

        self.assertEqual(
            (package / "LICENSE").read_bytes(),
            (REPOSITORY / "licenses" / "GPL-3.0-only.txt").read_bytes(),
        )
        for name, _role in PACKAGER.FFMPEG_NOTICE_FILES:
            self.assertEqual((package / name).read_bytes(), (self.artifacts.root / name).read_bytes())
        self.assertIn("GPL-3.0-only", (package / "NOTICE").read_text(encoding="utf-8"))
        self.assertIn("LGPL v3", (package / "NOTICE").read_text(encoding="utf-8"))
        self.assertIn(f"{SOURCE_URL}/tree/{COMMIT}", (package / "README.txt").read_text(encoding="utf-8"))

        archive = output / f"{FOLDER}.zip"
        self.assertTrue(archive.is_file())
        printed = [line.split("ZIP SHA-256:", 1)[1].strip() for line in result.stdout.splitlines() if "ZIP SHA-256:" in line]
        self.assertEqual(printed, [digest(archive)])

        verified = self.run_package("--verify-only", str(package))
        self.assertEqual(verified.returncode, 0, verified.stderr)
        self.assertIn("Verified", verified.stdout)

    def test_unqualified_codec_cannot_publish_folder_or_zip(self) -> None:
        output = self.tmp_path / "release"
        result = run(*self.artifacts.package_arguments(output), "--zip")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("codec pin", result.stderr)
        self.assertFalse(output.exists())

    def test_changed_opencore_attribution_cannot_publish(self) -> None:
        notice = self.artifacts.root / CODEC.OPENCORE_NOTICE
        notice.write_bytes(b"x" * notice.stat().st_size)
        output = self.tmp_path / "release"
        result = self.run_package(*self.artifacts.package_arguments(output), "--zip")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"{CODEC.OPENCORE_NOTICE}: SHA-256 mismatch", result.stderr)
        self.assertFalse(output.exists())

    def test_each_missing_required_file_refuses_without_package(self) -> None:
        for index, relative in enumerate(sorted(REQUIRED)):
            with self.subTest(relative=relative):
                case = self.tmp_path / f"required-{index}"
                artifacts = Artifacts(case / "artifacts")
                artifacts.by_relative_path(relative).unlink()
                output = case / "release"

                result = self.run_package(*artifacts.package_arguments(output))

                self.assertEqual(result.returncode, 1)
                self.assertIn(relative, result.stderr)
                self.assertIn("Preflight failed; no package was written.", result.stderr)
                self.assertFalse((output / FOLDER).exists())
                self.assertFalse(output.exists())

    def test_missing_repository_gpl_license_refuses(self) -> None:
        copied = self.tmp_path / "isolated-repository" / "scripts" / SCRIPT.name
        copied.parent.mkdir(parents=True)
        shutil.copy2(SCRIPT, copied)
        shutil.copy2(Path(CODEC.__file__), copied.parent)
        shutil.copy2(Path(METADATA.__file__), copied.parent)
        shutil.copy2(REPOSITORY / "scripts" / "package_unix.py", copied.parent)
        metadata = self.tmp_path / "isolated-repository" / "native" / "release-update.json"
        metadata.parent.mkdir(parents=True)
        shutil.copy2(REPOSITORY / "native" / "release-update.json", metadata)
        output = self.tmp_path / "release"
        result = run(*self.artifacts.package_arguments(output), program=copied)
        self.assertEqual(result.returncode, 1)
        self.assertIn("LICENSE: missing", result.stderr)
        self.assertIn("Preflight failed; no package was written.", result.stderr)
        self.assertFalse(output.exists())

    def test_tiers_are_packaged_as_distinct_builds(self) -> None:
        output = self.tmp_path / "release"
        result = self.run_package(*self.artifacts.package_arguments(output))
        self.assertEqual(result.returncode, 0, result.stderr)
        package = output / FOLDER

        baseline = (package / "crispasr" / "ggml-cpu.dll").read_bytes()
        tiers = {
            tier: (package / "crispasr" / tier / "ggml-cpu.dll").read_bytes()
            for tier in PACKAGER.CRISPASR_TIERS
        }
        self.assertEqual(len({baseline, *tiers.values()}), 3, "each tier must be its own build")
        for tier in PACKAGER.CRISPASR_TIERS:
            self.assertTrue((package / "crispasr" / tier / "utterlane-speech-worker.exe").is_file())
            self.assertTrue((package / "crispasr" / tier / "utterlane-speaker-stream.exe").is_file())
        notice = (package / "NOTICE").read_text(encoding="utf-8")
        self.assertIn("crispasr/avx2/", notice)
        self.assertIn("crispasr/avx512/", notice)

    def test_packaged_tiers_do_not_require_openmp_runtime(self) -> None:
        """Every tier is built without OpenMP; a stale vcomp140.dll is never required or shipped."""
        self.assertNotIn("vcomp140.dll", PACKAGER.CRISPASR_ENGINE_FILES)
        self.assertNotIn("vcomp140.dll", PACKAGER.CRISPASR_REQUIRED)
        directories = [self.artifacts.crispasr, *(self.artifacts.crispasr / tier for tier in PACKAGER.CRISPASR_TIERS)]
        for directory in directories:
            fill(directory / "vcomp140.dll", "stale openmp runtime")
        output = self.tmp_path / "release"
        result = self.run_package(*self.artifacts.package_arguments(output))
        self.assertEqual(result.returncode, 0, result.stderr)
        package = output / FOLDER
        manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
        names = {entry["path"] for entry in manifest["files"]}
        names |= {path.relative_to(package).as_posix() for path in package.rglob("*") if path.is_file()}
        self.assertEqual([name for name in names if name.lower().endswith("vcomp140.dll")], [])

    def test_identical_tier_modules_are_refused(self) -> None:
        """A staging loop that reuses one engine must not produce a package."""
        for name in PACKAGER.CRISPASR_ENGINE_FILES:
            shutil.copy2(
                self.artifacts.crispasr / name,
                self.artifacts.crispasr / PACKAGER.CRISPASR_TIERS[-1] / name,
            )
        output = self.tmp_path / "release"

        result = self.run_package(*self.artifacts.package_arguments(output))

        self.assertEqual(result.returncode, 1)
        self.assertIn("three different ggml-cpu.dll builds", result.stderr)
        self.assertIn("Preflight failed; no package was written.", result.stderr)
        self.assertFalse(output.exists())

    def test_verify_only_reports_hash_mismatch(self) -> None:
        output = self.tmp_path / "release"
        self.assertEqual(self.run_package(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER

        target = package / "crispasr" / "ggml.dll"
        changed = bytearray(target.read_bytes())
        changed[0] ^= 0xFF
        target.write_bytes(changed)

        result = self.run_package("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("crispasr/ggml.dll", result.stderr)
        self.assertIn("SHA-256 mismatch", result.stderr)

    def test_verify_only_reports_size_mismatch(self) -> None:
        output = self.tmp_path / "release"
        self.assertEqual(self.run_package(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER

        (package / "utterlane.exe").write_bytes(b"MZ")

        result = self.run_package("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("utterlane.exe: size mismatch", result.stderr)

    def test_verify_only_rejects_unlisted_file(self) -> None:
        output = self.tmp_path / "release"
        self.assertEqual(self.run_package(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER

        (package / "stray-debug.dll").write_bytes(b"not part of the release")

        result = self.run_package("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("stray-debug.dll: unexpected file", result.stderr)

    def test_existing_package_is_never_overwritten(self) -> None:
        output = self.tmp_path / "release"
        arguments = self.artifacts.package_arguments(output)
        self.assertEqual(self.run_package(*arguments).returncode, 0)

        result = self.run_package(*arguments)

        self.assertEqual(result.returncode, 1)
        self.assertIn("already exists", result.stderr)

    def test_package_contains_no_model_weights(self) -> None:
        """A release folder and ZIP must never carry speech or speaker weights."""
        output = self.tmp_path / "release"
        result = self.run_package(*self.artifacts.package_arguments(output), "--zip")
        self.assertEqual(result.returncode, 0, result.stderr)

        package = output / FOLDER
        manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
        packaged = {entry["path"] for entry in manifest["files"]}
        present = {
            path.relative_to(package).as_posix()
            for path in package.rglob("*")
            if path.is_file()
        }
        with zipfile.ZipFile(output / f"{FOLDER}.zip") as archive:
            archived = set(archive.namelist())

        for names in (packaged, present, archived):
            weights = sorted(name for name in names if name.lower().endswith(".gguf"))
            self.assertEqual(weights, [], f"model weights in package: {weights}")

        notice = (package / "NOTICE").read_text(encoding="utf-8")
        self.assertIn("No speech or speaker model is included", notice)
        readme = (package / "README.txt").read_text(encoding="utf-8")
        self.assertIn("No model weights are included", readme)

    def test_packager_no_longer_accepts_model_arguments(self) -> None:
        """The bundled mode is gone: the CLI refuses the old arguments outright."""
        output = self.tmp_path / "release"
        weight = self.tmp_path / "x.gguf"
        weight.write_bytes(b"weights")

        for arguments in (
            ("--speech-model", str(weight)),
            ("--speaker-model", str(weight)),
            ("--model-pin", str(weight)),
        ):
            with self.subTest(argument=arguments[0]):
                result = self.run_package(*self.artifacts.package_arguments(output), *arguments)
                self.assertEqual(result.returncode, 2)
                self.assertIn(arguments[0], result.stderr)
                self.assertFalse(output.exists())

    def test_preflight_refuses_a_weight_destination(self) -> None:
        """Defence in depth: a source mapped to a .gguf destination can never ship."""
        source = self.tmp_path / "speech-model.bin"
        source.write_bytes(b"weights")
        spec = PACKAGER.resolve_spec(PACKAGER.parser().parse_args(
            self.artifacts.package_arguments(self.tmp_path / "release")
        ))
        sources = PACKAGER.required_sources(spec) + [PACKAGER.SourceFile(source, "models/x.gguf", "model")]

        with self.assertRaises(PACKAGER.PreflightError) as raised:
            PACKAGER.preflight(spec, sources)
        self.assertIn("model weights are never packaged", "\n".join(raised.exception.problems))
        self.assertTrue(PACKAGER.is_model_weight("models/X.GGUF"))
        self.assertFalse(PACKAGER.is_model_weight("models/README.txt"))

    def test_verify_only_refuses_a_planted_weight(self) -> None:
        """A weight listed in the manifest with a matching hash is still refused."""
        output = self.tmp_path / "release"
        self.assertEqual(self.run_package(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER
        planted = package / "models" / "sneaky.gguf"
        planted.parent.mkdir(parents=True)
        planted.write_bytes(b"planted model weights")

        manifest_path = package / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest["files"].append({
            "path": "models/sneaky.gguf",
            "bytes": planted.stat().st_size,
            "sha256": digest(planted),
        })
        manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")

        result = self.run_package("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("models/sneaky.gguf: model weights are never packaged", result.stderr)

    def test_missing_updater_or_metadata_refuses_without_output(self) -> None:
        output = self.tmp_path / "release"
        updater = self.artifacts.updater
        updater.unlink()
        result = self.run_package(*self.artifacts.package_arguments(output))
        self.assertEqual(result.returncode, 1)
        self.assertIn("utterlane-updater.exe", result.stderr)
        self.assertFalse(output.exists())
        self.artifacts = Artifacts(self.tmp_path / "artifacts-2")
        metadata = self.fixture_checkout / "native" / "release-update.json"
        metadata.unlink()
        result = self.run_package(*self.artifacts.package_arguments(self.tmp_path / "release-2"))
        self.assertEqual(result.returncode, 1)
        self.assertIn("release metadata", result.stderr)
        self.assertFalse((self.tmp_path / "release-2").exists())

    def test_bad_metadata_version_pins_weights_and_existing_archive_refuse(self) -> None:
        metadata = self.fixture_checkout / "native" / "release-update.json"
        original_metadata = metadata.read_text(encoding="utf-8")
        newer_floor = json.loads(original_metadata)
        newer_floor["engine_min_app_version"] = "2.0.0"
        refusal_cases = []
        metadata.write_text(json.dumps(newer_floor), encoding="utf-8")
        result = self.run_package(*self.artifacts.package_arguments(self.tmp_path / "release-newer-floor"))
        metadata.write_text(original_metadata, encoding="utf-8")
        self.assertEqual(result.returncode, 1)
        self.assertIn("Preflight failed; no package was written.", result.stderr)
        self.assertFalse((self.tmp_path / "release-newer-floor").exists())
        version_args = self.artifacts.package_arguments(self.tmp_path / "release-version")
        version_args[version_args.index("--engine-version") + 1] = "CrispASR\n1.2.3"
        refusal_cases.append(("control version", version_args))
        pin_args = self.artifacts.package_arguments(self.tmp_path / "release-pin-format")
        pin_args[pin_args.index("--ggml-revision") + 1] = "not-a-pin"
        refusal_cases.append(("bad pin format", pin_args))
        wrong_pin_args = self.artifacts.package_arguments(self.tmp_path / "release-wrong-pin")
        wrong_pin_args[wrong_pin_args.index("--ggml-revision") + 1] = "0" * 40
        refusal_cases.append(("wrong pin", wrong_pin_args))
        for name, arguments in refusal_cases:
            with self.subTest(name=name):
                result = self.run_package(*arguments)
                self.assertEqual(result.returncode, 1)
                self.assertIn("Preflight failed; no package was written.", result.stderr)
                self.assertFalse(Path(arguments[arguments.index("--out") + 1]).exists())

        weight_dir = self.tmp_path / "artifacts-weight"
        weight_artifacts = Artifacts(weight_dir)
        (weight_artifacts.crispasr / "speech.gguf").write_bytes(b"weights")
        output = self.tmp_path / "release-weight"
        result = self.run_package(*weight_artifacts.package_arguments(output))
        self.assertEqual(result.returncode, 1)
        self.assertIn("model weights", result.stderr)
        self.assertFalse(output.exists())

        output = self.tmp_path / "release-existing-engine-archive"
        output.mkdir()
        (output / f"Utterlane-CrispASR-{ENGINE_ID}-windows-x64.zip").write_bytes(b"stale")
        result = self.run_package(*self.artifacts.package_arguments(output))
        self.assertEqual(result.returncode, 1)
        self.assertIn("output archive already exists", result.stderr)
        self.assertFalse((output / FOLDER).exists())

    def test_verify_only_refuses_engine_identity_tampering(self) -> None:
        output = self.tmp_path / "release"
        self.assertEqual(self.run_package(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER
        engine_file = package / "crispasr" / "crispasr.exe"
        engine_file.write_bytes(engine_file.read_bytes() + b"tampered")
        manifest_path = package / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        for entry in manifest["files"]:
            if entry["path"] == "crispasr/crispasr.exe":
                entry["bytes"] = engine_file.stat().st_size
                entry["sha256"] = digest(engine_file)
        manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
        result = self.run_package("--verify-only", str(package))
        self.assertEqual(result.returncode, 1)
        self.assertIn("engine", result.stderr.lower())

    def test_missing_new_required_file_error_names_updater(self) -> None:
        output = self.tmp_path / "release-missing-updater"
        self.artifacts.updater.unlink()
        result = self.run_package(*self.artifacts.package_arguments(output))
        self.assertEqual(result.returncode, 1)
        self.assertIn("Preflight failed; no package was written.", result.stderr)
        self.assertIn("utterlane-updater.exe: missing", result.stderr)
        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
