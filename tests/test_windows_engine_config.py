# SPDX-License-Identifier: Apache-2.0
"""Deterministic checks for the Windows CrispASR engine build configuration."""
from __future__ import annotations

import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "desktop-release.yml"
TIERS = ("baseline", "avx2", "avx512")
TRUTHY = {"ON", "TRUE", "YES", "Y", "1"}
EXPECTED_CPU_OPTIONS = {
    "GGML_NATIVE": False,
    "GGML_OPENMP": False,
    "CMAKE_DISABLE_FIND_PACKAGE_OpenMP": True,
    "GGML_BACKEND_DL": False,
    "GGML_CPU_KLEIDIAI": False,
    "GGML_LLAMAFILE": True,
    "CRISPASR_MEL_BLAS": False,
}
EXPECTED_DISABLED_ACCELERATORS = ("CUDA", "VULKAN", "METAL", "BLAS", "HIP", "SYCL", "MUSA", "RPC", "WEBGPU")


def parse_cache(text: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for line in text.splitlines():
        match = re.match(r"^([^:#=]+):[^=]+=(.*)$", line)
        if match:
            values[match.group(1)] = match.group(2)
    return values


def configure_tier_preload(tier: str) -> dict[str, str]:
    cmake = shutil.which("cmake")
    if not cmake:
        raise AssertionError("cmake is required to validate the Windows engine tier configuration")
    with tempfile.TemporaryDirectory(prefix="utterlane-tier-config-") as temporary:
        source = Path(temporary) / "source"
        build = Path(temporary) / "build"
        source.mkdir()
        (source / "CMakeLists.txt").write_text(
            "cmake_minimum_required(VERSION 3.19)\n"
            "project(utterlane_engine_tier_probe LANGUAGES NONE)\n",
            encoding="utf-8",
        )
        result = subprocess.run(
            [cmake, "-C", str(ROOT / "native" / "tiers" / f"{tier}.cmake"), "-S", str(source), "-B", str(build)],
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            raise AssertionError(f"{tier} tier preload configure failed:\n{result.stdout}\n{result.stderr}")
        return parse_cache((build / "CMakeCache.txt").read_text(encoding="utf-8"))


class WindowsEngineConfigTests(unittest.TestCase):
    def test_tier_preloads_pin_windows_cpu_engine_options(self) -> None:
        expected = dict(EXPECTED_CPU_OPTIONS)
        expected.update({f"GGML_{name}": False for name in EXPECTED_DISABLED_ACCELERATORS})
        for tier in TIERS:
            with self.subTest(tier=tier):
                cache = configure_tier_preload(tier)
                self.assertEqual(cache.get("UTTERLANE_CPU_TIER"), tier)
                for key, wanted in expected.items():
                    self.assertIn(key, cache, f"{tier} tier preload must pin {key}")
                    actual = cache[key].upper() in TRUTHY
                    self.assertEqual(actual, wanted, f"{tier} {key} is {cache[key]!r}, expected {wanted}")

    def test_release_workflow_has_no_openmp_runtime_staging(self) -> None:
        workflow = WORKFLOW.read_text(encoding="utf-8")
        self.assertIn("Microsoft.VC*.CRT", workflow)
        self.assertFalse("vcomp140.dll" in workflow.lower(), "release workflow must not stage vcomp140.dll")
        self.assertFalse("Microsoft.VC*.OpenMP" in workflow, "release workflow must not discover the OpenMP redistributable")
        self.assertFalse("$omp" in workflow, "release workflow must not reference an OpenMP staging variable")


if __name__ == "__main__":
    unittest.main()
