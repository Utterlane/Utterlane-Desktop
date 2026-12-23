# SPDX-License-Identifier: Apache-2.0
"""Verify the codec acquisition boundary without running a native build."""

import json
from pathlib import Path
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[1]
BUILD_RECIPE = ROOT / "scripts" / "build_unix_release.py"
sys.path.insert(0, str(BUILD_RECIPE.parent))


class UnixBuildRecipeTests(unittest.TestCase):
    def command(self, *args):
        return subprocess.run(
            [sys.executable, "-B", str(BUILD_RECIPE), *args],
            cwd=ROOT, capture_output=True, text=True, check=False,
        )

    def test_codec_plan_uses_shared_lgpl_libraries_and_amr_decoders(self):
        for platform in ("linux-x64", "macos-arm64", "macos-x64"):
            result = self.command("plan", "--platform", platform)
            self.assertEqual(result.returncode, 0, result.stderr)
            plan = json.loads(result.stdout)
            self.assertEqual(plan["platform"], platform)
            self.assertEqual(Path(plan["update_metadata"]), ROOT / "native" / "release-update.json")
            self.assertRegex(plan["codec"]["ffmpeg"]["tree"], r"^[0-9a-f]{40}$")
            self.assertRegex(plan["codec"]["opencore_amr"]["sha256"], r"^[0-9a-f]{64}$")
            flags = plan["codec"]["ffmpeg"]["configure"]
            for flag in (
                "--disable-autodetect", "--disable-gpl", "--disable-nonfree", "--enable-version3",
                "--disable-static", "--enable-shared", "--enable-libopencore-amrnb",
                "--enable-libopencore-amrwb", "--enable-encoder=aac",
            ):
                self.assertIn(flag, flags)
            self.assertNotIn("--enable-gpl", flags)
            self.assertNotIn("--enable-nonfree", flags)

    def test_recipe_cannot_admit_unapproved_native_inputs(self):
        from build_unix_release import admit

        with self.assertRaisesRegex(ValueError, "Unix codec redistribution is not approved"):
            admit({"redistribution_approved": False, "platforms": ["linux-x64"]}, "linux-x64")

    def test_recipe_wires_updater_engine_identity_notices_and_engine_archive(self):
        source = BUILD_RECIPE.read_text(encoding="utf-8")
        self.assertIn("crates/updater/Cargo.toml", source)
        self.assertIn("utterlane-updater", source)
        self.assertIn("build_engine_identity", source)
        self.assertIn("write_engine_identity", source)
        self.assertIn("load_release_metadata", source)
        self.assertIn('directory / "LICENSE.txt"', source)
        self.assertIn('directory / "THIRD_PARTY_NOTICES.txt"', source)
        self.assertIn("parse_engine_version_output", source)
        self.assertNotIn("normalize_engine_version", source)
        self.assertIn("package.CRISPASR_REVISION", source)
        self.assertIn("package.GGML_REVISION", source)


if __name__ == "__main__":
    unittest.main()
