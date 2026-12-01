import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile


GENERATOR = Path(__file__).resolve().parents[1] / "source_manifest.py"
DLLS = ("avcodec-62.dll", "avformat-62.dll", "avutil-60.dll", "swresample-6.dll")
FFMPEG_REVISION = "a" * 40
RECIPES_REVISION = "b" * 40
ARCHIVE_SHA256 = "9" * 64


class SourceManifestTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.dll_dir = self.root / "bin"
        self.dll_dir.mkdir()
        self.output = self.root / "FFmpeg-SOURCE.md"
        self.pin = self.root / "sdk.toml"
        self.inventory = self.root / "sources.json"
        for name in DLLS:
            (self.dll_dir / name).write_bytes(name.encode())
        self.pin.write_text(
            'release = "build-1"\nversion = "8.1-test"\nvariant = "win64-lgpl-shared-8.1"\n'
            'url = "https://example.org/sdk.zip"\n'
            f'archive_sha256 = "{ARCHIVE_SHA256}"\n'
            f'ffmpeg_revision = "{FFMPEG_REVISION}"\nbuild_recipes_revision = "{RECIPES_REVISION}"\n'
            "[dll_sha256]\n"
            + "".join(f'"bin/{name}" = "{hashlib.sha256(name.encode()).hexdigest()}"\n' for name in DLLS),
            encoding="utf-8",
        )
        self.sources = {
            "ffmpeg_revision": FFMPEG_REVISION,
            "build_recipes_revision": RECIPES_REVISION,
            "archive_sha256": ARCHIVE_SHA256,
            "evidence": [["Build record", "https://example.org/build/1"]],
            "unresolved": ["A dependency was resolved after download."],
            "core_source_url": "https://example.org/source.zip",
            "archives": [{
                "url": "https://example.org/inputs-1.zip",
                "sha256": "c" * 64,
                "snapshots": [{
                    "name": "sample.tar.xz",
                    "sha256": "d" * 64,
                    "recipe": "scripts.d/sample.sh",
                    "upstream": [[".", "https://github.com/example/sample.git", "e" * 40]],
                }],
            }],
        }
        self.write_inventory()

    def write_inventory(self):
        self.inventory.write_text(json.dumps(self.sources), encoding="utf-8")

    def generate(self, *args):
        return subprocess.run(
            [sys.executable, GENERATOR, "--pin", self.pin, "--inventory", self.inventory,
             "--output", self.output, *args],
            check=False,
            capture_output=True,
            text=True,
        )

    def zip_dlls(self, duplicate=None):
        archive = self.root / "build.zip"
        with zipfile.ZipFile(archive, "w") as package:
            for name in DLLS:
                package.write(self.dll_dir / name, f"Utterlane/{name}")
            if duplicate:
                package.write(self.dll_dir / duplicate, f"Utterlane/other/{duplicate}")
        return archive

    def test_build_and_package_produce_the_same_source_document(self):
        result = self.generate("--dll-dir", self.dll_dir)
        self.assertEqual(result.returncode, 0, result.stderr)
        document = self.output.read_bytes()
        self.assertNotIn(str(self.root).encode(), document)
        self.assertIn(b"https://example.org/source.zip", document)
        self.assertIn(b"https://github.com/example/sample/tree/" + b"e" * 40, document)
        self.assertIn(b"https://example.org/inputs-1.zip", document)
        self.assertIn(b"sources/sample.tar.xz", document)
        self.assertIn(b"A dependency was resolved after download.", document)
        result = self.generate("--windows-zip", self.zip_dlls())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.output.read_bytes(), document)

    def test_different_dll_does_not_replace_an_existing_document(self):
        self.output.write_bytes(b"previous")
        (self.dll_dir / DLLS[0]).write_bytes(b"not the pinned file")
        result = self.generate("--dll-dir", self.dll_dir)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"SHA-256 mismatch for {DLLS[0]}", result.stderr)
        self.assertEqual(self.output.read_bytes(), b"previous")

    def test_ambiguous_packaged_dll_is_rejected(self):
        result = self.generate("--windows-zip", self.zip_dlls(duplicate=DLLS[1]))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"Expected one {DLLS[1]}", result.stderr)
        self.assertFalse(self.output.exists())

    def test_manifest_cannot_overwrite_its_input_zip(self):
        archive = self.zip_dlls()
        original = archive.read_bytes()
        self.output = archive
        result = self.generate("--windows-zip", archive)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(archive.read_bytes(), original)

    def test_inventory_must_match_the_recipe_pin(self):
        self.sources["build_recipes_revision"] = "f" * 40
        self.write_inventory()
        result = self.generate("--dll-dir", self.dll_dir)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Inventory does not match build_recipes_revision", result.stderr)
        self.assertFalse(self.output.exists())

    def test_inventory_must_match_the_exact_sdk_when_commits_are_the_same(self):
        self.sources["archive_sha256"] = "8" * 64
        self.write_inventory()
        result = self.generate("--dll-dir", self.dll_dir)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Inventory does not match archive_sha256", result.stderr)
        self.assertFalse(self.output.exists())

    def test_an_invalid_gap_list_cannot_erase_the_coverage_warning(self):
        self.sources["unresolved"] = None
        self.write_inventory()
        result = self.generate("--dll-dir", self.dll_dir)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.output.exists())

    def test_removed_release_attachments_are_listed_without_dead_links(self):
        self.sources["archives"][0]["retired"] = True
        self.write_inventory()
        result = self.generate("--dll-dir", self.dll_dir)
        self.assertEqual(result.returncode, 0, result.stderr)
        document = self.output.read_bytes()
        self.assertIn(b"inputs-1.zip", document)
        self.assertNotIn(b"https://example.org/inputs-1.zip", document)


if __name__ == "__main__":
    unittest.main()
