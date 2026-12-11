# SPDX-License-Identifier: Apache-2.0
"""Verify how the native dependency audit handles target metadata."""

import importlib.util
from pathlib import Path
import struct
import sys
import unittest


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))


class RuntimeAuditTests(unittest.TestCase):
    def audit(self):
        source = ROOT / "scripts" / "verify_unix_runtime.py"
        self.assertTrue(source.is_file(), "native dependency verifier is missing")
        spec = importlib.util.spec_from_file_location("verify_unix_runtime", source)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def test_elf_runpath_refuses_build_tree_but_accepts_origin(self):
        dynamic = " 0x000000000000001d (RUNPATH)            Library runpath: [$ORIGIN]\n"
        check = self.audit()
        self.assertEqual(check.elf_runpaths(dynamic), ["$ORIGIN"])
        with self.assertRaisesRegex(ValueError, "non-relocatable"):
            check.elf_runpaths(dynamic.replace("$ORIGIN", "$ORIGIN:/runner/work/build"))
        with self.assertRaisesRegex(ValueError, "absolute or private-path ELF dependency"):
            check.elf_runpaths(dynamic + " (NEEDED) Shared library: [/runner/work/libavcodec.so.62]\n")

    def test_speech_witness_uses_the_resident_worker_frame_layout(self):
        check = self.audit()
        request = check.speech_request(check.SPEECH_FIXTURE)
        self.assertEqual(struct.unpack("<IIHBB", request[:12]), (48000, 16000, 1, 2, 1))
        self.assertEqual(request[12:14], b"en")
        self.assertEqual(len(request[14:]), 96000)
        self.assertEqual(check.speech_text(b"READY 1\nPROGRESS 10 100\nTEXT 5\nhello"), b"hello")
        with self.assertRaisesRegex(ValueError, "invalid"):
            check.speech_text(b"READY 1\nTEXT 8\nhello\n")

    def test_macho_minimum_and_rpath_are_checked_for_each_binary(self):
        output = """
Load command 14
      cmd LC_BUILD_VERSION
  cmdsize 32
 platform 1
    minos 15.0
      sdk 15.5
    ntools 1
      tool LD
   version 1115.7
Load command 15
      cmd LC_RPATH
  cmdsize 32
     path @loader_path (offset 12)
"""
        check = self.audit()
        self.assertEqual(check.macho_metadata(output, "15.0"), ("15.0", ["@loader_path"]))
        with self.assertRaisesRegex(ValueError, "deployment target"):
            check.macho_metadata(output.replace("minos 15.0", "minos 15.2"), "15.0")
        with self.assertRaisesRegex(ValueError, "non-relocatable"):
            check.macho_metadata(output.replace("@loader_path", "/opt/homebrew/lib"), "15.0")


if __name__ == "__main__":
    unittest.main()
