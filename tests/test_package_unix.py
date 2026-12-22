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

from scripts import package_unix as PACKAGE_PIN
from scripts import release_update_metadata as METADATA


ROOT = Path(__file__).resolve().parents[1]
PACKAGER = ROOT / "scripts" / "package_unix.py"
SOURCE = "1" * 40
ENGINE_VERSION = "CrispASR 1.2.3"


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

    def file(self, path, data=b"synthetic release input"):
        dest = self.payload / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
        return dest

    def stage(self, platform, *, omit=None):
        suffix = ".so" if platform.startswith("linux") else ".dylib"
        paths = [
            "utterlane", "utterlane-updater", "utterlane-audio-codec", "crispasr/crispasr",
            "crispasr/utterlane-speech-worker", "crispasr/utterlane-speaker-stream",
            "crispasr/LICENSE.txt", "crispasr/THIRD_PARTY_NOTICES.txt",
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
                "crispasr": {"revision": "c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9",
                             "source": "https://github.com/lrq3000/CrispASR.git"},
                "ggml": {"revision": "b2c04a757044b418009c9ec7b36485429f0b714e",
                         "source": "https://github.com/CrispStrobe/ggml.git"},
                "ffmpeg": {"revision": "8524289d26289716f667e3386378a02c69272332",
                           "tree": "6b5e1ed4f7e98e6a6d017fb28be968fb7d06e682",
                           "source": "https://github.com/FFmpeg/FFmpeg.git"},
                "c2pa_audio": {"revision": "6" * 40, "source": "https://github.com/CrispStrobe/c2pa-audio"},
                "opencore_amr": {
                    "version": "0.1.6", "bytes": 939179,
                    "url": "https://deb.debian.org/debian/pool/main/o/opencore-amr/opencore-amr_0.1.6.orig.tar.gz",
                    "sha256": "483eb4061088e2b34b358e47540b5d495a96cd468e361050fae615b1809dc4a1",
                },
                "rust_dependencies": {"archive": "cargo-vendor.tar.gz", "bytes": 17, "sha256": "7" * 64},
            },
        }).encode())
        context = METADATA.load_release_metadata(METADATA.DEFAULT_METADATA)
        identity = METADATA.build_engine_identity(
            self.payload, platform, ENGINE_VERSION, PACKAGE_PIN.CRISPASR_REVISION,
            PACKAGE_PIN.GGML_REVISION, context
        )
        METADATA.write_engine_identity(self.payload, identity)
        self.identity = identity

    def command(self, *args):
        return subprocess.run(
            [sys.executable, "-B", str(PACKAGER), *map(str, args)],
            text=True, capture_output=True, check=False,
        )

    def assemble(self, platform, *args):
        return self.command(
            "assemble", "--platform", platform, "--payload", self.payload,
            "--output", self.output, "--cargo-manifest", self.cargo,
            "--source-commit", SOURCE, *args,
        )

    def archive(self, platform):
        return self.output / f"Utterlane-Desktop-7.4.2-{platform}.tar.gz"

    def engine_archive(self, platform):
        from scripts import release_update_metadata as metadata
        return self.output / f"Utterlane-CrispASR-{self.identity['engine_id']}-{platform}.tar.gz"

    def test_linux_archive_has_one_root_and_retains_hud_and_modes_after_relocation(self):
        platform = "linux-x64"
        self.stage(platform)
        result = self.assemble(platform, "--tag", "v7.4.2")
        self.assertEqual(result.returncode, 0, result.stderr)
        name = f"Utterlane-Desktop-7.4.2-{platform}"
        relocated = self.root / "different location"
        with tarfile.open(self.archive(platform)) as archive:
            self.assertEqual(archive.getmember(f"{name}/utterlane").mode, 0o755)
            self.assertEqual(archive.getmember(f"{name}/utterlane-updater").mode, 0o755)
            self.assertEqual(archive.getmember(f"{name}/engine.json").mode, 0o644)
            self.assertEqual(archive.getmember(f"{name}/crispasr/LICENSE.txt").mode, 0o644)
            self.assertEqual(archive.getmember(f"{name}/crispasr/THIRD_PARTY_NOTICES.txt").mode, 0o644)
            self.assertFalse(
                [entry for entry in archive.getnames() if entry.lower().endswith(".gguf")],
                "a release archive must not carry model weights",
            )
            archive.extractall(relocated, filter="data")
        self.assertTrue((relocated / name / "hud/kde/utterlane-kde-hud").is_file())
        self.assertTrue((relocated / name / "native/wayland-hud/stage.py").is_file())
        self.assertTrue((relocated / name / "licenses/GPL-3.0-only.txt").is_file())
        self.assertTrue((relocated / name / "crates/LICENSE-APACHE").is_file())
        self.assertTrue((relocated / name / "utterlane-updater").is_file())
        self.assertTrue((relocated / name / "engine.json").is_file())
        self.assertFalse((relocated / name / "models").exists())
        with tarfile.open(self.engine_archive(platform)) as engine_archive:
            engine_root = f"Utterlane-CrispASR-{self.identity['engine_id']}-{platform}"
            self.assertEqual(engine_archive.getmember(f"{engine_root}/engine.json").mode, 0o644)
            self.assertEqual(engine_archive.getmember(f"{engine_root}/crispasr/crispasr").mode, 0o755)
            self.assertEqual(engine_archive.getmember(f"{engine_root}/crispasr/LICENSE.txt").mode, 0o644)
            self.assertFalse(
                [entry for entry in engine_archive.getnames() if entry.lower().endswith(".gguf")]
            )
            read_identity, _, _ = METADATA.read_engine_archive_identity(self.engine_archive(platform))
            self.assertEqual(read_identity, self.identity)
        result = self.command("verify", self.archive(platform), "--platform", platform, "--tag", "v7.4.2", "--source-commit", SOURCE)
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
                        "Info.plist", "MacOS/utterlane", "MacOS/utterlane-updater",
                        "MacOS/utterlane-audio-codec", "MacOS/engine.json",
                        "MacOS/crispasr/libcrispasr.dylib", "MacOS/crispasr/utterlane-speech-worker",
                        "MacOS/crispasr/LICENSE.txt", "MacOS/crispasr/THIRD_PARTY_NOTICES.txt",
                        "Resources/licenses/native-build.json",
                    ):
                        self.assertTrue(archive.getmember(f"{prefix}/{path}").isfile())
                    self.assertIn(b"LSMinimumSystemVersion", archive.extractfile(f"{prefix}/Info.plist").read())
                    self.assertFalse(
                        [entry for entry in archive.getnames() if entry.lower().endswith(".gguf")],
                        "a release archive must not carry model weights",
                    )

    def test_missing_codec_and_gguf_payload_refuse_output(self):
        platform = "linux-x64"
        self.stage(platform, omit="libavcodec.so")
        self.assertIn("libavcodec.so", self.assemble(platform).stderr)
        self.file("libavcodec.so")
        self.file("models/speech.gguf", b"model weights")
        result = self.assemble(platform)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("model weights are never packaged", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [])

    def test_native_record_must_not_claim_model_inputs(self):
        platform = "linux-x64"
        self.stage(platform)
        path = self.payload / "licenses/native-build.json"
        record = json.loads(path.read_bytes())
        record["inputs"]["speech_model"] = {
            "revision": "2" * 40, "source": "https://example.invalid/model",
            "archive": "models/speech.gguf", "bytes": 13, "sha256": "3" * 64,
        }
        path.write_text(json.dumps(record), encoding="utf-8")
        result = self.assemble(platform)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("must not claim model inputs", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [])

    def test_wrong_tag_refuses_output(self):
        self.stage("macos-arm64")
        result = self.assemble("macos-arm64", "--tag", "v7.4.1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("v7.4.2", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [])

    def test_incomplete_or_substituted_source_record_refuses_output(self):
        platform = "macos-arm64"
        for component, field in (("c2pa_audio", None), ("opencore_amr", "sha256"), ("rust_dependencies", None)):
            with self.subTest(component=component):
                self.stage(platform)
                path = self.payload / "licenses/native-build.json"
                record = json.loads(path.read_bytes())
                if field:
                    record["inputs"][component][field] = "8" * 64
                else:
                    del record["inputs"][component]
                path.write_text(json.dumps(record), encoding="utf-8")
                result = self.assemble(platform)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(component, result.stderr)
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
                    result = self.command("verify", replacement, "--platform", platform, "--source-commit", SOURCE)
                    self.assertNotEqual(result.returncode, 0)

    def test_verify_refuses_tampered_engine_identity_and_archive_mode(self):
        platform = "macos-arm64"
        self.stage(platform)
        self.assertEqual(self.assemble(platform).returncode, 0)
        engine_archive_result = self.command(
            "verify", self.archive(platform), "--platform", platform, "--source-commit", SOURCE,
        )
        self.assertEqual(engine_archive_result.returncode, 0, engine_archive_result.stderr)
        with tarfile.open(self.archive(platform)) as original:
            members = [(item, original.extractfile(item).read()) for item in original.getmembers()]
        for mutation in ("engine platform", "engine mode", "engine inventory extra"):
            with self.subTest(mutation=mutation):
                replacement = self.root / f"engine-{mutation.replace(' ', '-')}.tar.gz"
                engine_name = next(
                    item.name for item, _ in members if item.name.endswith("/MacOS/engine.json")
                )
                manifest_name = next(
                    item.name for item, _ in members if item.name.endswith("/manifest.json")
                )
                original_identity = json.loads(
                    next(data for item, data in members if item.name == engine_name)
                )
                identity = json.loads(json.dumps(original_identity))
                if mutation == "engine platform":
                    identity["platform"] = "linux-x64"
                if mutation == "engine inventory extra":
                    identity["files"].append({
                        "path": "crispasr/extra.so", "bytes": 1,
                        "sha256": "0" * 64, "mode": 0o644,
                    })
                identity_bytes = (json.dumps(identity, indent=2, sort_keys=True) + "\n").encode()
                manifest = json.loads(
                    next(data for item, data in members if item.name == manifest_name)
                )
                for name, entry in manifest["files"].items():
                    if name.endswith("engine.json"):
                        entry["bytes"] = len(identity_bytes)
                        entry["sha256"] = hashlib.sha256(identity_bytes).hexdigest()
                manifest_bytes = json.dumps(manifest, indent=2, sort_keys=True).encode()
                with tarfile.open(replacement, "w:gz") as modified:
                    for item, data in members:
                        if item.name == engine_name:
                            data = identity_bytes
                            item.size = len(data)
                            if mutation == "engine mode":
                                item.mode = 0o755
                        elif item.name == manifest_name:
                            data = manifest_bytes
                            item.size = len(data)
                        modified.addfile(item, io.BytesIO(data))
                result = self.command(
                    "verify", replacement, "--platform", platform, "--source-commit", SOURCE,
                )
                self.assertNotEqual(result.returncode, 0, mutation)

    def test_missing_new_payload_files_and_tampered_identity_refuse_output(self):
        platform = "linux-x64"
        for relative in (
            "utterlane-updater", "engine.json",
            "crispasr/LICENSE.txt", "crispasr/THIRD_PARTY_NOTICES.txt",
        ):
            with self.subTest(relative=relative):
                self.stage(platform)
                (self.payload / relative).unlink()
                result = self.assemble(platform)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(relative, result.stderr)
                self.assertEqual(list(self.output.iterdir()), [])

        self.stage(platform)
        (self.payload / "crispasr/crispasr").write_bytes(b"tampered engine bytes")
        result = self.assemble(platform)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("engine", result.stderr.lower())
        self.assertEqual(list(self.output.iterdir()), [])

        self.stage(platform)
        identity = json.loads((self.payload / "engine.json").read_text(encoding="utf-8"))
        identity["min_app_version"] = "0.52.0"
        (self.payload / "engine.json").write_text(
            json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8",
        )
        result = self.assemble(platform)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(self.output.iterdir()), [])

        self.stage(platform)
        identity_path = self.payload / "engine.json"
        identity = json.loads(identity_path.read_text(encoding="utf-8"))
        identity["crispasr_revision"] = "0" * 40
        identity["engine_id"] = METADATA.engine_id(identity["crispasr_revision"], identity["ggml_revision"])
        identity_path.write_text(json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        result = self.assemble(platform)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("engine", result.stderr.lower())
        self.assertEqual(list(self.output.iterdir()), [])

    def test_newer_metadata_floor_and_existing_engine_archive_refuse(self):
        platform = "linux-x64"
        self.stage(platform)
        metadata = json.loads(METADATA.DEFAULT_METADATA.read_text(encoding="utf-8"))
        metadata["engine_min_app_version"] = "99.0.0"
        metadata_path = self.root / "newer-metadata.json"
        metadata_path.write_text(json.dumps(metadata), encoding="utf-8")
        result = self.assemble(platform, "--update-metadata", str(metadata_path))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("99.0.0", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [])

        metadata["engine_min_app_version"] = "0.51.0"
        metadata_path.write_text(json.dumps(metadata), encoding="utf-8")
        self.stage(platform)
        self.identity = json.loads((self.payload / "engine.json").read_text(encoding="utf-8"))
        existing = self.engine_archive(platform)
        existing.write_bytes(b"stale engine archive")
        result = self.assemble(platform)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.archive(platform).exists())
        self.assertEqual(existing.read_bytes(), b"stale engine archive")

    def test_verifier_refuses_an_archive_that_carries_model_weights(self):
        """A weight listed with a matching digest still violates the release rule."""
        platform = "macos-arm64"
        self.stage(platform)
        self.assertEqual(self.assemble(platform).returncode, 0)
        root = f"Utterlane-Desktop-7.4.2-{platform}"
        manifest_name = f"{root}/manifest.json"
        payload = b"model weights"
        replacement = self.root / "weights.tar.gz"
        with tarfile.open(self.archive(platform)) as original:
            members = [(item, original.extractfile(item).read()) for item in original.getmembers()]
        with tarfile.open(replacement, "w:gz") as modified:
            for item, data in members:
                if item.name == manifest_name:
                    manifest = json.loads(data)
                    manifest["files"]["models/sneaky.gguf"] = {
                        "mode": 0o644, "bytes": len(payload),
                        "sha256": hashlib.sha256(payload).hexdigest(),
                    }
                    data = json.dumps(manifest).encode()
                    item.size = len(data)
                modified.addfile(item, io.BytesIO(data))
            extra = tarfile.TarInfo(f"{root}/models/sneaky.gguf")
            extra.mode = 0o644
            extra.size = len(payload)
            modified.addfile(extra, io.BytesIO(payload))

        result = self.command("verify", replacement, "--platform", platform, "--source-commit", SOURCE)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("model weights are never packaged", result.stderr)


if __name__ == "__main__":
    unittest.main()
