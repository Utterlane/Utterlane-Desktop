# SPDX-License-Identifier: Apache-2.0
"""Static checks for the release/CI wiring of update metadata and assets."""

from pathlib import Path
import re
import unittest

from scripts import package_unix as PINS


ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
RELEASE = (WORKFLOWS / "desktop-release.yml").read_text(encoding="utf-8")
UNIX = (WORKFLOWS / "desktop-unix.yml").read_text(encoding="utf-8")
CI = (WORKFLOWS / "desktop-ci.yml").read_text(encoding="utf-8")
METADATA_SCRIPT = (ROOT / "scripts" / "release_update_metadata.py").read_text(encoding="utf-8")
ASSET_SCRIPT = (ROOT / "scripts" / "release_asset_set.py").read_text(encoding="utf-8")


class UpdateReleaseWorkflowTests(unittest.TestCase):
    def workflow_step(self, workflow: str, name: str) -> str:
        marker = f"      - name: {name}\n"
        self.assertIn(marker, workflow)
        return workflow.split(marker, 1)[1].split("\n      - ", 1)[0]

    def test_engine_pins_stay_unchanged_across_scripts_and_release_workflow(self):
        self.assertEqual(PINS.CRISPASR_REVISION, "c6f65f1146d8f15b048b9ad1db02d5889ce4f7f9")
        self.assertEqual(PINS.GGML_REVISION, "b2c04a757044b418009c9ec7b36485429f0b714e")
        self.assertIn(f"CRISPASR_REVISION: {PINS.CRISPASR_REVISION}", RELEASE)
        self.assertIn(f"CRISPASR_GGML_REVISION: {PINS.GGML_REVISION}", RELEASE)

    def test_windows_release_captures_canonical_engine_version_with_python_helper(self):
        step = self.workflow_step(RELEASE, "Capture the bundled engine version")
        self.assertIn("Start-Process", step)
        self.assertIn("RedirectStandardOutput", step)
        self.assertIn("scripts/release_update_metadata.py", step)
        self.assertIn("parse-engine-version", step)
        self.assertIn("$env:ENGINE_VERSION", RELEASE)
        self.assertNotIn("$raw -join", step)
        self.assertNotIn("-replace '\\s+', ' '", step)
        self.assertIn("parse_engine_version_output", METADATA_SCRIPT)

    def test_windows_release_builds_updater_captures_version_and_packages_update_metadata(self):
        for command in (
            "cargo test --locked --manifest-path crates/update/Cargo.toml",
            "cargo test --locked --manifest-path crates/updater/Cargo.toml",
            "cargo build --release --locked --manifest-path crates/updater/Cargo.toml --bin utterlane-updater",
        ):
            self.assertIn(command, RELEASE)
        self.assertIn(r"$env:CRISPASR_STAGE\crispasr.exe", RELEASE)
        self.assertIn("--version", RELEASE)
        self.assertIn("ENGINE_VERSION=", RELEASE)
        package_step = RELEASE.split("- name: Package the Windows release", 1)[1].split("- name: Verify the assembled folder", 1)[0]
        for fragment in (
            "--updater",
            "utterlane-updater.exe",
            "--engine-version",
            "$env:ENGINE_VERSION",
            "--crispasr-revision",
            "$env:CRISPASR_REVISION",
            "--ggml-revision",
            "$env:CRISPASR_GGML_REVISION",
            "--update-metadata",
            "native/release-update.json",
        ):
            self.assertIn(fragment, package_step)
        upload = RELEASE.split("- name: Upload the release package", 1)[1].split("  build-unix:", 1)[0]
        self.assertIn("steps.package.outputs.package_dir", upload)
        self.assertIn("steps.package.outputs.engine_archive", upload)
        self.assertIn("Utterlane-CrispASR", package_step)

    def test_windows_release_attaches_only_after_generating_manifest_with_readback(self):
        publish = RELEASE.split("  publish:", 1)[1]
        self.assertIn("release_update_metadata.py generate", publish)
        self.assertIn("release_asset_set.py attach", publish)
        self.assertLess(
            publish.index("release_update_metadata.py generate"),
            publish.index("release_asset_set.py attach"),
        )
        self.assertIn("--metadata native/release-update.json", publish)
        self.assertIn("--update-metadata native/release-update.json", publish)
        self.assertIn("--windows-bytes", publish)
        self.assertIn("--windows-sha256", publish)

    def test_unix_release_passes_metadata_and_uploads_engine_archive(self):
        self.assertIn("--update-metadata native/release-update.json", UNIX)
        self.assertIn("Utterlane-CrispASR-*.tar.gz", UNIX)
        upload = UNIX.split("- name: Stage verified Unix outputs", 1)[1]
        self.assertIn("artifacts/*", upload)

    def test_ci_covers_update_and_updater_crates_python_modules_and_process_isolation(self):
        for command in (
            "cargo test --locked --manifest-path crates/update/Cargo.toml",
            "cargo test --locked --manifest-path crates/updater/Cargo.toml",
            "cargo build --locked --manifest-path crates/updater/Cargo.toml --bin utterlane-updater",
        ):
            self.assertIn(command, CI)
        for module in (
            "tests.test_release_update_metadata",
            "tests.test_update_release_workflow",
            "tests.test_update_fixture_swap",
        ):
            self.assertIn(module, CI)
            self.assertIn(module, RELEASE)
        for workflow in (CI, RELEASE):
            fixture_step = self.workflow_step(workflow, "Test build scratch and Windows packaging fixtures")
            self.assertIn("UTTERLANE_UPDATER:", fixture_step)
        # Existing per-test-process gates for app/headless and iced-app stay intact.
        self.assertIn("--exact $test --test-threads=1", CI)
        self.assertIn("Ran $($tests.Count) app/headless test cases in separate processes", CI)
        self.assertIn("Ran $($tests.Count) iced-app test cases in separate processes", CI)

    def test_fixture_swap_receives_built_updater_after_build_in_ci_and_release(self):
        cases = (
            (
                "desktop-ci.yml", CI, "debug",
                "cargo build --locked --manifest-path crates/updater/Cargo.toml --bin utterlane-updater",
            ),
            (
                "desktop-release.yml", RELEASE, "release",
                "cargo build --release --locked --manifest-path crates/updater/Cargo.toml --bin utterlane-updater",
            ),
        )
        for name, workflow, profile, build_command in cases:
            with self.subTest(workflow=name):
                step = self.workflow_step(workflow, "Test build scratch and Windows packaging fixtures")
                self.assertIn("tests.test_update_fixture_swap", step)
                self.assertIn(
                    f"UTTERLANE_UPDATER: ${{{{ env.CARGO_TARGET_DIR }}}}/{profile}/utterlane-updater.exe",
                    step,
                )
                self.assertLess(
                    workflow.index(build_command),
                    workflow.index("- name: Test build scratch and Windows packaging fixtures"),
                    f"{name} must build utterlane-updater before the fixture swap test",
                )

    def test_scripts_expose_generate_manifest_and_update_metadata_options(self):
        self.assertIn('"generate"', METADATA_SCRIPT)
        self.assertIn("--update-metadata", ASSET_SCRIPT)
        self.assertIn("generate_manifest", ASSET_SCRIPT)
        self.assertNotIn("--speech-model", RELEASE)
        self.assertNotIn("--speaker-model", RELEASE)
        self.assertNotIn("--speech-model", UNIX)
        self.assertNotIn("--speaker-model", UNIX)


if __name__ == "__main__":
    unittest.main()
