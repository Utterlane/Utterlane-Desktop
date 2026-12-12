# SPDX-License-Identifier: Apache-2.0
"""Exercise the actual CLI with inert package bytes in an isolated filesystem."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest


HERE = Path(__file__).resolve().parent
FILES = ("manifest.json", "utterlane-kde-hud", "HudView.qml", "Surface.qml",
         "view-state.js", "LICENSE-APACHE")


class LifecycleTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="utterlane-kde-hud-")
        self.addCleanup(directory.cleanup)
        self.sandbox = Path(directory.name)
        self.root = self.sandbox / "installed"
        self.package = self.sandbox / "relocated-bundle"
        self.package.mkdir()
        for name in FILES:
            (self.package / name).write_bytes(b"synthetic component bytes")
        if os.name == "posix":
            (self.package / "utterlane-kde-hud").chmod(0o700)
        shutil.copyfile(HERE / "manifest.json", self.package / "manifest.json")

    def cli(self, *args, success=True, umask=-1):
        result = subprocess.run(
            [sys.executable, "-B", str(HERE / "lifecycle.py"), "--root", str(self.root), *args],
            capture_output=True, text=True, check=False, umask=umask,
        )
        self.assertEqual(result.returncode, 0 if success else 1, result.stderr)
        return result.stdout.strip()

    def status(self):
        return json.loads(self.cli("status"))

    def test_explicit_lifecycle_and_reloaded_admission(self):
        self.assertEqual(self.status()["state"], "absent")
        self.cli("enable", success=False)
        self.cli("install", str(self.package))
        installed = self.status()
        self.assertEqual(installed["state"], "disabled")
        self.assertEqual(installed["version"], "0.1.0")
        self.cli("enable")
        first = self.status()
        self.assertEqual(first["state"], "enabled")
        self.cli("enable")
        self.assertEqual(self.status()["generation"], first["generation"])
        self.cli("reload")
        self.assertNotEqual(self.status()["generation"], first["generation"])
        self.cli("disable")
        self.assertEqual(self.status()["state"], "disabled")
        self.cli("disable")
        self.cli("enable")
        self.cli("uninstall")
        self.assertEqual(self.status()["state"], "absent")
        self.assertTrue((self.package / "manifest.json").is_file())

    def test_invalid_or_replacement_bundle_leaves_installation_unchanged(self):
        manifest = self.package / "manifest.json"
        original = manifest.read_bytes()
        manifest.write_text('{"id":"other","version":"0.1.0","contract":"1.0"}', encoding="utf-8")
        self.cli("install", str(self.package), success=False)
        self.assertEqual(self.status()["state"], "absent")
        manifest.write_bytes(original)
        self.cli("install", str(self.package))
        self.cli("enable")
        before = self.status()
        self.cli("install", str(self.package), success=False)
        self.assertEqual(self.status(), before)

    def test_failed_install_keeps_unknown_root_and_does_not_leave_a_component(self):
        (self.package / "Surface.qml").unlink()
        self.root.mkdir()
        unrelated = self.root / "leave-me.txt"
        unrelated.write_text("owner's file", encoding="utf-8")
        self.cli("install", str(self.package), success=False)
        self.assertEqual(self.status()["state"], "absent")
        self.assertEqual(list(self.root.iterdir()), [unrelated])

    def test_modified_component_is_neither_enabled_nor_removed(self):
        self.cli("install", str(self.package))
        self.cli("enable")
        binary = Path(self.status()["host"])
        binary.write_bytes(b"not the recorded package")
        self.assertEqual(self.status()["state"], "invalid")
        self.cli("disable")
        self.assertFalse((binary.parent / "enabled").exists())
        self.cli("enable", success=False)
        self.cli("uninstall", success=False)
        self.assertEqual(binary.read_bytes(), b"not the recorded package")

    def test_disable_revokes_a_malformed_marker_and_preserves_package(self):
        self.cli("install", str(self.package))
        self.cli("enable")
        component = Path(self.status()["host"]).parent
        marker = component / "enabled"
        marker.write_text("invalid", encoding="ascii")
        self.assertEqual(self.status()["state"], "invalid")
        self.cli("disable")
        self.assertEqual(self.status()["state"], "disabled")
        self.assertFalse(marker.exists())
        self.assertEqual((component / "utterlane-kde-hud").read_bytes(), b"synthetic component bytes")

    def test_only_an_explicit_matching_host_pin_pairs_an_installation(self):
        digest = hashlib.sha256(b"synthetic component bytes").hexdigest()
        self.cli("install", str(self.package), "--host-sha256", "0" * 64, success=False)
        self.assertEqual(self.status()["state"], "absent")
        self.cli("install", str(self.package), "--host-sha256", digest)
        installed = self.status()
        self.assertEqual(installed["state"], "disabled")
        component = Path(installed["host"]).parent
        self.assertEqual((component / "trusted-host.sha256").read_text(encoding="ascii"), digest)
        self.cli("enable")
        first = self.status()["generation"]
        self.cli("reload")
        self.assertNotEqual(self.status()["generation"], first)
        self.cli("disable")
        self.cli("uninstall")
        self.assertEqual(self.status()["state"], "absent")

    @unittest.skipUnless(os.name == "posix", "requires POSIX file modes")
    def test_paired_control_files_are_private_under_permissive_umask(self):
        digest = hashlib.sha256(b"synthetic component bytes").hexdigest()
        self.cli("install", str(self.package), "--host-sha256", digest, umask=0o002)
        component = Path(self.status()["host"]).parent
        self.cli("enable", umask=0o002)
        for name in ("installed.json", "trusted-host.sha256", "enabled"):
            self.assertEqual(stat.S_IMODE((component / name).stat().st_mode), 0o600, name)
        self.cli("reload", umask=0o002)
        self.assertEqual(stat.S_IMODE((component / "enabled").stat().st_mode), 0o600)

    @unittest.skipUnless(os.name == "posix", "requires POSIX file modes")
    def test_installed_payload_is_not_writable_by_others(self):
        source_modes = {"Surface.qml": 0o664, "utterlane-kde-hud": 0o775}
        for name, mode in source_modes.items():
            (self.package / name).chmod(mode)
        digest = hashlib.sha256(b"synthetic component bytes").hexdigest()
        self.cli("install", str(self.package), "--host-sha256", digest, umask=0o002)
        self.cli("enable", umask=0o002)
        installed = self.status()
        self.assertEqual(installed["state"], "enabled")
        component = Path(installed["host"]).parent
        self.assertEqual(stat.S_IMODE((component / "Surface.qml").stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE((component / "utterlane-kde-hud").stat().st_mode), 0o700)
        for name, mode in source_modes.items():
            self.assertEqual(stat.S_IMODE((self.package / name).stat().st_mode), mode)
            self.assertEqual((component / name).read_bytes(), (self.package / name).read_bytes())


if __name__ == "__main__":
    unittest.main()
