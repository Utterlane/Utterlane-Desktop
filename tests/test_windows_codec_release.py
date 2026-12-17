# SPDX-License-Identifier: Apache-2.0
"""Offline regression for the Windows release's codec acquisition boundary."""

import hashlib
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from scripts import windows_codec_release as codec


def record(data):
    return {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


class WindowsCodecReleaseTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.output = self.root / "stage"
        self.runtime = {name: name.encode() for name in codec.BINARIES + codec.NOTICES}
        self.amr_notice = b"OpenCORE attribution"
        amr_archive = io.BytesIO()
        with tarfile.open(fileobj=amr_archive, mode="w:gz") as archive:
            member = tarfile.TarInfo("opencore-amr/opencore/NOTICE")
            member.size = len(self.amr_notice)
            archive.addfile(member, io.BytesIO(self.amr_notice))
        self.sources = {"ffmpeg.tar.gz": b"ffmpeg source", "amr.tar.gz": amr_archive.getvalue()}
        self.zip = self.root / "runtime.zip"
        with zipfile.ZipFile(self.zip, "w") as archive:
            for name, data in self.runtime.items():
                archive.writestr(f"release/{name}", data)
            archive.writestr("release/utterlane.exe", b"old app")
            archive.writestr("release/crispasr/ggml.dll", b"old engine")
        self.tar = self.root / "sources.tar.gz"
        self.write_sources(self.sources)
        self.pin = {
            "runtime": {**record(self.zip.read_bytes()), "url": "https://example.invalid/runtime.zip", "root": "release"},
            "sources": {**record(self.tar.read_bytes()), "url": "https://example.invalid/sources.tar.gz"},
            "worker_source": "https://example.invalid/worker",
            "source_members": {name: record(data) for name, data in self.sources.items()},
            "opencore_notice": {**record(self.amr_notice), "archive": "amr.tar.gz", "member": member.name},
            "payload": {name: record(data) for name, data in self.runtime.items()},
        }

    def write_sources(self, sources):
        with tarfile.open(self.tar, "w:gz") as archive:
            for name, data in sources.items():
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))

    def test_only_qualified_codec_and_notices_are_staged(self):
        codec.stage(self.pin, self.zip, self.tar, self.output)
        paths = {path.relative_to(self.output).as_posix() for path in self.output.rglob("*") if path.is_file()}
        self.assertEqual(paths, self.runtime.keys() | {codec.SOURCE_RECORD, codec.SOURCE_INVENTORY, "licenses/OpenCORE-AMR-NOTICE.txt"})
        self.assertEqual((self.output / "licenses/OpenCORE-AMR-NOTICE.txt").read_bytes(), self.amr_notice)
        for name, data in self.runtime.items():
            self.assertEqual((self.output / name).read_bytes(), data)
        self.assertIn(self.pin["sources"]["url"], (self.output / codec.SOURCE_RECORD).read_text())

    def test_archive_digest_failure_does_not_stage(self):
        self.pin["runtime"]["sha256"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "runtime.zip.*SHA-256"):
            codec.stage(self.pin, self.zip, self.tar, self.output)
        self.assertFalse(self.output.exists())

    def test_corrupt_source_member_does_not_stage_even_with_correct_outer_hash(self):
        self.write_sources({**self.sources, "amr.tar.gz": b"x" * len(self.sources["amr.tar.gz"])})
        self.pin["sources"].update(record(self.tar.read_bytes()))
        with self.assertRaisesRegex(ValueError, "amr.tar.gz.*SHA-256"):
            codec.stage(self.pin, self.zip, self.tar, self.output)
        self.assertFalse(self.output.exists())

    def test_wrong_notice_does_not_stage_even_with_correct_outer_hash(self):
        name = codec.NOTICES[0]
        self.pin["payload"][name]["sha256"] = "0" * 64
        with self.assertRaisesRegex(ValueError, f"{name}.*SHA-256"):
            codec.stage(self.pin, self.zip, self.tar, self.output)
        self.assertFalse(self.output.exists())

    def test_package_verifier_rejects_mismatched_codec(self):
        codec.stage(self.pin, self.zip, self.tar, self.output)
        codec.verify_packaged_codec(self.pin, self.output)
        name = codec.BINARIES[0]
        (self.output / name).write_bytes(b"x" * len(self.runtime[name]))
        with self.assertRaisesRegex(ValueError, f"{name}.*SHA-256"):
            codec.verify_packaged_codec(self.pin, self.output)

    def test_unavailable_source_route_names_url_and_never_uses_stale_bytes(self):
        url = self.pin["sources"]["url"]
        missing = self.root / "download.tar.gz"
        with patch.object(codec.subprocess, "run") as run:
            run.return_value.returncode = 22
            with self.assertRaisesRegex(ValueError, f"source.*{url}"):
                codec.download("codec source", self.pin["sources"], missing)
        self.assertFalse(missing.exists())
