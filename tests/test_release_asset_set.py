# SPDX-License-Identifier: Apache-2.0
"""Verify that release attachment preflight requires all exact job outputs."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "release_asset_set.py"
sys.path.insert(0, str(SCRIPT.parent))
VERSION = "7.4.2"
COMMIT = "a" * 40
WINDOWS = b"Windows fixture"


class ReleaseAssetSetTests(unittest.TestCase):
    def setUp(self):
        retained = os.environ.get("UTTERLANE_FIXTURE_ROOT")
        if retained:
            self.stage = Path(tempfile.mkdtemp(dir=retained, prefix="asset-set-"))
        else:
            self.stage = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (self.stage / f"Utterlane-Desktop-{VERSION}-windows-x64.zip").write_bytes(WINDOWS)

    def runtime(self, platform, source=COMMIT):
        prefix = f"Utterlane-Desktop-{VERSION}-{platform}"
        files = {}
        for suffix, data in ((".tar.gz", b"fixture runtime"), ("-sources.tar.gz", b"fixture source")):
            name = prefix + suffix
            (self.stage / name).write_bytes(data)
            files[name] = {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
        (self.stage / f"{prefix}-release-manifest.json").write_text(json.dumps({
            "schema": 1, "version": VERSION, "platform": platform, "source_commit": source,
            "files": files, "native_linkage": {"fixture": {}}, "witnesses": ["native fixture"],
        }), encoding="utf-8")

    def check(self):
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT), "verify", "--staged", str(self.stage),
             "--version", VERSION, "--source-commit", COMMIT, "--windows-bytes", str(len(WINDOWS)),
             "--windows-sha256", hashlib.sha256(WINDOWS).hexdigest()],
            capture_output=True, text=True, check=False,
        )

    def test_windows_only_is_not_a_release_and_all_three_unix_receipts_are_required(self):
        self.assertIn("linux-x64", self.check().stderr)
        for platform in ("linux-x64", "macos-arm64", "macos-x64"):
            self.runtime(platform)
        result = self.check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(json.loads(result.stdout)), 10)

    def test_other_commit_and_same_size_changed_assets_are_rejected(self):
        self.runtime("linux-x64")
        self.runtime("macos-arm64")
        self.runtime("macos-x64", "b" * 40)
        self.assertIn("identity", self.check().stderr)
        self.runtime("macos-x64")
        path = self.stage / f"Utterlane-Desktop-{VERSION}-macos-x64-sources.tar.gz"
        path.write_bytes(b"fixture s0urce")
        result = self.check()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("sha-256 mismatch", result.stderr.lower())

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


if __name__ == "__main__":
    unittest.main()
