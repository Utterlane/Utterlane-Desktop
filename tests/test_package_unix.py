# SPDX-License-Identifier: Apache-2.0
"""Synthetic archive checks; no fixture stands in for a native executable."""

import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
PACKAGER = ROOT / "scripts" / "package_unix.py"
SOURCE = "1" * 40


class UnixPackageTests(unittest.TestCase):
    def setUp(self):
        retained = os.environ.get("UTTERLANE_FIXTURE_ROOT")
        if retained:
            self.root = Path(tempfile.mkdtemp(dir=retained, prefix="package-unix-"))
        else:
            self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.payload = self.root / "payload"
        self.output = self.root / "out"
        self.output.mkdir()
        self.cargo = self.root / "Cargo.toml"
        self.cargo.write_text('[package]\nname = "utterlane-desktop"\nversion = "7.4.2"\n', encoding="utf-8")
        self.pin = self.root / "models.toml"
        blocks = []
        for role, binary in (("speech", b"speech model"), ("speaker", b"speaker model")):
            license_text = self.root / f"{role}.txt"
            card = self.root / f"{role}.md"
            for path in (license_text, card):
                path.write_text(role, encoding="utf-8")
            self.file(f"models/{role}.gguf", binary)
            blocks.append(f"""
[[models]]
id = "{role}"
role = "{role}"
name = "{role}"
upstream = "fixtures/model"
repo_id = "fixtures/model"
revision = "{'2' * 40}"
filename = "{role}.gguf"
package_path = "models/{role}.gguf"
url = "https://example.invalid/{role}"
bytes = {len(binary)}
sha256 = "{hashlib.sha256(binary).hexdigest()}"
license = "fixture"
license_file = {json.dumps(license_text.as_posix())}
license_destination = "licenses/{role}.txt"
card_file = {json.dumps(card.as_posix())}
card_destination = "licenses/{role}.md"
""")
        self.pin.write_text("\n".join(blocks), encoding="utf-8")

    def file(self, path, data=b"synthetic release input"):
        dest = self.payload / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        return dest

    def stage(self, platform, *, omit=None):
        suffix = ".so" if platform.startswith("linux") else ".dylib"
        paths = [
            "utterlane", "utterlane-audio-codec", "crispasr/crispasr",
            "crispasr/utterlane-speech-worker", "crispasr/utterlane-speaker-stream",
            *(f"crispasr/lib{name}{suffix}" for name in ("crispasr", "ggml", "ggml-base", "ggml-cpu")),
            *(f"lib{name}{suffix}" for name in ("avformat", "avcodec", "avutil", "swresample")),
            "licenses/CrispASR-LICENSE.txt", "licenses/CrispASR-THIRD-PARTY-NOTICES.txt",
            "licenses/FFmpeg-COPYING.LGPLv3", "licenses/FFmpeg-LICENSE.md",
            "licenses/FFmpeg-build.txt", "licenses/FFmpeg-THIRD-PARTY-NOTICES.txt",
            "licenses/OpenCORE-COPYING.txt", "licenses/OpenCORE-NOTICE.txt",
        ]
        if platform.startswith("linux"):
            paths.extend((
                "hud/gnome/utterlane-hud@utterlane.github.io.zip",
                "hud/kde/utterlane-kde-hud", "hud/kde/manifest.json",
                "hud/kde/Surface.qml", "hud/kde/HudView.qml", "hud/kde/view-state.js",
                "hud/kde/LICENSE-APACHE", "hud/kde/lifecycle.py",
                "native/wayland-hud/utterlane-wlroots-hud", "native/wayland-hud/manifest.json",
                "native/wayland-hud/stage.py",
            ))
        for path in paths:
            if path != omit:
                self.file(path)
        self.file("licenses/native-build.json", json.dumps({
            "platform": platform, "source_commit": SOURCE, "runner": "fixture",
            "inputs": {
                "desktop": {"revision": SOURCE, "source": "https://example.invalid/desktop"},
                "crispasr": {"revision": "3" * 40, "source": "https://example.invalid/crispasr"},
                "ggml": {"revision": "4" * 40, "source": "https://example.invalid/ggml"},
                "ffmpeg": {"revision": "5" * 40, "source": "https://example.invalid/ffmpeg"},
            },
        }).encode())

    def command(self, *args):
        return subprocess.run(
            [sys.executable, "-B", str(PACKAGER), *map(str, args)],
            text=True, capture_output=True, check=False,
        )

    def assemble(self, platform, *args):
        return self.command(
            "assemble", "--platform", platform, "--payload", self.payload,
            "--output", self.output, "--cargo-manifest", self.cargo, "--model-pin", self.pin,
            "--source-commit", SOURCE, *args,
        )

    def archive(self, platform):
        return self.output / f"Utterlane-Desktop-7.4.2-{platform}.tar.gz"

    def test_linux_archive_has_one_root_and_retains_hud_and_modes_after_relocation(self):
        platform = "linux-x64"
        self.stage(platform)
        result = self.assemble(platform, "--tag", "v7.4.2")
        self.assertEqual(result.returncode, 0, result.stderr)
        name = f"Utterlane-Desktop-7.4.2-{platform}"
        relocated = self.root / "different location"
        with tarfile.open(self.archive(platform)) as archive:
            self.assertEqual(archive.getmember(f"{name}/utterlane").mode, 0o755)
            self.assertEqual(archive.getmember(f"{name}/models/speaker.gguf").mode, 0o644)
            archive.extractall(relocated, filter="data")
        self.assertTrue((relocated / name / "hud/kde/utterlane-kde-hud").is_file())
        self.assertTrue((relocated / name / "native/wayland-hud/stage.py").is_file())
        self.assertTrue((relocated / name / "licenses/GPL-3.0-only.txt").is_file())
        self.assertTrue((relocated / name / "crates/LICENSE-APACHE").is_file())
        self.assertEqual((relocated / name / "models/speech.gguf").read_bytes(), b"speech model")
        result = self.command("verify", self.archive(platform), "--platform", platform, "--tag", "v7.4.2", "--source-commit", SOURCE, "--model-pin", self.pin)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["version"], "7.4.2")

    def test_macos_archives_keep_codec_and_resident_worker_next_to_their_caller(self):
        for platform in ("macos-arm64", "macos-x64"):
            with self.subTest(platform=platform):
                self.stage(platform)
                result = self.assemble(platform)
                self.assertEqual(result.returncode, 0, result.stderr)
                with tarfile.open(self.archive(platform)) as archive:
                    prefix = f"Utterlane-Desktop-7.4.2-{platform}/Utterlane.app/Contents"
                    for path in (
                        "Info.plist", "MacOS/utterlane", "MacOS/utterlane-audio-codec",
                        "MacOS/crispasr/libcrispasr.dylib", "MacOS/crispasr/utterlane-speech-worker",
                        "Resources/models/speech.gguf", "Resources/licenses/native-build.json",
                    ):
                        self.assertTrue(archive.getmember(f"{prefix}/{path}").isfile())
                    self.assertIn(b"LSMinimumSystemVersion", archive.extractfile(f"{prefix}/Info.plist").read())

    def test_missing_codec_and_wrong_model_bytes_refuse_output(self):
        platform = "linux-x64"
        self.stage(platform, omit="libavcodec.so")
        self.assertIn("libavcodec.so", self.assemble(platform).stderr)
        self.file("libavcodec.so")
        self.file("models/speech.gguf", b"broken model")
        result = self.assemble(platform)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("speech.gguf", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [])

    def test_wrong_tag_refuses_output(self):
        self.stage("macos-arm64")
        result = self.assemble("macos-arm64", "--tag", "v7.4.1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("v7.4.2", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [])

    def test_verifier_refuses_tampered_bytes_and_extra_members(self):
        platform = "macos-arm64"
        self.stage(platform)
        result = self.assemble(platform)
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(self.archive(platform)) as original:
            for mutation in ("wrong bytes", "unexpected extra file", "wrong executable mode"):
                with self.subTest(mutation=mutation):
                    replacement = self.root / f"{mutation}.tar.gz"
                    with tarfile.open(replacement, "w:gz") as modified:
                        for item in original.getmembers():
                            data = original.extractfile(item).read()
                            if item.name.endswith("/MacOS/utterlane"):
                                if mutation == "wrong bytes":
                                    data = b"x" * len(data)
                                if mutation == "wrong executable mode":
                                    item.mode = 0o644
                            modified.addfile(item, io.BytesIO(data))
                        if mutation == "unexpected extra file":
                            extra = tarfile.TarInfo(f"Utterlane-Desktop-7.4.2-{platform}/extra")
                            modified.addfile(extra, io.BytesIO(b""))
                    result = self.command("verify", replacement, "--platform", platform, "--source-commit", SOURCE, "--model-pin", self.pin)
                    self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
