# SPDX-License-Identifier: Apache-2.0
"""Focused deterministic tests for the local release entry point.

These tests never compile the Desktop application, download anything, or
modify the real release or scratch stores. They use tiny git fixtures and the
existing synthetic packaging fixture to prove preflight decisions, guard
failures, command planning and packaging reuse.
"""
from __future__ import annotations

import hashlib
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zipfile

from scripts import build_release as R
from scripts import package_unix as UNIX_PINS
from scripts import package_windows as PACKAGER
from scripts import release_update_metadata as METADATA
from scripts import windows_codec_release as CODEC
from tests.test_package_windows import Artifacts


REPOSITORY_ROOT = Path(__file__).resolve().parents[1]
COMMIT = "0123456789abcdef0123456789abcdef01234567"
SOURCE_URL = "https://example.invalid/utterlane-desktop"
VERSION = "1.2.3"
RUNTIME_NAME = f"Utterlane-Desktop-{VERSION}-windows-x64.zip"
SOURCE_NAME = f"Utterlane-Desktop-{VERSION}-linux-x64-sources.tar.gz"
ENGINE_ARCHIVE_NAME = f"Utterlane-CrispASR-{METADATA.engine_id(UNIX_PINS.CRISPASR_REVISION, UNIX_PINS.GGML_REVISION)}-windows-x64.zip"


def git(cwd: Path, *arguments: str) -> str:
    env = {
        **__import__("os").environ,
        "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
        "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
    }
    completed = subprocess.run(
        ["git", "-C", str(cwd), *arguments], check=False, capture_output=True,
        text=True, env=env,
    )
    if completed.returncode != 0:
        raise AssertionError(f"git {' '.join(arguments)} failed: {completed.stderr}")
    return completed.stdout.strip()


def commit_repo(path: Path, files: dict[str, str], message: str = "fixture") -> str:
    path.mkdir(parents=True, exist_ok=True)
    git(path, "init", "-q")
    git(path, "config", "user.email", "fixture@example.invalid")
    git(path, "config", "user.name", "Fixture")
    for relative, text in files.items():
        target = path / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")
    git(path, "add", ".")
    git(path, "-c", "commit.gpgsign=false", "commit", "-q", "-m", message)
    return git(path, "rev-parse", "HEAD")


