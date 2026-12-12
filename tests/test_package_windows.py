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
import tempfile
import unittest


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
    **{
        f"crispasr/{tier}/{name}": None
        for tier in PACKAGER.CRISPASR_TIERS
        for name in PACKAGER.CRISPASR_ENGINE_FILES
    },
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
        # A tier must be a different build in every directory, as the packager
        # now refuses a package whose tiers share one ggml-cpu.dll.
        for tier in PACKAGER.CRISPASR_TIERS:
            for name in PACKAGER.CRISPASR_ENGINE_FILES:
                fill(self.crispasr / tier / name, f"{tier}-{name}")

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


def run(*arguments: str, program: Path = SCRIPT) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-B", str(program), *arguments],
        cwd=REPOSITORY,
        capture_output=True,
        text=True,
    )


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def model_pin_text(speech: Path, speaker: Path, license_path: Path, card: Path) -> str:
    """A fixture pin with the same schema as the release pin, using fixture bytes."""
    return f"""schema = 1

[[models]]
id = "parakeet-ultra-q8_0"
role = "speech"
name = "Moondream Parakeet Ultra Q8_0"
upstream = "moondream/parakeet-ultra"
filename = "parakeet-ultra-q8_0.gguf"
package_path = "models/parakeet-ultra-q8_0.gguf"
repo_id = "cstr/parakeet-ultra-GGUF"
revision = "252cd632a21e98ba5edbdeb61c7274d01c54cb73"
url = "https://example.invalid/parakeet-ultra-q8_0.gguf"
bytes = {speech.stat().st_size}
sha256 = "{digest(speech)}"
license = "CC-BY-4.0"
license_file = "{license_path.as_posix()}"
license_destination = "licenses/CC-BY-4.0.txt"
card_file = "{card.as_posix()}"
card_destination = "licenses/Parakeet-Ultra-model-card.md"

[[models]]
id = "nemotron-3-diarization-q8_0"
role = "speaker"
name = "NVIDIA Nemotron-3-Diarization Q8_0"
upstream = "nvidia/Nemotron-3-Diarization"
filename = "Nemotron-3-Diarization.q8_0.gguf"
package_path = "models/Nemotron-3-Diarization.q8_0.gguf"
repo_id = "nvidia/Nemotron-3-Diarization"
revision = "52a432672732425e4c19765b9fec9b5810e6f4ba"
url = "https://example.invalid/Nemotron-3-Diarization.q8_0.gguf"
bytes = {speaker.stat().st_size}
sha256 = "{digest(speaker)}"
license = "OpenMDW-1.1"
license_file = "{license_path.as_posix()}"
license_destination = "licenses/OpenMDW-1.1.txt"
card_file = "{card.as_posix()}"
card_destination = "licenses/Nemotron-3-Diarization-model-card.md"
"""


class Models:
    """One synthetic engine-bundled model set and its pin."""

    def __init__(self, root: Path):
        self.root = root
        self.speech = root / "parakeet-ultra-q8_0.gguf"
        self.speaker = root / "Nemotron-3-Diarization.q8_0.gguf"
        self.license = root / "model-license.txt"
        self.card = root / "model-card.md"
        fill(self.speech, "speech-model")
        fill(self.speaker, "speaker-model")
        fill(self.license, "model-license")
        fill(self.card, "model-card")
        self.pin = root / "windows-x64-release-models.toml"
        self.write_pin()

    def write_pin(self) -> None:
        self.pin.write_text(
            model_pin_text(self.speech, self.speaker, self.license, self.card),
            encoding="utf-8",
        )

    def arguments(self) -> list[str]:
        return [
            "--speech-model", str(self.speech),
            "--speaker-model", str(self.speaker),
            "--model-pin", str(self.pin),
        ]


