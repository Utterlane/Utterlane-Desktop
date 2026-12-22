# SPDX-License-Identifier: Apache-2.0
"""Verify that release attachment preflight requires all exact job outputs."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from scripts import package_unix as PINS
from scripts import release_asset_set as ASSET_SET
from scripts import release_update_metadata as METADATA


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "release_asset_set.py"
sys.path.insert(0, str(SCRIPT.parent))
VERSION = "7.4.2"
COMMIT = "a" * 40
WINDOWS = b"Windows fixture"
ENGINE_ID = METADATA.engine_id(PINS.CRISPASR_REVISION, PINS.GGML_REVISION)
ENGINE_SOURCE = b"engine fixture binary\n"


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class ReleaseAssetSetTests(unittest.TestCase):
    def setUp(self):
        retained = os.environ.get("UTTERLANE_FIXTURE_ROOT")
        if retained:
            self.stage = Path(tempfile.mkdtemp(dir=retained, prefix="asset-set-"))
        else:
            self.stage = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.stage_all()

    def stage_all(self):
        self.stage.mkdir(parents=True, exist_ok=True)
        (self.stage / f"Utterlane-Desktop-{VERSION}-windows-x64.zip").write_bytes(WINDOWS)
        for platform in ("linux-x64", "macos-arm64", "macos-x64"):
            self.runtime(platform)
        for platform in METADATA.PLATFORMS:
            self.engine(platform)
        METADATA.write_update_manifest(
            self.stage, VERSION, f"v{VERSION}", COMMIT, METADATA.DEFAULT_METADATA
        )

    def runtime(self, platform, source=COMMIT):
        prefix = f"Utterlane-Desktop-{VERSION}-{platform}"
        files = {}
        for suffix, data in ((".tar.gz", f"fixture runtime {platform}".encode()),
                             ("-sources.tar.gz", f"fixture source {platform}".encode())):
            name = prefix + suffix
            (self.stage / name).write_bytes(data)
            files[name] = {"bytes": len(data), "sha256": digest(data)}
        app_name = f"{prefix}.tar.gz"
        (self.stage / f"{prefix}-release-manifest.json").write_text(json.dumps({
            "schema": 1, "version": VERSION, "platform": platform, "source_commit": source,
            "files": files, "native_linkage": {"fixture": {}}, "witnesses": ["native fixture"],
        }), encoding="utf-8")

    def engine(self, platform):
        engine_root = self.stage.parent / f"engine-{platform}-{self.stage.name}"
        binary = engine_root / "crispasr" / "crispasr"
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_bytes(ENGINE_SOURCE)
        metadata = METADATA.load_release_metadata(METADATA.DEFAULT_METADATA)
        identity = METADATA.build_engine_identity(
            engine_root, platform, "CrispASR 1.2.3",
            PINS.CRISPASR_REVISION, PINS.GGML_REVISION, metadata,
        )
        METADATA.write_engine_identity(engine_root, identity)
        METADATA.create_engine_archive(engine_root, self.stage)

    def check(self, *, metadata=None, tag=True):
        arguments = [
            sys.executable, "-B", str(SCRIPT), "verify", "--staged", str(self.stage),
            "--version", VERSION, "--source-commit", COMMIT,
            "--windows-bytes", str(len(WINDOWS)), "--windows-sha256", digest(WINDOWS),
        ]
        if metadata is not None:
            arguments.extend(("--update-metadata", str(metadata)))
        return subprocess.run(arguments, capture_output=True, text=True, check=False)

    def manifest_path(self):
        return self.stage / METADATA.update_manifest_name(VERSION)

    def test_complete_set_has_exact_fifteen_assets_and_required_engine_archives(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)
        assets = json.loads(result.stdout)
        self.assertEqual(len(assets), 15)
        self.assertIn(f"Utterlane-Desktop-{VERSION}-windows-x64.zip", assets)
        self.assertIn(f"Utterlane-Desktop-{VERSION}-update.json", assets)
        for platform in METADATA.PLATFORMS:
            self.assertIn(f"Utterlane-CrispASR-{ENGINE_ID}-{platform}."
                          + ("zip" if platform == "windows-x64" else "tar.gz"), assets)
        for platform in ("linux-x64", "macos-arm64", "macos-x64"):
            for suffix in (".tar.gz", "-sources.tar.gz", "-release-manifest.json"):
                self.assertIn(f"Utterlane-Desktop-{VERSION}-{platform}{suffix}", assets)

    def test_other_commit_and_same_size_changed_assets_are_rejected(self):
        self.runtime("linux-x64")
        self.runtime("macos-arm64")
        self.runtime("macos-x64", "b" * 40)
        self.assertIn("identity", self.check().stderr)
        self.runtime("macos-x64")
        path = self.stage / f"Utterlane-Desktop-{VERSION}-macos-x64-sources.tar.gz"
        path.write_bytes(b"fixture source macos-x64".replace(b"f", b"F"))
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("sha-256", result.stderr.lower())

    def test_missing_engine_archive_or_update_manifest_and_extra_file_are_rejected(self):
        engine_archive = self.stage / f"Utterlane-CrispASR-{ENGINE_ID}-windows-x64.zip"
        saved = engine_archive.read_bytes()
        engine_archive.unlink()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("windows-x64", result.stderr)
        engine_archive.write_bytes(saved)

        manifest = self.manifest_path()
        saved_manifest = manifest.read_bytes()
        manifest.unlink()
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("update manifest", result.stderr.lower())
        manifest.write_bytes(saved_manifest)

        extra = self.stage / "unexpected.txt"
        extra.write_bytes(b"extra")
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected", result.stderr.lower())
        extra.unlink()

    def test_manifest_and_archive_mismatches_weights_and_metadata_migrations_are_checked(self):
        manifest = json.loads(self.manifest_path().read_text(encoding="utf-8"))
        valid = json.loads(json.dumps(manifest))
        mutations = [
            lambda value: value["platforms"]["windows-x64"].__setitem__("bytes", 1),
            lambda value: value["platforms"]["windows-x64"].__setitem__("sha256", "0" * 64),
            lambda value: value["platforms"]["linux-x64"].__setitem__("sha256", "1" * 64),
            lambda value: value["engines"]["windows-x64"].__setitem__("engine_id", "wrong"),
            lambda value: value["engines"]["linux-x64"].__setitem__("crispasr_revision", "0" * 40),
            lambda value: value["engines"]["macos-x64"].__setitem__("sha256", "2" * 64),
            lambda value: value["engines"]["macos-arm64"].__setitem__("min_app_version", "99.0.0"),
        ]
        for mutate in mutations:
            value = json.loads(json.dumps(valid))
            mutate(value)
            self.manifest_path().write_text(json.dumps(value), encoding="utf-8")
            result = self.check()
            self.assertNotEqual(result.returncode, 0)
        self.manifest_path().write_text(json.dumps(valid), encoding="utf-8")

        # A staged archive whose bytes changed is refused even before readback.
        engine_archive = self.stage / f"Utterlane-CrispASR-{ENGINE_ID}-linux-x64.tar.gz"
        original = engine_archive.read_bytes()
        engine_archive.write_bytes(original[:-1] + bytes([original[-1] ^ 0x01]))
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        engine_archive.write_bytes(original)
        self.manifest_path().write_text(json.dumps(valid), encoding="utf-8")

        weight = self.stage / "extra.gguf"
        weight.write_bytes(b"weights")
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("model weights", result.stderr)
        weight.unlink()

        # Declared data migrations are copied into the generated manifest.
        custom_path = self.stage.parent / f"custom-metadata-{self.stage.name}.json"
        custom = METADATA.load_release_metadata(METADATA.DEFAULT_METADATA)
        custom["platforms"]["windows-x64"]["app"] = [
            {"id": "settings-v2", "summary": "Update settings layout"}
        ]
        custom["platforms"]["linux-x64"]["engine"] = [
            {"id": "engine-cache-v2", "summary": "Move engine cache"}
        ]
        custom_path.write_text(json.dumps(custom), encoding="utf-8")
        METADATA.write_update_manifest(self.stage, VERSION, f"v{VERSION}", COMMIT, custom_path)
        generated = json.loads(self.manifest_path().read_text(encoding="utf-8"))
        self.assertEqual(
            generated["platforms"]["windows-x64"]["data_migrations"],
            [{"id": "settings-v2", "summary": "Update settings layout"}],
        )
        self.assertEqual(
            generated["engines"]["linux-x64"]["data_migrations"],
            [{"id": "engine-cache-v2", "summary": "Move engine cache"}],
        )
        result = self.check(metadata=custom_path)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(json.loads(result.stdout)), 15)

    def test_attachment_uses_only_the_exact_repository_and_numeric_release_id(self):
        from release_asset_set import draft_id

        valid = "https://uploads.github.com/repos/owner/project/releases/123/assets{?name,label}"
        self.assertEqual(draft_id("owner/project", valid), "123")
        for invalid in (
            valid.replace("owner/project", "owner/other"),
            valid.replace("uploads.github.com", "example.invalid"),
            valid.replace("/123/", "/not-an-id/"),
        ):
            with self.assertRaisesRegex(ValueError, "upload URL"):
                draft_id("owner/project", invalid)

    def test_attach_uploads_missing_assets_and_reads_back_all_fifteen(self):
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)
        assets = json.loads(result.stdout)
        present = {}
        uploads = []

        def upload(repository, release_id, path):
            uploads.append((repository, release_id, path.name))
            present[path.name] = {
                "size": path.stat().st_size,
                "digest": f"sha256:{METADATA._sha256_file(path)}",
            }

        args = SimpleNamespace(staged=self.stage, tag=f"v{VERSION}")
        with (
            patch.dict(os.environ, GH_REPO="owner/project"),
            patch.object(ASSET_SET, "resolve_draft", return_value="123") as resolve,
            patch.object(ASSET_SET, "draft_assets", side_effect=lambda *_: dict(present)),
            patch.object(ASSET_SET, "upload_asset", side_effect=upload),
        ):
            ASSET_SET.attach(args, assets)
        resolve.assert_called_once_with("owner/project", f"v{VERSION}")
        self.assertEqual(len(uploads), 15)
        self.assertEqual({name for _, _, name in uploads}, set(assets))
        self.assertTrue(all(repository == "owner/project" and release_id == "123" for repository, release_id, _ in uploads))

        # Readback mismatch on one asset is refused instead of overwriting.
        present.clear()
        uploads.clear()
        def bad_upload(repository, release_id, path):
            uploads.append(path.name)
            present[path.name] = {"size": path.stat().st_size, "digest": "sha256:" + "0" * 64}
        with (
            patch.dict(os.environ, GH_REPO="owner/project"),
            patch.object(ASSET_SET, "resolve_draft", return_value="123"),
            patch.object(ASSET_SET, "draft_assets", side_effect=lambda *_: dict(present)),
            patch.object(ASSET_SET, "upload_asset", side_effect=bad_upload),
        ):
            with self.assertRaisesRegex(ValueError, "size or reported SHA-256 differs"):
                ASSET_SET.attach(args, assets)

    def test_generate_manifest_helper_regenerates_update_manifest(self):
        self.manifest_path().unlink()
        args = SimpleNamespace(
            staged=self.stage, version=VERSION, tag=f"v{VERSION}", source_commit=COMMIT,
            update_metadata=METADATA.DEFAULT_METADATA,
        )
        path = ASSET_SET.generate_manifest(args)
        self.assertEqual(path, self.manifest_path())
        self.assertTrue(path.is_file())
        self.assertEqual(self.check().returncode, 0)


if __name__ == "__main__":
    unittest.main()