def digest_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class Fixture:
    """Minimal clean checkout, pinned source and pinned codec archives."""

    def __init__(self, test: unittest.TestCase):
        self.temp = tempfile.TemporaryDirectory(prefix="utterlane-release-fixture-")
        test.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.checkout = self.root / "checkout"
        self.scratch = self.root / "scratch"
        self.store = self.root / "store"
        self.outputs = self.root / "outputs"
        self.inputs_root = self.root / "build-inputs"
        self.output = self.outputs / f"Utterlane-Desktop-{VERSION}-windows-x64-run"
        self.checkout.mkdir()
        git(self.checkout, "init", "-q")
        git(self.checkout, "config", "user.email", "fixture@example.invalid")
        git(self.checkout, "config", "user.name", "Fixture")
        git(self.checkout, "remote", "add", "origin", "https://example.invalid/utterlane-desktop.git")
        files = {
            "crates/desktop/Cargo.toml": f'[package]\nname = "utterlane-desktop"\nversion = "{VERSION}"\n',
            "native/release-update.json": (REPOSITORY_ROOT / "native" / "release-update.json")
            .read_text(encoding="utf-8"),
            "native/tiers/baseline.cmake": "# fixture\n",
            "native/tiers/avx2.cmake": "# fixture\n",
            "native/tiers/avx512.cmake": "# fixture\n",
            "native/crispasr-windows-icon.cmake": "# fixture\n",
            "native/speaker-stream/CMakeLists.txt": "# fixture\n",
        }
        for relative, text in files.items():
            target = self.checkout / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text, encoding="utf-8")
        git(self.checkout, "add", ".")
        git(self.checkout, "-c", "commit.gpgsign=false", "commit", "-q", "-m", "fixture")
        self.commit = git(self.checkout, "rev-parse", "HEAD")

        self.ggml_revision = commit_repo(self.root / "sub-ggml", {"CMakeLists.txt": "ggml fixture\n"})
        self.c2pa_revision = commit_repo(self.root / "sub-c2pa", {"CMakeLists.txt": "c2pa fixture\n"})
        self.crispasr = self.inputs_root / "crispasr-fixture"
        commit_repo(self.crispasr, {
            "src/nemotron3_diar.cpp": "source fixture\n",
            "LICENSE": "MIT fixture\n",
            "THIRD_PARTY_NOTICES.txt": "notices fixture\n",
        })
        # Attach the nested fixture repositories as gitlinks at the pinned commits.
        git(self.crispasr, "update-index", "--add", "--cacheinfo",
            f"160000,{self.ggml_revision},ggml")
        git(self.crispasr, "update-index", "--add", "--cacheinfo",
            f"160000,{self.c2pa_revision},third_party/c2pa-audio")
        git(self.crispasr, "-c", "commit.gpgsign=false", "commit", "-q", "-m", "gitlinks")
        shutil.copytree(self.root / "sub-ggml", self.crispasr / "ggml")
        (self.crispasr / "third_party").mkdir(exist_ok=True)
        shutil.copytree(self.root / "sub-c2pa", self.crispasr / "third_party" / "c2pa-audio")
        self.crispasr_revision = git(self.crispasr, "rev-parse", "HEAD")

        self.runtime_bytes = b"pinned runtime fixture"
        self.source_bytes = b"pinned source fixture"
        runtime = self.store / "historical" / RUNTIME_NAME
        sources = self.store / "historical" / SOURCE_NAME
        runtime.parent.mkdir(parents=True)
        runtime.write_bytes(self.runtime_bytes)
        sources.write_bytes(self.source_bytes)
        self.pin = {
            "runtime": {"url": f"https://example.invalid/{RUNTIME_NAME}", "bytes": len(self.runtime_bytes),
                        "sha256": digest_bytes(self.runtime_bytes), "root": "release"},
            "sources": {"url": f"https://example.invalid/{SOURCE_NAME}", "bytes": len(self.source_bytes),
                        "sha256": digest_bytes(self.source_bytes)},
            "payload": {},
        }
        self.pin_path = self.root / "codec-pin.json"
        self.pin_path.write_text(json.dumps(self.pin), encoding="utf-8")
        self.toolchain = {
            "python": sys.version.split()[0], "cargo": "cargo 1.100.1 fixture",
            "rustc": "rustc 1.100.1 fixture", "cmake": "cmake version fixture",
            "git": "git", "visual_studio": "C:/VS", "msvc_crt": "C:/VS/crt",
        }

    def arguments(self, **overrides):
        values = {
            "command": "plan", "platform": "windows-x64", "output": self.output,
            "scratch": self.scratch, "store": self.store, "inputs_root": self.inputs_root,
            "crispasr_source": None, "codec_runtime_zip": None, "codec_source_bundle": None,
            "source_url": None, "peak_bytes": 4 * 1024 * 1024, "reserve_bytes": 4 * 1024 * 1024,
            "jobs": 2, "variant": "fixture",
        }
        values.update(overrides)
        return SimpleNamespace(**values)

    def patched_prepare(self):
        return (
            patch.object(R, "ROOT", self.checkout),
            patch.object(R, "detect_host_platform", return_value="windows-x64"),
            patch.object(R, "check_toolchain", return_value=self.toolchain),
            patch.object(CODEC, "PIN", self.pin_path),
            patch.object(R.package_unix, "CRISPASR_REVISION", self.crispasr_revision),
            patch.object(R.package_unix, "GGML_REVISION", self.ggml_revision),
        )

    def prepare(self, **overrides):
        from contextlib import ExitStack
        with ExitStack() as stack:
            for patcher in self.patched_prepare():
                stack.enter_context(patcher)
            return R.prepare(self.arguments(**overrides))