class PackageTests(unittest.TestCase):
    """Drive the real packaging script against synthetic release inputs."""

    def setUp(self) -> None:
        workspace = tempfile.TemporaryDirectory(prefix="utterlane-package-fixture-")
        self.addCleanup(workspace.cleanup)
        self.tmp_path = Path(workspace.name).resolve()
        self.artifacts = Artifacts(self.tmp_path / "artifacts")

    def test_complete_tree_packages_and_verifies(self) -> None:
        output = self.tmp_path / "release"
        result = run(*self.artifacts.package_arguments(output), "--zip")
        self.assertEqual(result.returncode, 0, result.stderr)

        package = output / FOLDER
        self.assertTrue(package.is_dir())
        manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(manifest["version"], VERSION)
        self.assertEqual(manifest["source_commit"], COMMIT)
        self.assertEqual(manifest["source_url"], SOURCE_URL)
        self.assertEqual(manifest["package"], FOLDER)

        expected = set(REQUIRED) | {"NOTICE", "README.txt"} | PACKAGE_NOTICE_SET
        self.assertEqual({entry["path"] for entry in manifest["files"]}, expected)
        for entry in manifest["files"]:
            path = package / entry["path"]
            self.assertTrue(path.is_file())
            self.assertEqual(entry["bytes"], path.stat().st_size)
            self.assertEqual(entry["sha256"], digest(path))

        self.assertEqual(
            (package / "LICENSE").read_bytes(),
            (REPOSITORY / "licenses" / "GPL-3.0-only.txt").read_bytes(),
        )
        self.assertEqual(
            (package / "licenses" / "FFmpeg-LGPL-3.0.txt").read_bytes(),
            (REPOSITORY / "native" / "audio-codec" / "licenses" / "FFmpeg-LGPL-3.0.txt").read_bytes(),
        )
        self.assertTrue((package / "licenses" / "FFmpeg-THIRD-PARTY-NOTICES.txt").is_file())
        source_record = (package / "licenses" / "FFmpeg-SOURCE.txt").read_text(encoding="utf-8")
        self.assertIn("f20d214787c8032f8f5427e88363e4dec0eb9d41307f34c016a1c76ac466a8fe", source_record)
        self.assertIn(
            f"{PACKAGER.CODEC_EXE_NAME}: {self.artifacts.codec.stat().st_size} bytes, SHA-256 {digest(self.artifacts.codec)}",
            source_record,
        )
        self.assertIn("GPL-3.0-only", (package / "NOTICE").read_text(encoding="utf-8"))
        self.assertIn("LGPL v3", (package / "NOTICE").read_text(encoding="utf-8"))
        self.assertIn(f"{SOURCE_URL}/tree/{COMMIT}", (package / "README.txt").read_text(encoding="utf-8"))

        archive = output / f"{FOLDER}.zip"
        self.assertTrue(archive.is_file())
        printed = [line.split("ZIP SHA-256:", 1)[1].strip() for line in result.stdout.splitlines() if "ZIP SHA-256:" in line]
        self.assertEqual(printed, [digest(archive)])

        verified = run("--verify-only", str(package))
        self.assertEqual(verified.returncode, 0, verified.stderr)
        self.assertIn("Verified", verified.stdout)

    def test_each_missing_required_file_refuses_without_package(self) -> None:
        for index, relative in enumerate(sorted(REQUIRED)):
            with self.subTest(relative=relative):
                case = self.tmp_path / f"required-{index}"
                artifacts = Artifacts(case / "artifacts")
                artifacts.by_relative_path(relative).unlink()
                output = case / "release"

                result = run(*artifacts.package_arguments(output))

                self.assertEqual(result.returncode, 1)
                self.assertIn(relative, result.stderr)
                self.assertIn("Preflight failed; no package was written.", result.stderr)
                self.assertFalse((output / FOLDER).exists())
                self.assertFalse(output.exists())

    def test_each_missing_repository_notice_or_source_file_refuses(self) -> None:
        """Every GPL, FFmpeg licence, notice, source-record and inventory file is a required input."""
        for index, relative in enumerate(sorted(relative for relative, _source, _destination in REPOSITORY_FILES)):
            with self.subTest(relative=relative):
                case = self.tmp_path / f"repository-{index}"
                isolated = case / "isolated-repository"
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
                artifacts = Artifacts(case / "artifacts")
                output = case / "release"

                result = run(*artifacts.package_arguments(output), program=copied)

                self.assertEqual(result.returncode, 1)
                self.assertIn(f"{destination}: missing", result.stderr)
                self.assertIn("Preflight failed; no package was written.", result.stderr)
                self.assertFalse(output.exists())

    def test_tiers_are_packaged_as_distinct_builds(self) -> None:
        output = self.tmp_path / "release"
        result = run(*self.artifacts.package_arguments(output))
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

    def test_identical_tier_modules_are_refused(self) -> None:
        """A staging loop that reuses one engine must not produce a package."""
        for name in PACKAGER.CRISPASR_ENGINE_FILES:
            shutil.copy2(
                self.artifacts.crispasr / name,
                self.artifacts.crispasr / PACKAGER.CRISPASR_TIERS[-1] / name,
            )
        output = self.tmp_path / "release"

        result = run(*self.artifacts.package_arguments(output))

        self.assertEqual(result.returncode, 1)
        self.assertIn("three different ggml-cpu.dll builds", result.stderr)
        self.assertIn("Preflight failed; no package was written.", result.stderr)
        self.assertFalse(output.exists())

    def test_verify_only_reports_hash_mismatch(self) -> None:
        output = self.tmp_path / "release"
        self.assertEqual(run(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER

        target = package / "crispasr" / "ggml.dll"
        changed = bytearray(target.read_bytes())
        changed[0] ^= 0xFF
        target.write_bytes(changed)

        result = run("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("crispasr/ggml.dll", result.stderr)
        self.assertIn("SHA-256 mismatch", result.stderr)

    def test_verify_only_reports_size_mismatch(self) -> None:
        output = self.tmp_path / "release"
        self.assertEqual(run(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER

        (package / "utterlane.exe").write_bytes(b"MZ")

        result = run("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("utterlane.exe: size mismatch", result.stderr)

    def test_verify_only_rejects_unlisted_file(self) -> None:
        output = self.tmp_path / "release"
        self.assertEqual(run(*self.artifacts.package_arguments(output)).returncode, 0)
        package = output / FOLDER

        (package / "stray-debug.dll").write_bytes(b"not part of the release")

        result = run("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("stray-debug.dll: unexpected file", result.stderr)

    def test_existing_package_is_never_overwritten(self) -> None:
        output = self.tmp_path / "release"
        arguments = self.artifacts.package_arguments(output)
        self.assertEqual(run(*arguments).returncode, 0)

        result = run(*arguments)

        self.assertEqual(result.returncode, 1)
        self.assertIn("already exists", result.stderr)

    def test_engine_bundled_models_package_and_verify(self) -> None:
        models = Models(self.tmp_path / "models")
        output = self.tmp_path / "release"

        result = run(*self.artifacts.package_arguments(output), *models.arguments(), "--zip")

        self.assertEqual(result.returncode, 0, result.stderr)
        package = output / FOLDER
        manifest = json.loads((package / "manifest.json").read_text(encoding="utf-8"))
        entries = {entry["path"]: entry for entry in manifest["files"]}
        self.assertEqual(entries["models/parakeet-ultra-q8_0.gguf"]["bytes"], models.speech.stat().st_size)
        self.assertEqual(entries["models/parakeet-ultra-q8_0.gguf"]["sha256"], digest(models.speech))
        self.assertEqual(
            entries["models/Nemotron-3-Diarization.q8_0.gguf"]["bytes"],
            models.speaker.stat().st_size,
        )
        self.assertEqual(
            entries["models/Nemotron-3-Diarization.q8_0.gguf"]["sha256"],
            digest(models.speaker),
        )
        self.assertEqual((package / "licenses" / "CC-BY-4.0.txt").read_bytes(), models.license.read_bytes())
        self.assertEqual((package / "licenses" / "OpenMDW-1.1.txt").read_bytes(), models.license.read_bytes())
        self.assertEqual(
            (package / "licenses" / "Parakeet-Ultra-model-card.md").read_bytes(),
            models.card.read_bytes(),
        )
        notice = (package / "NOTICE").read_text(encoding="utf-8")
        self.assertIn("Moondream Parakeet Ultra Q8_0", notice)
        self.assertIn("NVIDIA Nemotron-3-Diarization Q8_0", notice)
        self.assertIn("CC-BY-4.0", notice)
        self.assertIn("OpenMDW-1.1", notice)
        self.assertIn(digest(models.speech), notice)
        self.assertIn(digest(models.speaker), notice)
        readme = (package / "README.txt").read_text(encoding="utf-8")
        self.assertIn("models/", readme)
        self.assertIn("parakeet-ultra-q8_0.gguf", readme)
        self.assertIn("Nemotron-3-Diarization.q8_0.gguf", readme)

        verified = run("--verify-only", str(package))
        self.assertEqual(verified.returncode, 0, verified.stderr)

    def test_model_size_mismatch_refuses_without_package(self) -> None:
        models = Models(self.tmp_path / "models")
        models.speech.write_bytes(models.speech.read_bytes() + b"x")
        output = self.tmp_path / "release"

        result = run(*self.artifacts.package_arguments(output), *models.arguments())

        self.assertEqual(result.returncode, 1)
        self.assertIn("models/parakeet-ultra-q8_0.gguf: size mismatch", result.stderr)
        self.assertIn("Preflight failed; no package was written.", result.stderr)
        self.assertFalse(output.exists())

    def test_model_hash_mismatch_refuses_without_package(self) -> None:
        models = Models(self.tmp_path / "models")
        changed = bytearray(models.speech.read_bytes())
        changed[0] ^= 0xFF
        models.speech.write_bytes(changed)
        output = self.tmp_path / "release"

        result = run(*self.artifacts.package_arguments(output), *models.arguments())

        self.assertEqual(result.returncode, 1)
        self.assertIn("models/parakeet-ultra-q8_0.gguf: SHA-256 mismatch", result.stderr)
        self.assertFalse(output.exists())

    def test_missing_model_license_refuses_without_package(self) -> None:
        models = Models(self.tmp_path / "models")
        models.license.unlink()
        output = self.tmp_path / "release"

        result = run(*self.artifacts.package_arguments(output), *models.arguments())

        self.assertEqual(result.returncode, 1)
        self.assertIn("licenses/CC-BY-4.0.txt: missing", result.stderr)
        self.assertFalse(output.exists())

    def test_verify_only_catches_packaged_model_tamper(self) -> None:
        models = Models(self.tmp_path / "models")
        output = self.tmp_path / "release"
        self.assertEqual(
            run(*self.artifacts.package_arguments(output), *models.arguments()).returncode,
            0,
        )
        package = output / FOLDER
        target = package / "models" / "Nemotron-3-Diarization.q8_0.gguf"
        changed = bytearray(target.read_bytes())
        changed[len(changed) // 2] ^= 0xFF
        target.write_bytes(changed)

        result = run("--verify-only", str(package))

        self.assertEqual(result.returncode, 1)
        self.assertIn("models/Nemotron-3-Diarization.q8_0.gguf: SHA-256 mismatch", result.stderr)


if __name__ == "__main__":
    unittest.main()
