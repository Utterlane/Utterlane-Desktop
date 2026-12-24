# SPDX-License-Identifier: Apache-2.0
"""Fixture tests; no Cargo compilation or existing build directories are used."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
try:
    import build_scratch
except ModuleNotFoundError:
    build_scratch = None


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


FIXTURE_FREE = 128 * 1024 * 1024
FIXTURE_DRAW = 1024 * 1024


def fixture_disk_usage(path):
    free = FIXTURE_FREE - FIXTURE_DRAW if (path / "fixture.exe").exists() else FIXTURE_FREE
    return SimpleNamespace(free=free)


class BatchTests(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory(prefix="utterlane-scratch-fixture-")
        self.addCleanup(workspace.cleanup)
        self.root = Path(workspace.name).resolve()
        self.checkout = self.root / "source checkout"
        self.checkout.mkdir()
        self.scratch = self.root / "project scratch"
        self.store = self.root / "release store"
        self.git("init", "--quiet")
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "-c", "commit.gpgsign=false", "-c", "core.hooksPath=" + str(self.root / "no-hooks"),
                 "commit", "--allow-empty", "--quiet", "-m", "fixture")
        self.assertIsNotNone(build_scratch, "the build-scratch entry point has not been implemented")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.checkout, check=True, capture_output=True)

    def call(self, *args, cwd=None, version="fixture 1", expect=0):
        out, err = io.StringIO(), io.StringIO()
        cargo = [sys.executable, "-B", str(Path(__file__).resolve()), "fixture-cargo"]
        # Live dry-run checks cover the OS query; simulated free space keeps shared-volume activity out of the assertions.
        with patch.object(build_scratch, "cargo_tools", return_value=(cargo, version)), \
                patch.object(build_scratch.shutil, "disk_usage", side_effect=fixture_disk_usage), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = build_scratch.main([
                "--scratch", str(self.scratch), "--store", str(self.store), *args
            ], cwd=cwd or self.checkout)
        self.assertEqual(code, expect, out.getvalue() + err.getvalue())
        return json.loads(out.getvalue()) if out.getvalue() else None

    def start(self, *options, features="qa-hud"):
        return self.call("run", "--peak-bytes", "4096", "--reserve-bytes", "4096",
                         *options, "--", "build", "--release", "--features", features)

    def close(self, batch, *options, expect=0):
        return self.call("close", batch["receipt"], *options, expect=expect)

    def test_refuses_scratch_and_store_at_filesystem_root(self):
        root = Path(self.root.anchor)
        for scratch, store in ((root / "lr-scratch-refused", self.store),
                               (self.scratch, root / "lr-store-refused")):
            with self.assertRaisesRegex(build_scratch.Refused, "filesystem root"):
                build_scratch.BuildStorage(self.checkout, scratch, store)

    def test_admission_refuses_before_creating_scratch_and_lane_writes_stay_external(self):
        denied = self.call("run", "--peak-bytes", "4096", "--reserve-bytes", str(FIXTURE_FREE - 4095),
                           "--", "build", expect=1)
        self.assertFalse(denied["admitted"])
        self.assertEqual(denied["required_free_bytes"], FIXTURE_FREE + 1)
        self.assertFalse(self.scratch.exists())

        batch = self.call("run", "--peak-bytes", "4096", "--reserve-bytes", str(FIXTURE_FREE - 4096),
                          "--", "build", "--release", "--features", "qa-hud")
        target = Path(batch["target"])
        child = json.loads((target / "invocation.json").read_text(encoding="utf-8"))
        self.assertEqual(child["args"], ["build", "--locked", "--offline", "--release", "--features", "qa-hud"])
        self.assertEqual(Path(child["target"]), target)
        self.assertEqual(Path(child["build_dir"]), target)
        self.assertEqual(Path(child["temp"]).parent, target)
        self.assertFalse((self.checkout / "target").exists())
        self.assertEqual(batch["baseline_free_bytes"], FIXTURE_FREE)
        self.assertEqual(batch["minimum_free_bytes"], FIXTURE_FREE - FIXTURE_DRAW)
        self.assertEqual(batch["observed_peak_bytes"], FIXTURE_DRAW)
        self.assertEqual(self.close(batch, "--confirm-safe")["status"], "clean")

    def test_lane_identity_separates_checkout_toolchain_and_features(self):
        other = self.root / "other worktree"
        self.git("worktree", "add", "--detach", "--quiet", str(other))
        flags = ("run", "--dry-run", "--peak-bytes", "4096", "--reserve-bytes", "4096", "--", "build")
        original = self.call(*flags)
        self.assertEqual(original["lane"], self.call(*flags)["lane"])
        for separate in (self.call(*flags, cwd=other), self.call(*flags, version="fixture 2"),
                         self.call(*flags, "--features", "qa-hud")):
            self.assertNotEqual(original["lane"], separate["lane"])
        self.assertFalse(self.scratch.exists())

    def test_release_and_receipt_are_exact_and_survive_target_close(self):
        batch = self.start()
        source = Path(batch["target"]) / "fixture.exe"
        acceptance = Path(batch["target"]) / "qa.txt"
        acceptance.write_bytes(b"accepted\r\n")
        flags = ("promote", "1.2.3", "windows-x64", str(source), str(acceptance), "--sha256")
        self.call(*flags, "0" * 64, expect=1)
        self.assertFalse(self.store.exists())
        release = self.call(*flags, digest(source))
        promoted = Path(release["executable"])
        evidence = Path(release["acceptance_receipt"])
        self.assertEqual(promoted.read_bytes(), source.read_bytes())
        self.assertEqual(evidence.read_bytes(), b"accepted\r\n")
        self.assertEqual(release, self.call(*flags, digest(source)))
        self.assertEqual(release["sha256"], digest(promoted))
        self.assertEqual(release["acceptance_sha256"], digest(evidence))
        source_bytes = source.read_bytes()
        leaf = self.close(batch, "--confirm-safe")
        self.assertEqual(leaf["status"], "clean")
        self.assertFalse(Path(batch["target"]).exists())
        self.assertEqual(promoted.read_bytes(), source_bytes)
        self.assertEqual(evidence.read_bytes(), b"accepted\r\n")
        self.assertEqual(json.loads(Path(batch["receipt"]).read_text(encoding="utf-8"))["status"], "clean")

    def test_close_rejects_rewritten_acceptance_and_promotion_receipts(self):
        batch = self.start()
        source = Path(batch["target"]) / "fixture.exe"
        acceptance = Path(batch["target"]) / "qa.txt"
        acceptance.write_bytes(b"accepted\n")
        release = self.call("promote", "1.2.3", "windows-x64", str(source), str(acceptance),
                            "--sha256", digest(source))
        retained = Path(release["acceptance_receipt"])
        promotion = Path(release["receipt"])
        original_promotion = promotion.read_bytes()
        retained.write_bytes(b"rewritten")
        release["acceptance_sha256"] = digest(retained)
        promotion.write_text(json.dumps(release), encoding="utf-8")
        self.assertEqual(self.close(batch, "--confirm-safe", expect=1)["status"], "unresolved")
        self.assertTrue(source.exists())
        retained.write_bytes(b"accepted\n")
        promotion.write_bytes(original_promotion)
        self.assertEqual(self.close(batch, "--confirm-safe")["status"], "clean")

    def test_external_promotion_requires_original_receipt_digest(self):
        batch = self.start()
        binary, evidence = self.root / "candidate.exe", self.root / "acceptance.txt"
        binary.write_bytes(b"accepted external executable")
        evidence.write_bytes(b"external QA")
        release = self.call("promote", "1.2.3", "windows-x64", str(binary), str(evidence),
                            "--sha256", digest(binary))
        receipt = Path(release["receipt"])
        self.assertEqual(release["receipt_sha256"], digest(receipt))
        result = self.close(batch, "--release", str(receipt), "0" * 64, "--confirm-safe", expect=1)
        self.assertEqual(result["status"], "unresolved")
        self.assertTrue(Path(batch["target"]).exists())
        self.assertEqual(self.close(batch, "--release", str(receipt), digest(receipt),
                                    "--confirm-safe")["status"], "clean")

    def test_close_preserves_path_pins_and_requires_consumer_clearance(self):
        batch = self.start()
        target = Path(batch["target"])
        binary = target / "fixture.exe"
        self.assertEqual(self.close(batch, expect=1)["status"], "unresolved")
        self.assertTrue(binary.exists())
        held = self.close(batch, "--keep", "active QA uses original path", "--pin", str(binary), digest(binary))
        self.assertEqual(held["status"], "retained intentionally")
        self.assertEqual(self.close(batch, "--confirm-safe", expect=1)["status"], "unresolved")
        self.assertTrue(binary.exists())

    def test_close_refuses_tampered_pins_and_nested_git_metadata(self):
        batch = self.start()
        target = Path(batch["target"])
        pin = self.root / "evidence.txt"
        pin.write_bytes(b"evidence")
        expected = digest(pin)
        self.assertEqual(self.close(batch, "--pin", str(pin), expected, "--keep", "more QA")["status"],
                         "retained intentionally")
        pin.write_bytes(b"new")
        self.assertEqual(self.close(batch, "--confirm-safe", expect=1)["status"], "unresolved")
        pin.write_bytes(b"evidence")
        nested = target / "source checkout"
        nested.mkdir()
        (nested / ".git").write_text("gitdir: unknown", encoding="utf-8")
        self.assertEqual(self.close(batch, "--confirm-safe", expect=1)["status"], "unresolved")
        self.assertTrue((nested / ".git").exists())

    def test_warm_repeat_requires_an_idle_retained_target_and_cannot_lower_peak(self):
        batch = self.start()
        self.call("run", "--resume", batch["receipt"], "--confirm-safe", "--reserve-bytes", "4096",
                  "--", "build", "--release", "--features", "qa-hud", expect=1)
        self.close(batch, "--keep", "another build in this checkout")
        resumed = self.call("run", "--resume", batch["receipt"], "--confirm-safe", "--reserve-bytes", "4096",
                            "--", "build", "--release", "--features", "qa-hud")
        self.assertEqual(batch["target"], resumed["target"])
        self.assertEqual(batch["receipt"], resumed["receipt"])
        self.assertGreaterEqual(resumed["peak_budget_bytes"], batch["peak_budget_bytes"])
        self.assertEqual(self.close(resumed, "--confirm-safe")["status"], "clean")

    def test_close_refuses_replaced_root_and_cargo_output_overrides(self):
        batch = self.start()
        target = Path(batch["target"])
        target.rename(target.with_name("moved-fixture-target"))
        target.mkdir()
        (target / "do-not-remove").touch()
        self.assertEqual(self.close(batch, "--confirm-safe", expect=1)["status"], "unresolved")
        self.assertTrue((target / "do-not-remove").exists())
        self.call("run", "--peak-bytes", "1", "--reserve-bytes", "1", "--", "build",
                  "--target-dir", str(self.checkout / "target"), expect=1)
        self.assertFalse((self.checkout / "target").exists())

    def test_close_never_deletes_a_replacement_after_writing_removal_intent(self):
        batch = self.start()
        target = Path(batch["target"])
        rename = type(target).rename

        def substitute_at_rename(path, destination):
            if path == target:
                rename(target, target.with_name("original-fixture-target"))
                target.mkdir()
                (target / "replacement-sentinel").touch()
            return rename(path, destination)

        with patch.object(type(target), "rename", substitute_at_rename):
            result = self.close(batch, "--confirm-safe", expect=1)
        self.assertEqual(result["status"], "unresolved")
        self.assertTrue((Path(result["quarantine"]) / "target" / "replacement-sentinel").exists())
        self.assertTrue((target.with_name("original-fixture-target") / "fixture.exe").exists())

    def test_interrupted_target_creation_has_an_unresolved_registration(self):
        mkdir = type(self.scratch).mkdir

        def interrupt_after_allocation(path, *args, **kwargs):
            result = mkdir(path, *args, **kwargs)
            if path.parent.parent == self.scratch / "lanes":
                raise OSError("fixture stopped immediately after target allocation")
            return result

        with patch.object(type(self.scratch), "mkdir", interrupt_after_allocation):
            self.call("run", "--peak-bytes", "4096", "--reserve-bytes", "4096", "--", "build", expect=1)
        receipts = list(self.scratch.glob("lanes/*/*.json"))
        self.assertEqual(len(receipts), 1)
        batch = json.loads(receipts[0].read_text(encoding="utf-8"))
        self.assertEqual(batch["status"], "unresolved")
        self.assertTrue(Path(batch["target"]).exists())
        self.assertEqual(self.close(batch, "--confirm-safe", expect=1)["status"], "unresolved")
        self.assertTrue(Path(batch["target"]).exists())

    def test_bare_repository_blocks_close_and_redirect_blocks_warm_resume(self):
        batch = self.start()
        target = Path(batch["target"])
        subprocess.run(["git", "init", "--bare", "--quiet", str(target / "bare")],
                       check=True, capture_output=True)
        self.assertEqual(self.close(batch, "--confirm-safe", expect=1)["status"], "unresolved")
        self.assertTrue((target / "bare" / "HEAD").exists())

        batch = self.start()
        target = Path(batch["target"])
        self.close(batch, "--keep", "warm test target")
        outside = self.root / "outside"
        outside.mkdir()
        if os.name == "nt":
            subprocess.run(["cmd", "/d", "/c", "mklink", "/J", str(target / "release"), str(outside)],
                           check=True, capture_output=True)
        else:
            (target / "release").symlink_to(outside, target_is_directory=True)
        self.call("run", "--resume", batch["receipt"], "--confirm-safe", "--reserve-bytes", "4096",
                  "--", "build", "--release", "--features", "qa-hud", expect=1)
        self.assertFalse(list(outside.iterdir()))

    def test_cargo_config_changes_select_a_new_lane(self):
        flags = ("run", "--dry-run", "--peak-bytes", "4096", "--reserve-bytes", "4096", "--", "build")
        first = self.call(*flags)
        config = self.checkout / ".cargo" / "config.toml"
        config.parent.mkdir()
        config.write_text('[build]\ntarget = "x86_64-pc-windows-msvc"\n', encoding="utf-8")
        self.assertNotEqual(first["lane"], self.call(*flags)["lane"])


def fixture_cargo():
    target = Path(os.environ["CARGO_TARGET_DIR"])
    (target / "fixture.exe").write_bytes(b"synthetic release bytes\x00\xff" * 8192)
    (target / "invocation.json").write_text(json.dumps({
        "args": sys.argv[2:], "target": str(target),
        "build_dir": os.environ["CARGO_BUILD_BUILD_DIR"], "temp": os.environ["TMPDIR"],
    }), encoding="utf-8")


if __name__ == "__main__":
    if sys.argv[1:2] == ["fixture-cargo"]:
        fixture_cargo()
    else:
        unittest.main(verbosity=2)