class PreflightAndPlanTests(unittest.TestCase):
    def test_windows_plan_commands_are_pinned_locked_offline_and_read_only(self):
        fixture = Fixture(self)
        context = fixture.prepare()
        plan = R.build_plan(context)
        self.assertEqual(plan["platform"], "windows-x64")
        self.assertEqual(plan["version"], VERSION)
        self.assertEqual(plan["source_commit"], fixture.commit)
        self.assertEqual(plan["inputs"]["crispasr_source"], str(fixture.crispasr))
        self.assertEqual(Path(plan["inputs"]["codec_runtime_zip"]), fixture.store / "historical" / RUNTIME_NAME)
        self.assertEqual(Path(plan["inputs"]["codec_source_bundle"]), fixture.store / "historical" / SOURCE_NAME)
        names = [step["name"] for step in plan["steps"]]
        self.assertEqual(names[:3], ["stage-codec", "build-app", "build-speech-worker"])
        self.assertEqual(names[3], "build-updater")
        self.assertEqual(names[-2:], ["package-windows", "verify-windows-package"])
        self.assertIn("build-engine-baseline", names)
        self.assertIn("build-engine-avx2", names)
        self.assertIn("build-engine-avx512", names)
        app = next(step for step in plan["steps"] if step["name"] == "build-app")
        self.assertIn("--locked", app["cargo_arguments"])
        self.assertIn("--offline", app["cargo_arguments"])
        self.assertEqual(Path(app["wrapper_command"][2]).parts[-2:], ("scripts", "build_scratch.py"))
        self.assertIn(R.RUST_TOOLCHAIN, app["wrapper_command"])
        updater = next(step for step in plan["steps"] if step["name"] == "build-updater")
        self.assertIn("--locked", updater["cargo_arguments"])
        self.assertIn("--offline", updater["cargo_arguments"])
        self.assertIn("crates/updater/Cargo.toml", updater["cargo_arguments"])
        self.assertIn("utterlane-updater", updater["cargo_arguments"])
        package = next(step for step in plan["steps"] if step["name"] == "package-windows")
        self.assertIn("engine.json", json.dumps(plan))
        for tier in ("baseline", "avx2", "avx512"):
            step = next(step for step in plan["steps"] if step["name"] == f"build-engine-{tier}")
            self.assertIn(str(fixture.checkout / "native/tiers" / f"{tier}.cmake"), step["configure"])
            self.assertIn(f"-DUTTERLANE_CPU_TIER={tier}", step["speaker_configure"])
            self.assertIn(str(fixture.crispasr), step["configure"])
        outputs = R.expected_release_outputs(fixture.checkout, "windows-x64", VERSION, fixture.output)
        self.assertEqual(Path(plan["outputs"]["zip"]), outputs["zip"])
        self.assertEqual(Path(plan["outputs"]["receipt"]), outputs["receipt"])
        self.assertEqual(Path(plan["outputs"]["engine_archive"]), outputs["engine_archive"])
        # Planning and preflight create no scratch, output or store entries.
        self.assertFalse(fixture.scratch.exists())
        self.assertFalse(fixture.output.exists())

    def test_windows_plan_cli_prints_json_and_rejects_old_model_arguments(self):
        fixture = Fixture(self)
        import contextlib
        out, err = io.StringIO(), io.StringIO()
        with (
            patch.object(R, "ROOT", fixture.checkout),
            patch.object(R, "detect_host_platform", return_value="windows-x64"),
            patch.object(R, "check_toolchain", return_value=fixture.toolchain),
            patch.object(CODEC, "PIN", fixture.pin_path),
            patch.object(R.package_unix, "CRISPASR_REVISION", fixture.crispasr_revision),
            patch.object(R.package_unix, "GGML_REVISION", fixture.ggml_revision),
            contextlib.redirect_stdout(out), contextlib.redirect_stderr(err),
        ):
            code = R.main(["plan", "--output", str(fixture.output), "--scratch", str(fixture.scratch),
                           "--store", str(fixture.store), "--inputs-root", str(fixture.inputs_root),
                           "--peak-bytes", str(4 * 1024 * 1024), "--reserve-bytes", str(4 * 1024 * 1024)])
        self.assertEqual(code, 0, err.getvalue())
        self.assertEqual(json.loads(out.getvalue())["version"], VERSION)
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as raised:
                R.parser().parse_args(["plan", "--output", str(fixture.output), "--speech-model", "x.gguf"])
        self.assertEqual(raised.exception.code, 2)

    def test_wrong_host_is_refused_before_planning(self):
        fixture = Fixture(self)
        with (
            patch.object(R, "ROOT", fixture.checkout),
            patch.object(R, "detect_host_platform", return_value="linux-x64"),
            patch.object(R, "check_toolchain", return_value=fixture.toolchain),
            patch.object(CODEC, "PIN", fixture.pin_path),
            patch.object(R.package_unix, "CRISPASR_REVISION", fixture.crispasr_revision),
            patch.object(R.package_unix, "GGML_REVISION", fixture.ggml_revision),
        ):
            with self.assertRaises(R.PreflightError) as raised:
                R.prepare(fixture.arguments())
        self.assertIn("wrong host", "\n".join(raised.exception.problems))
        self.assertIn("windows-x64", "\n".join(raised.exception.problems))

    def test_metadata_floor_newer_than_release_is_refused(self):
        fixture = Fixture(self)
        metadata = fixture.checkout / "native" / "release-update.json"
        value = json.loads(metadata.read_text(encoding="utf-8"))
        value["engine_min_app_version"] = "2.0.0"
        metadata.write_text(json.dumps(value), encoding="utf-8")
        with self.assertRaises(R.PreflightError) as raised:
            fixture.prepare()
        self.assertIn("2.0.0", "\n".join(raised.exception.problems))

    def test_missing_and_changed_pinned_codec_inputs_are_refused(self):
        fixture = Fixture(self)
        store = fixture.root / "empty-store"
        store.mkdir()
        missing, problems = R.resolve_codec_archive(fixture.pin, store, "runtime", None)
        self.assertIsNone(missing)
        self.assertIn(RUNTIME_NAME, "\n".join(problems))
        self.assertIn(fixture.pin["runtime"]["sha256"], "\n".join(problems))
        bad = store / "changed" / RUNTIME_NAME
        bad.parent.mkdir()
        bad.write_bytes(b"x" * len(fixture.runtime_bytes))
        changed, problems = R.resolve_codec_archive(fixture.pin, store, "runtime", None)
        self.assertIsNone(changed)
        self.assertIn("SHA-256 mismatch", "\n".join(problems))
        self.assertIn(str(bad), "\n".join(problems))

    def test_missing_or_changed_pinned_crispasr_source_is_refused(self):
        fixture = Fixture(self)
        empty = fixture.root / "no-inputs"
        with patch.object(R.package_unix, "CRISPASR_REVISION", fixture.crispasr_revision):
            missing, problems = R.resolve_crispasr_source(empty, None)
        self.assertIsNone(missing)
        self.assertIn(fixture.crispasr_revision, "\n".join(problems))
        (fixture.crispasr / "src" / "nemotron3_diar.cpp").write_text("modified\n", encoding="utf-8")
        with patch.object(R.package_unix, "CRISPASR_REVISION", fixture.crispasr_revision):
            changed, problems = R.resolve_crispasr_source(fixture.inputs_root, None)
        self.assertIsNone(changed)
        self.assertIn("differ from pinned revision", "\n".join(problems))

    def test_scratch_admission_refuses_low_space(self):
        fixture = Fixture(self)
        with patch.object(R.shutil, "disk_usage", return_value=SimpleNamespace(free=1024)):
            with self.assertRaises(R.PreflightError) as raised:
                fixture.prepare()
        self.assertIn("scratch admission refused", "\n".join(raised.exception.problems))
        self.assertFalse(fixture.scratch.exists())

    def test_forbidden_weights_are_refused_as_inputs_and_package_entries(self):
        self.assertIn("model weights are never", " ".join(R.reject_model_weight_input(Path("x.gguf"), "--input")))
        fixture = Fixture(self)
        output = fixture.root / "weights"
        output.mkdir()
        (output / "models").mkdir()
        (output / "models" / "sneaky.gguf").write_bytes(b"weights")
        (output / "manifest.json").write_text(json.dumps({"files": []}), encoding="utf-8")
        with self.assertRaisesRegex(R.ReleaseError, "model weights are never packaged"):
            R.verify_no_model_weights_in_package(output)
        archive = fixture.root / "weights.zip"
        with zipfile.ZipFile(archive, "w") as handle:
            handle.writestr("Utterlane-Desktop-1.2.3-windows-x64/models/sneaky.gguf", b"weights")
        with self.assertRaisesRegex(R.ReleaseError, "model weights are never packaged"):
            R.verify_no_model_weights_in_package(output, archive)

    def test_unix_plan_dispatches_to_existing_recipes_without_claiming_windows(self):
        fixture = Fixture(self)
        unix_pin = fixture.root / "ffmpeg-unix.toml"
        unix_pin.write_text('redistribution_approved = true\nplatforms = ["linux-x64"]\n', encoding="utf-8")
        args = fixture.arguments(platform="linux-x64")
        import scripts.build_unix_release as unix_recipe
        with (
            patch.object(R, "ROOT", fixture.checkout),
            patch.object(R, "detect_host_platform", return_value="linux-x64"),
            patch.object(R, "check_toolchain", return_value=fixture.toolchain),
            patch.object(R.package_unix, "CODEC_PIN", unix_pin),
            patch.object(unix_recipe, "admit") as admit,
            patch.object(unix_recipe, "native_environment", return_value={}),
        ):
            context = R.prepare(args)
        admit.assert_called_once()
        plan = R.build_plan(context)
        self.assertEqual(plan["platform"], "linux-x64")
        names = [step["name"] for step in plan["steps"]]
        self.assertEqual(names, ["build-unix-release", "verify-unix-runtime"])
        self.assertEqual(Path(plan["steps"][0]["command"][2]).parts[-2:], ("scripts", "build_unix_release.py"))
        self.assertEqual(Path(plan["steps"][1]["command"][2]).parts[-2:], ("scripts", "verify_unix_runtime.py"))
        self.assertNotIn("package-windows", json.dumps(plan))


