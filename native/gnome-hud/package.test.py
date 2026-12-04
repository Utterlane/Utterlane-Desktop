# SPDX-License-Identifier: Apache-2.0
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile


ROOT = Path(__file__).resolve().parent
UUID = "utterlane-hud@utterlane.github.io"
LICENSE = ROOT.parents[1] / "crates" / "LICENSE-APACHE"
PUBLISHER_DIGEST = "ab" * 32


class PackageTests(unittest.TestCase):
    def pack(self, path, *flags, check=True):
        return subprocess.run(
            [sys.executable, "-B", ROOT / "package_extension.py", path, *flags],
            check=check, capture_output=True, text=True,
        )

    def test_explicit_profile_and_reproducible_archive(self):
        with tempfile.TemporaryDirectory(prefix="utterlane-hud-") as work:
            path = Path(work)
            a, b = path / "a.zip", path / "b.zip"
            refused = self.pack(a, "--publisher-sha256", "invalid", check=False)
            self.assertNotEqual(refused.returncode, 0)
            self.assertFalse(a.exists())
            self.pack(a, "--publisher-sha256", PUBLISHER_DIGEST)
            self.pack(b, "--publisher-sha256", PUBLISHER_DIGEST)
            self.assertEqual(hashlib.sha256(a.read_bytes()).digest(), hashlib.sha256(b.read_bytes()).digest())
            with zipfile.ZipFile(a) as archive:
                self.assertEqual(json.loads(archive.read("profile.json")), {"publisherSha256": PUBLISHER_DIGEST})
                self.assertNotIn("fixture.js", archive.namelist())
                self.assertEqual(archive.read("LICENSE"), LICENSE.read_bytes())
            original = a.read_bytes()
            self.assertNotEqual(self.pack(a, "--fixture", check=False).returncode, 0)
            self.assertEqual(a.read_bytes(), original)
            c = path / "unpaired.zip"
            self.pack(c)
            with zipfile.ZipFile(c) as archive:
                self.assertEqual(json.loads(archive.read("profile.json")), {})

    def test_relocated_install_enable_disable_uninstall(self):
        with tempfile.TemporaryDirectory(prefix="utterlane-hud-") as work:
            path = Path(work)
            archive = path / "relocated" / f"{UUID}.shell-extension.zip"
            archive.parent.mkdir()
            self.pack(archive, "--fixture")
            installed = path / "xdg-data" / "gnome-shell" / "extensions" / UUID
            with zipfile.ZipFile(archive) as package:
                self.assertEqual(len(package.namelist()), len(set(package.namelist())))
                self.assertTrue(all(Path(entry).name == entry for entry in package.namelist()))
                self.assertEqual(json.loads(package.read("metadata.json"))["uuid"], installed.name)
                self.assertEqual(json.loads(package.read("metadata.json"))["version"], 1)
                self.assertEqual(json.loads(package.read("profile.json")), {"fixture": True})
                package.extractall(installed)
            archive.unlink()
            subprocess.run(
                ["node", "--disable-warning=MODULE_TYPELESS_PACKAGE_JSON", ROOT / "lifecycle.test.mjs", installed],
                cwd=path, check=True,
            )
            # Only the test-owned extension is removed. No real GNOME settings are written.
            for entry in installed.iterdir():
                entry.unlink()
            installed.rmdir()
            self.assertFalse(installed.exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
