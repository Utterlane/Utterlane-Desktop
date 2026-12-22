# SPDX-License-Identifier: Apache-2.0
"""Real Windows bulletproof-helper swap and rollback fixture test.

The native swap is only meaningful on Windows, and it needs a built
`utterlane-updater.exe` supplied through UTTERLANE_UPDATER. Without that
environment the documented deferred path is reported as a skip.
"""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
import zipfile


UPDATER = os.environ.get("UTTERLANE_UPDATER")
OLD_VERSION = "0.51.0"
NEW_VERSION = "0.52.0"


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


@unittest.skipUnless(
    sys.platform == "win32" and UPDATER,
    "requires Windows and UTTERLANE_UPDATER pointing at the built utterlane-updater.exe",
)
class UpdateFixtureSwapTests(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory(prefix="utterlane-update-swap-")
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name).resolve()
        self.helper = Path(UPDATER).resolve()
        self.assertTrue(self.helper.is_file(), f"UTTERLANE_UPDATER is not a file: {self.helper}")
        self.old_app = self.compile_fixture(
            "old-app",
            r"""
fn main() {
    let marker_dir = std::env::args().nth(1).expect("marker dir");
    let args: Vec<String> = std::env::args().skip(2).collect();
    std::fs::create_dir_all(&marker_dir).unwrap();
    std::fs::write(std::path::Path::new(&marker_dir).join("old-launched.txt"), b"old").unwrap();
    std::fs::write(
        std::path::Path::new(&marker_dir).join("old-args.txt"),
        args.join("|").as_bytes(),
    )
    .unwrap();
}
""",
        )
        self.new_app = self.compile_fixture(
            "new-app",
            r"""
fn main() {
    let marker_dir = std::env::args().nth(1).expect("marker dir");
    let args: Vec<String> = std::env::args().skip(2).collect();
    std::fs::create_dir_all(&marker_dir).unwrap();
    std::fs::write(std::path::Path::new(&marker_dir).join("new-launched.txt"), b"new").unwrap();
    std::fs::write(
        std::path::Path::new(&marker_dir).join("new-args.txt"),
        args.join("|").as_bytes(),
    )
    .unwrap();
    if let Ok(handshake) = std::env::var("UTTERLANE_UPDATE_HANDSHAKE") {
        std::fs::write(handshake, b"ready").unwrap();
    }
}
""",
        )
        self.failing_app = self.compile_fixture(
            "failing-app",
            r"""
fn main() {
    let marker_dir = std::env::args().nth(1).expect("marker dir");
    std::fs::create_dir_all(&marker_dir).unwrap();
    std::fs::write(std::path::Path::new(&marker_dir).join("failed-new-launched.txt"), b"new").unwrap();
    std::process::exit(3);
}
""",
        )

    def compile_fixture(self, name: str, source: str) -> bytes:
        rustc = shutil.which("rustc")
        self.assertIsNotNone(rustc, "rustc is required to compile fixture executables")
        source_path = self.root / f"{name}.rs"
        source_path.write_text(source, encoding="utf-8")
        executable = self.root / f"{name}.exe"
        result = subprocess.run(
            [rustc, "--edition=2024", "-C", "debuginfo=0", str(source_path), "-o", str(executable)],
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return executable.read_bytes()

    def build_release_archive(self, new_executable: bytes) -> bytes:
        archive_root = f"Utterlane-Desktop-{NEW_VERSION}-windows-x64"
        files = {
            "utterlane.exe": new_executable,
            "utterlane-updater.exe": self.helper.read_bytes(),
            "engine.json": json.dumps({
                "schema": 1, "engine_id": "fixture-engine", "version": "CrispASR fixture",
                "platform": "windows-x64",
            }).encode(),
        }
        manifest = {
            "schema": 1,
            "version": NEW_VERSION,
            "platform": "windows-x64",
            "files": [
                {"path": name, "bytes": len(data), "sha256": sha256(data)}
                for name, data in sorted(files.items())
            ],
        }
        files["manifest.json"] = json.dumps(manifest).encode()
        archive = self.root / f"{archive_root}.zip"
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
            for name, data in sorted(files.items()):
                bundle.writestr(f"{archive_root}/{name}", data)
        return archive.read_bytes()

    def make_fixture(self, new_executable: bytes, name: str):
        case = self.root / name
        case.mkdir()
        archive = case / f"Utterlane-Desktop-{NEW_VERSION}-windows-x64.zip"
        archive.write_bytes(self.build_release_archive(new_executable))
        extracted = case / "release-extract"
        with zipfile.ZipFile(archive) as bundle:
            bundle.extractall(extracted)
        release_root = extracted / f"Utterlane-Desktop-{NEW_VERSION}-windows-x64"
        apps = case / "apps"
        apps.mkdir()
        install_root = apps / f"Utterlane-Desktop-{OLD_VERSION}-windows-x64"
        install_root.mkdir()
        (install_root / "utterlane.exe").write_bytes(self.old_app)
        (install_root / "utterlane-updater.exe").write_bytes(self.helper.read_bytes())
        (install_root / "engine.json").write_bytes(b'{"schema":1,"old":true}')
        (install_root / "manifest.json").write_bytes(b'{"schema":1,"old":true}')
        old_install = {}
        for path in sorted(install_root.rglob("*")):
            if path.is_file():
                old_install[path.relative_to(install_root).as_posix()] = path.read_bytes()
        staged_root = apps / "staged-payload"
        shutil.copytree(release_root, staged_root)
        staged_install = {}
        for path in sorted(staged_root.rglob("*")):
            if path.is_file():
                staged_install[path.relative_to(staged_root).as_posix()] = path.read_bytes()
        app_data = case / "app-data"
        updates = app_data / "updates"
        updates.mkdir(parents=True)
        user_data = app_data / "user-data.json"
        user_data.write_bytes(b"private user data must survive")
        sentinel = case / "sentinel"
        sentinel.mkdir()
        (sentinel / "keep.txt").write_bytes(b"untouched")
        markers = case / "markers"
        backup_root = apps / f".utterlane-backup-{name}"
        handshake = updates / f"handshake-{name}.marker"
        result = updates / "result.json"
        launch_args = [str(markers), "--fixture-arg", "value with spaces"]
        return {
            "case": case,
            "apps": apps,
            "install_root": install_root,
            "staged_root": staged_root,
            "backup_root": backup_root,
            "app_data": app_data,
            "user_data": user_data,
            "sentinel": sentinel,
            "markers": markers,
            "handshake": handshake,
            "result": result,
            "launch_args": launch_args,
            "old_install": old_install,
            "staged_install": staged_install,
            "new_executable": new_executable,
        }

    def run_helper(self, fixture):
        parent = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(0.5)"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        command = [
            str(self.helper),
            "--wait-pid", str(parent.pid),
            "--install-root", str(fixture["install_root"]),
            "--staged-root", str(fixture["staged_root"]),
            "--backup-root", str(fixture["backup_root"]),
            "--executable-rel", "utterlane.exe",
            "--handshake", str(fixture["handshake"]),
            "--result", str(fixture["result"]),
            "--from-version", OLD_VERSION,
            "--to-version", NEW_VERSION,
            "--parent-timeout-ms", "10000",
            "--startup-timeout-ms", "5000",
            "--backup-grace-ms", "150",
        ]
        for argument in fixture["launch_args"]:
            command.extend(("--launch-arg", argument))
        result = subprocess.run(
            command, capture_output=True, text=True, timeout=30,
        )
        parent.wait(timeout=15)
        self.assertIn(result.returncode, (0, 1), f"stdout={result.stdout}\nstderr={result.stderr}")
        return result

    def wait_for(self, path: Path, timeout: float = 5.0) -> Path:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if path.exists():
                return path
            time.sleep(0.05)
        self.fail(f"fixture marker was not written: {path}")

    def assert_no_backup_or_outside_changes(self, fixture, *, staged_remains: bool):
        apps = fixture["apps"]
        self.assertFalse(fixture["backup_root"].exists(), "backup directory was not cleaned up")
        names = sorted(path.name for path in apps.iterdir())
        expected = [fixture["install_root"].name]
        if staged_remains:
            expected.append("staged-payload")
        # The install folder must remain at its original path in both outcomes.
        self.assertEqual(names, sorted(expected))
        self.assertEqual((fixture["sentinel"] / "keep.txt").read_bytes(), b"untouched")
        self.assertEqual(fixture["user_data"].read_bytes(), b"private user data must survive")
        # All helper-created artifacts stay under the temporary fixture root.
        for path in (fixture["install_root"], fixture["result"], fixture["handshake"], fixture["markers"]):
            self.assertTrue(path.is_relative_to(self.root), f"helper path escaped temp root: {path}")

    def test_real_helper_swaps_install_relaunches_new_app_and_cleans_backup(self):
        fixture = self.make_fixture(self.new_app, "success")
        result = self.run_helper(fixture)
        self.assertEqual(result.returncode, 0, f"stdout={result.stdout}\nstderr={result.stderr}")
        self.wait_for(fixture["markers"] / "new-launched.txt")
        self.assertEqual((fixture["markers"] / "new-args.txt").read_text(encoding="utf-8"),
                         "--fixture-arg|value with spaces")
        self.assertFalse((fixture["markers"] / "old-launched.txt").exists())
        self.assertEqual(
            (fixture["install_root"] / "utterlane.exe").read_bytes(),
            fixture["new_executable"],
        )
        installed = {
            path.relative_to(fixture["install_root"]).as_posix(): path.read_bytes()
            for path in fixture["install_root"].rglob("*") if path.is_file()
        }
        self.assertEqual(installed, fixture["staged_install"])
        self.assertEqual(
            json.loads(fixture["result"].read_text(encoding="utf-8")),
            {
                "schema": 1, "outcome": "updated", "reason": "success",
                "from_version": OLD_VERSION, "to_version": NEW_VERSION,
            },
        )
        self.assert_no_backup_or_outside_changes(fixture, staged_remains=False)
        self.assertFalse(fixture["staged_root"].exists(), "staged payload should have become the install")

    def test_real_helper_rolls_back_failed_start_restores_old_install_and_relaunches_old_app(self):
        fixture = self.make_fixture(self.failing_app, "failure")
        result = self.run_helper(fixture)
        self.assertEqual(result.returncode, 1, f"stdout={result.stdout}\nstderr={result.stderr}")
        self.wait_for(fixture["markers"] / "old-launched.txt")
        self.assertEqual((fixture["markers"] / "old-args.txt").read_text(encoding="utf-8"),
                         "--fixture-arg|value with spaces")
        restored = {
            path.relative_to(fixture["install_root"]).as_posix(): path.read_bytes()
            for path in fixture["install_root"].rglob("*") if path.is_file()
        }
        self.assertEqual(restored, fixture["old_install"], "old installation was not restored byte-for-byte")
        self.assertTrue(fixture["staged_root"].is_dir(), "new payload should be returned to staging")
        self.assertEqual(
            (fixture["staged_root"] / "utterlane.exe").read_bytes(),
            fixture["new_executable"],
        )
        self.assertEqual(
            json.loads(fixture["result"].read_text(encoding="utf-8")),
            {
                "schema": 1, "outcome": "rolled_back", "reason": "startup_exited",
                "from_version": OLD_VERSION, "to_version": NEW_VERSION,
            },
        )
        self.assert_no_backup_or_outside_changes(fixture, staged_remains=True)

    def test_real_helper_locked_install_file_rolls_back_and_preserves_original_data(self):
        fixture = self.make_fixture(self.new_app, "locked-file")
        locked_file = fixture["install_root"] / "manifest.json"
        with locked_file.open("rb") as handle:
            self.assertEqual(handle.read(), b'{"schema":1,"old":true}')
            result = self.run_helper(fixture)
        self.assertEqual(result.returncode, 1, f"stdout={result.stdout}\nstderr={result.stderr}")
        self.wait_for(fixture["markers"] / "old-launched.txt")
        self.wait_for(fixture["markers"] / "old-args.txt")
        self.assertEqual(
            (fixture["markers"] / "old-args.txt").read_text(encoding="utf-8"),
            "--fixture-arg|value with spaces",
        )
        self.assertEqual((fixture["markers"] / "old-launched.txt").read_bytes(), b"old")
        self.assertFalse((fixture["markers"] / "new-launched.txt").exists())
        self.assertFalse(fixture["handshake"].exists(), "new-app handshake must not appear after rollback")
        restored = {
            path.relative_to(fixture["install_root"]).as_posix(): path.read_bytes()
            for path in fixture["install_root"].rglob("*") if path.is_file()
        }
        self.assertEqual(restored, fixture["old_install"], "old installation was not preserved byte-for-byte")
        staged = {
            path.relative_to(fixture["staged_root"]).as_posix(): path.read_bytes()
            for path in fixture["staged_root"].rglob("*") if path.is_file()
        }
        self.assertEqual(staged, fixture["staged_install"], "staged payload changed during locked-file rollback")
        self.assertEqual(
            json.loads(fixture["result"].read_text(encoding="utf-8")),
            {
                "schema": 1, "outcome": "rolled_back", "reason": "rename_failed",
                "from_version": OLD_VERSION, "to_version": NEW_VERSION,
            },
        )
        self.assert_no_backup_or_outside_changes(fixture, staged_remains=True)
        for path in (fixture["install_root"], fixture["backup_root"], fixture["staged_root"]):
            self.assertTrue(path.is_relative_to(self.root), f"helper path escaped temp root: {path}")


if __name__ == "__main__":
    unittest.main()