class BuildValidationTests(unittest.TestCase):
    def test_tier_cache_and_compiler_switch_guards(self):
        fixture = Fixture(self)
        build = fixture.root / "engine-build"
        build.mkdir()
        (build / "CMakeCache.txt").write_text(
            "\n".join(f"{key}:BOOL={value}" for key, value in R.EXPECTED_TIER_CACHE.items())
            + f"\nUTTERLANE_CPU_TIER:STRING=avx2\n", encoding="utf-8",
        )
        project = build / "ggml" / "src" / "ggml-cpu" / "ggml-cpu.vcxproj"
        project.parent.mkdir(parents=True)
        project.write_text("<ClCompile><EnableEnhancedInstructionSet>AdvancedVectorExtensions2</EnableEnhancedInstructionSet></ClCompile>",
                           encoding="utf-8")
        result = R.validate_tier_build(build, "avx2")
        self.assertEqual(result["compile_switch"], "AdvancedVectorExtensions2")
        cache = build / "CMakeCache.txt"
        cache.write_text(cache.read_text(encoding="utf-8").replace("GGML_OPENMP:BOOL=OFF", "GGML_OPENMP:BOOL=ON"),
                         encoding="utf-8")
        with self.assertRaisesRegex(R.ReleaseError, "GGML_OPENMP"):
            R.validate_tier_build(build, "avx2")
        cache.write_text(cache.read_text(encoding="utf-8").replace("GGML_OPENMP:BOOL=ON", "GGML_OPENMP:BOOL=OFF"),
                         encoding="utf-8")
        project.write_text("<ClCompile><EnableEnhancedInstructionSet>AdvancedVectorExtensions512</EnableEnhancedInstructionSet></ClCompile>",
                           encoding="utf-8")
        with self.assertRaisesRegex(R.ReleaseError, "does not enable AdvancedVectorExtensions2"):
            R.validate_tier_build(build, "avx2")
        with self.assertRaisesRegex(R.ReleaseError, "cache UTTERLANE_CPU_TIER"):
            R.validate_tier_build(build, "baseline")

    def test_stage_bundle_reads_build_info_version_from_probe_log(self):
        vectors = json.loads(
            (REPOSITORY_ROOT / "tests/fixtures/engine_version_outputs.json").read_text(encoding="utf-8")
        )
        real = next(vector for vector in vectors if vector["name"] == "real_build_info_crlf")
        with tempfile.TemporaryDirectory(prefix="utterlane-release-version-") as temp:
            logs = Path(temp)
            (logs / "smoke-engine-baseline.log").write_bytes(real["raw"].encode("utf-8"))
            self.assertEqual(R.engine_version_from_probe_log(logs), "CrispASR 0.8.61")
            (logs / "smoke-engine-baseline.log").write_text(
                "=== build info ===\n  version       : 0.8.61\n", encoding="utf-8"
            )
            with self.assertRaises(ValueError):
                R.engine_version_from_probe_log(logs)
            (logs / "smoke-engine-baseline.log").write_bytes(b"\xff")
            with self.assertRaises(ValueError):
                R.engine_version_from_probe_log(logs)
        source = (REPOSITORY_ROOT / "scripts/build_release.py").read_text(encoding="utf-8")
        self.assertIn("parse_engine_version_output", source)
        self.assertNotIn("normalize_engine_version", source)

    def test_toolchain_constant_matches_authoritative_workflow_and_pins(self):
        repository = Path(__file__).resolve().parents[1]
        workflow = (repository / ".github/workflows/desktop-release.yml").read_text(encoding="utf-8")
        self.assertIn(f'RUSTUP_TOOLCHAIN: "{R.RUST_TOOLCHAIN}"', workflow)
        self.assertIn(f"CRISPASR_REVISION: {R.package_unix.CRISPASR_REVISION}", workflow)
        self.assertIn(f"CRISPASR_GGML_REVISION: {R.package_unix.GGML_REVISION}", workflow)
        tier_file = (repository / "native/crispasr-windows-tier.cmake").read_text(encoding="utf-8")
        for key in ("GGML_NATIVE", "GGML_OPENMP", "GGML_BACKEND_DL", "GGML_CPU_KLEIDIAI",
                    "GGML_LLAMAFILE", "CRISPASR_MEL_BLAS"):
            self.assertIn(f"set({key} ", tier_file)
        for name in ("CUDA", "VULKAN", "METAL", "BLAS", "HIP", "SYCL", "MUSA", "RPC", "WEBGPU"):
            self.assertIn(name, tier_file)
            self.assertIn(f"GGML_{name}", R.EXPECTED_TIER_CACHE)

    def test_verify_windows_release_reuses_package_and_codec_verifiers(self):
        fixture = Fixture(self)
        artifacts = Artifacts(fixture.root / "artifacts")
        fixture.pin_path.write_text(json.dumps(artifacts.codec_pin), encoding="utf-8")
        output = fixture.root / "release-out"
        spec = PACKAGER.PackageSpec(
            version=VERSION, exe=artifacts.exe, codec=artifacts.codec,
            crispasr_dir=artifacts.crispasr, output_root=output,
            source_commit=COMMIT, source_url=SOURCE_URL, source_dirty=False, make_zip=True,
            updater=artifacts.updater, engine_version="CrispASR 1.2.3",
            crispasr_revision=UNIX_PINS.CRISPASR_REVISION,
            ggml_revision=UNIX_PINS.GGML_REVISION,
            update_metadata=fixture.checkout / "native" / "release-update.json",
        )
        with patch.object(CODEC, "PIN", fixture.pin_path):
            result = PACKAGER.build(spec)
        context = SimpleNamespace(
            platform="windows-x64", version=VERSION, source_commit=COMMIT, source_url=SOURCE_URL,
            pin=artifacts.codec_pin, root=fixture.checkout,
        )
        run = SimpleNamespace(target=fixture.root / "verify-scratch", logs=fixture.root / "verify-logs")
        run.logs.mkdir(parents=True)
        calls = []
        def record_run(name, command, *, log_name):
            calls.append((name, [str(part) for part in command], log_name))
            (run.logs / f"{log_name}.log").write_text("ok\n", encoding="utf-8")
            return None
        run.run_command = record_run
        verification = R.verify_windows_release(context, run, spec, result)
        self.assertEqual(verification["zip_sha256"], result.zip_sha256)
        self.assertEqual(verification["file_count"], result.file_count)
        self.assertEqual(verification["engine_archive_sha256"], result.engine_archive_sha256)
        self.assertEqual(verification["engine_identity"]["engine_id"], METADATA.engine_id(UNIX_PINS.CRISPASR_REVISION, UNIX_PINS.GGML_REVISION))
        self.assertEqual(verification["verifications"]["engine_archive"], "passed")
        self.assertEqual(verification["verifications"]["engine_identity"], "passed")
        self.assertEqual(calls[0][0], "verify-codec-protocol")
        self.assertTrue(calls[0][1][-1].endswith("Utterlane-Desktop-1.2.3-windows-x64\\utterlane-audio-codec.exe")
                        or calls[0][1][-1].endswith("Utterlane-Desktop-1.2.3-windows-x64/utterlane-audio-codec.exe"))
        # The extracted ZIP is verified with the existing package and codec verifiers.
        self.assertTrue((Path(verification["extracted"]) / "manifest.json").is_file())
        self.assertEqual((Path(verification["extracted"]) / "utterlane.exe").read_bytes(), artifacts.exe.read_bytes())
        self.assertTrue((Path(verification["extracted"]) / "utterlane-updater.exe").is_file())
        self.assertTrue((Path(verification["extracted"]) / "engine.json").is_file())
        self.assertTrue(Path(verification["engine_archive"]).is_file())

    def test_verify_windows_release_refuses_planted_weight_in_zip(self):
        fixture = Fixture(self)
        package = fixture.root / "package"
        package.mkdir()
        (package / "manifest.json").write_text(json.dumps({
            "files": [{"path": "models/x.gguf", "bytes": 1, "sha256": "0" * 64}],
        }), encoding="utf-8")
        archive = fixture.root / "release.zip"
        with zipfile.ZipFile(archive, "w") as handle:
            handle.writestr("Utterlane-Desktop-1.2.3-windows-x64/models/x.gguf", b"x")
        with self.assertRaisesRegex(R.ReleaseError, "model weights"):
            R.verify_no_model_weights_in_package(package, archive)

    def test_zip_extraction_rejects_drive_paths_outside_entries_and_case_collisions(self):
        fixture = Fixture(self)
        for index, names in enumerate((
            ["Utterlane-Desktop-1.2.3-windows-x64/C:/escape.txt"],
            ["outside/file.txt"],
            ["Utterlane-Desktop-1.2.3-windows-x64/a", "Utterlane-Desktop-1.2.3-windows-x64/A"],
            ["Utterlane-Desktop-1.2.3-windows-x64/./alias.txt"],
        )):
            archive = fixture.root / f"unsafe-{index}.zip"
            with zipfile.ZipFile(archive, "w") as handle:
                for name in names:
                    handle.writestr(name, b"x")
            destination = fixture.root / f"extract-{index}"
            with self.assertRaisesRegex(R.ReleaseError, "unsafe ZIP entry|outside release folder|duplicate or case-colliding"):
                R.extract_verified_zip(archive, destination, "Utterlane-Desktop-1.2.3-windows-x64")
            self.assertFalse((fixture.root / "escape.txt").exists())

    def test_release_lane_keeps_exit_unset_and_preserves_historical_peak(self):
        fixture = Fixture(self)
        context = fixture.prepare()
        lane_dir = context.scratch / "lanes" / context.scratch_lane
        lane_dir.mkdir(parents=True)
        historical = 20 * 1024**3
        (lane_dir / "peak.json").write_text(json.dumps({"peak_budget_bytes": historical}), encoding="utf-8")
        run = R.ReleaseRun(context)
        with patch.object(R.shutil, "disk_usage", return_value=SimpleNamespace(free=100 * 1024**3)):
            run.allocate()
            receipt = json.loads(run.receipt.read_text(encoding="utf-8"))
            self.assertIsNone(receipt["runs"][-1]["exit_code"])
            run.run_command("fixture-command", [sys.executable, "-c", "print('ok')"], log_name="fixture")
            self.assertIsNone(json.loads(run.receipt.read_text(encoding="utf-8"))["runs"][-1]["exit_code"])
            run.run_command(
                "fixture-env", [sys.executable, "-c", "import os; print(os.environ.get('TMP', ''))"],
                log_name="fixture-env",
                env={"TMP": "ambient", "TEMP": "ambient", "TMPDIR": "ambient"},
            )
            self.assertIn(str(run.target / ".batch-tmp"), (run.logs / "fixture-env.log").read_text(encoding="utf-8"))
            run.finish(status="unresolved", reason="fixture failure")
        receipt = json.loads(run.receipt.read_text(encoding="utf-8"))
        self.assertEqual(receipt["status"], "unresolved")
        self.assertEqual(receipt["runs"][-1]["exit_code"], 1)
        self.assertEqual(receipt["steps"][0]["exit_code"], 0)
        self.assertGreaterEqual(json.loads((lane_dir / "peak.json").read_text())["peak_budget_bytes"], historical)


def package_windows_digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


if __name__ == "__main__":
    unittest.main()
