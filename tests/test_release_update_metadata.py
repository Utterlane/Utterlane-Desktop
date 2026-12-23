# SPDX-License-Identifier: Apache-2.0
"""Contract tests for release update metadata, engine identity and archives.

The fixtures stay tiny and offline. Engine archives are synthetic ZIP/tar.gz
trees that exercise the same strict reader the release packagers use.
"""
from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile

from scripts import package_unix as U
from scripts import release_update_metadata as M


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "release_update_metadata.py"
METADATA = ROOT / "native" / "release-update.json"
ENGINE_VERSION_OUTPUTS = ROOT / "tests" / "fixtures" / "engine_version_outputs.json"
COMMIT = "a" * 40
CRISPASR_REVISION = U.CRISPASR_REVISION
GGML_REVISION = U.GGML_REVISION
EXPECTED_ENGINE_ID = "crispasr-c6f65f1146d8-ggml-b2c04a757044"


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def fill_engine(engine_root: Path, platform: str, *, version: str = "CrispASR 1.2.3") -> Path:
    files = {
        "crispasr/crispasr": b"engine fixture\n",
        "crispasr/libcrispasr.so": b"engine library\n",
        "crispasr/utterlane-speech-worker": b"speech worker\n",
        "crispasr/utterlane-speaker-stream": b"speaker worker\n",
        "crispasr/notices/LICENSE.txt": b"MIT fixture\n",
    }
    for relative, data in files.items():
        path = engine_root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    metadata = M.load_release_metadata(METADATA)
    identity = M.build_engine_identity(
        engine_root, platform, version, CRISPASR_REVISION, GGML_REVISION, metadata
    )
    M.write_engine_identity(engine_root, identity)
    return engine_root / "engine.json"


def fixture_metadata(*, app_migrations=None, engine_migrations=None, floor="0.51.0") -> dict:
    metadata = {
        "schema": 1,
        "engine_min_app_version": floor,
        "platforms": {
            platform: {
                "app": list((app_migrations or {}).get(platform, [])),
                "engine": list((engine_migrations or {}).get(platform, [])),
            }
            for platform in M.PLATFORMS
        },
    }
    return metadata


def stage_app_archive(staged: Path, version: str, platform: str, data: bytes) -> tuple[str, int, str]:
    extension = "zip" if platform == "windows-x64" else "tar.gz"
    name = f"Utterlane-Desktop-{version}-{platform}.{extension}"
    (staged / name).write_bytes(data)
    return name, len(data), sha256(data)


class ReleaseUpdateMetadataTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="utterlane-update-metadata-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)

    def test_checked_in_metadata_and_identity_formula_match_contract(self) -> None:
        metadata = M.load_release_metadata(METADATA)
        self.assertEqual(metadata["schema"], 1)
        self.assertEqual(metadata["engine_min_app_version"], "0.51.0")
        self.assertEqual(set(metadata["platforms"]), set(M.PLATFORMS))
        for platform in M.PLATFORMS:
            self.assertEqual(metadata["platforms"][platform], {"app": [], "engine": []})
        self.assertEqual(M.engine_id(CRISPASR_REVISION, GGML_REVISION), EXPECTED_ENGINE_ID)
        self.assertEqual(M.normalize_engine_version(" CrispASR  1.2.3 "), "CrispASR 1.2.3")
        self.assertEqual(M.update_manifest_name("0.51.0"), "Utterlane-Desktop-0.51.0-update.json")

        engine_root = self.root / "windows-engine"
        identity_path = fill_engine(engine_root, "windows-x64")
        identity = json.loads(identity_path.read_text(encoding="utf-8"))
        self.assertEqual(identity["schema"], M.ENGINE_SCHEMA)
        self.assertEqual(identity["engine_id"], EXPECTED_ENGINE_ID)
        self.assertEqual(identity["version"], "CrispASR 1.2.3")
        self.assertEqual(identity["crispasr_revision"], CRISPASR_REVISION)
        self.assertEqual(identity["ggml_revision"], GGML_REVISION)
        self.assertEqual(identity["platform"], "windows-x64")
        self.assertEqual(identity["min_app_version"], "0.51.0")
        paths = [entry["path"] for entry in identity["files"]]
        self.assertEqual(paths, sorted(paths))
        self.assertIn("crispasr/crispasr", paths)
        self.assertIn("crispasr/notices/LICENSE.txt", paths)
        for entry in identity["files"]:
            self.assertEqual(set(entry), {"path", "bytes", "sha256"})
            payload = (engine_root / entry["path"]).read_bytes()
            self.assertEqual(entry["bytes"], len(payload))
            self.assertEqual(entry["sha256"], sha256(payload))
        M.verify_engine_identity(engine_root, identity)

        unix_root = self.root / "linux-engine"
        fill_engine(unix_root, "linux-x64")
        unix_identity = json.loads((unix_root / "engine.json").read_text(encoding="utf-8"))
        modes = {entry["path"]: entry["mode"] for entry in unix_identity["files"]}
        self.assertEqual(modes["crispasr/crispasr"], 0o755)
        self.assertEqual(modes["crispasr/utterlane-speech-worker"], 0o755)
        self.assertEqual(modes["crispasr/utterlane-speaker-stream"], 0o755)
        self.assertEqual(modes["crispasr/libcrispasr.so"], 0o644)
        self.assertEqual(modes["crispasr/notices/LICENSE.txt"], 0o644)

    def test_version_output_parser_matches_shared_rust_vectors(self) -> None:
        vectors = json.loads(ENGINE_VERSION_OUTPUTS.read_text(encoding="utf-8"))
        self.assertTrue(vectors)
        for vector in vectors:
            with self.subTest(vector["name"]):
                if vector["canonical"] is None:
                    with self.assertRaises(ValueError):
                        M.parse_engine_version_output(vector["raw"])
                else:
                    self.assertEqual(
                        M.parse_engine_version_output(vector["raw"]),
                        vector["canonical"],
                    )
        real = next(vector for vector in vectors if vector["name"] == "real_build_info_crlf")
        with self.assertRaises(ValueError):
            M.normalize_engine_version(real["raw"])

    def test_version_output_parser_cli_reads_raw_stdout_and_rejects_bad_output(self) -> None:
        vectors = json.loads(ENGINE_VERSION_OUTPUTS.read_text(encoding="utf-8"))
        real = next(vector for vector in vectors if vector["name"] == "real_build_info_crlf")
        raw_path = self.root / "crispasr-version.txt"
        raw_path.write_bytes(real["raw"].encode("utf-8"))
        success = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), "parse-engine-version", "--input", str(raw_path)],
            cwd=ROOT, capture_output=True, text=True, check=False,
        )
        self.assertEqual(success.returncode, 0, success.stderr)
        self.assertEqual(success.stdout.strip(), "CrispASR 0.8.61")

        raw_path.write_bytes(b"unrelated output\n")
        refused = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), "parse-engine-version", "--input", str(raw_path)],
            cwd=ROOT, capture_output=True, text=True, check=False,
        )
        self.assertEqual(refused.returncode, 1)
        self.assertEqual(refused.stdout, "")
        self.assertIn("Update metadata refused", refused.stderr)

        raw_path.write_bytes(b"\xff")
        invalid_utf8 = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), "parse-engine-version", "--input", str(raw_path)],
            cwd=ROOT, capture_output=True, text=True, check=False,
        )
        self.assertEqual(invalid_utf8.returncode, 1)
        self.assertEqual(invalid_utf8.stdout, "")

    def test_metadata_rejects_bad_schema_floor_platforms_and_migrations(self) -> None:
        valid = fixture_metadata()
        cases = [
            lambda v: v.__setitem__("schema", 2),
            lambda v: v.__setitem__("schema", True),
            lambda v: v.pop("schema"),
            lambda v: v.__setitem__("unexpected", 1),
            lambda v: v.__setitem__("engine_min_app_version", "0.50.0"),
            lambda v: v.__setitem__("engine_min_app_version", "0.51.0-rc.1"),
            lambda v: v.__setitem__("engine_min_app_version", "0.51"),
            lambda v: v.__setitem__("engine_min_app_version", "v0.51.0"),
            lambda v: v.__setitem__("platforms", {k: v["platforms"][k] for k in list(M.PLATFORMS)[:3]}),
            lambda v: v["platforms"].__setitem__("windows-arm64", {"app": [], "engine": []}),
            lambda v: v["platforms"].__setitem__("windows-x64", {"app": []}),
            lambda v: v["platforms"].__setitem__("windows-x64", {"app": [], "engine": [], "extra": 1}),
            lambda v: v["platforms"]["windows-x64"].__setitem__("app", "not-a-list"),
            lambda v: v["platforms"]["windows-x64"]["app"].append({"id": "Bad Id", "summary": "x"}),
            lambda v: v["platforms"]["windows-x64"]["app"].append({"id": "settings-v2", "summary": ""}),
            lambda v: v["platforms"]["windows-x64"]["app"].append({"id": "settings-v2", "summary": "line\nbreak"}),
            lambda v: v["platforms"]["windows-x64"]["app"].append({"id": "settings-v2", "summary": "x" * 201}),
            lambda v: v["platforms"]["windows-x64"]["app"].append({"id": "settings-v2", "summary": "x", "extra": 1}),
            lambda v: v["platforms"]["windows-x64"]["app"].extend([
                {"id": "same", "summary": "one"}, {"id": "same", "summary": "two"}
            ]),
        ]
        for mutate in cases:
            value = json.loads(json.dumps(valid))
            mutate(value)
            path = self.root / "bad-metadata.json"
            path.write_text(json.dumps(value), encoding="utf-8")
            with self.assertRaises(ValueError):
                M.load_release_metadata(path)
        path = self.root / "bad-json.json"
        path.write_text("{not json", encoding="utf-8")
        with self.assertRaises(ValueError):
            M.load_release_metadata(path)

        valid_path = self.root / "good-metadata.json"
        valid_path.write_text(json.dumps(fixture_metadata(
            app_migrations={"windows-x64": [{"id": "settings-v2", "summary": "Update settings layout"}]},
            engine_migrations={"linux-x64": [{"id": "engine-cache-v2", "summary": "Move engine cache"}]},
        )), encoding="utf-8")
        loaded = M.load_release_metadata(valid_path)
        self.assertEqual(loaded["platforms"]["windows-x64"]["app"][0]["id"], "settings-v2")
        with self.assertRaises(ValueError):
            M.validate_release_compatibility(valid, "0.50.0")

    def test_identity_validation_rejects_tampered_inventory_links_and_weights(self) -> None:
        engine_root = self.root / "engine"
        identity_path = fill_engine(engine_root, "windows-x64")
        identity = json.loads(identity_path.read_text(encoding="utf-8"))
        for bad_revision in ("short", "z" * 40, ""):
            with self.assertRaises(ValueError):
                M.engine_id(bad_revision, GGML_REVISION)
        for bad_version in ("", "a\nb", "x" * 129):
            with self.assertRaises(ValueError):
                M.normalize_engine_version(bad_version)

        changed = engine_root / "crispasr/crispasr"
        changed.write_bytes(b"changed engine\n")
        with self.assertRaises(ValueError):
            M.verify_engine_identity(engine_root, identity)
        changed.write_bytes(b"engine fixture\n")
        (engine_root / "crispasr/extra.bin").write_bytes(b"extra")
        with self.assertRaises(ValueError):
            M.verify_engine_identity(engine_root, identity)
        (engine_root / "crispasr/extra.bin").unlink()
        (engine_root / "crispasr/extra.gguf").write_bytes(b"weights")
        with self.assertRaises(ValueError):
            M.build_engine_identity(
                engine_root, "windows-x64", "CrispASR 1.2.3", CRISPASR_REVISION,
                GGML_REVISION, M.load_release_metadata(METADATA),
            )
        (engine_root / "crispasr/extra.gguf").unlink()

        bad_identity = dict(identity)
        bad_identity["schema"] = 2
        with self.assertRaises(ValueError):
            M.validate_engine_identity(bad_identity)
        bad_paths = json.loads(json.dumps(identity))
        bad_paths["files"][0]["path"] = "crispasr/../escape"
        with self.assertRaises(ValueError):
            M.validate_engine_identity(bad_paths)
        duplicate = json.loads(json.dumps(identity))
        duplicate["files"].append(dict(duplicate["files"][0]))
        with self.assertRaises(ValueError):
            M.validate_engine_identity(duplicate)

        # A symlink is refused when the host permits creating one.
        link = engine_root / "crispasr/link.txt"
        try:
            os.symlink(engine_root / "crispasr/crispasr", link)
        except (OSError, NotImplementedError):
            pass
        else:
            with self.assertRaises(ValueError):
                M.verify_engine_identity(engine_root, identity)
            link.unlink()

        empty = self.root / "empty-engine"
        (empty / "crispasr").mkdir(parents=True)
        with self.assertRaises(ValueError):
            M.build_engine_identity(
                empty, "windows-x64", "CrispASR 1.2.3", CRISPASR_REVISION,
                GGML_REVISION, M.load_release_metadata(METADATA),
            )

    def test_engine_archive_roundtrip_modes_and_unsafe_member_refusal(self) -> None:
        staged = self.root / "staged"
        staged.mkdir()
        for platform in M.PLATFORMS:
            engine_root = self.root / f"engine-{platform}"
            fill_engine(engine_root, platform)
            identity = json.loads((engine_root / "engine.json").read_text(encoding="utf-8"))
            archive, size, digest = M.create_engine_archive(engine_root, staged)
            expected_name = M.engine_archive_name(identity["engine_id"], platform)
            self.assertEqual(archive.name, expected_name)
            self.assertEqual(size, archive.stat().st_size)
            self.assertEqual(digest, sha256(archive.read_bytes()))
            read_identity, read_size, read_digest = M.read_engine_archive_identity(archive)
            self.assertEqual(read_identity, identity)
            self.assertEqual((read_size, read_digest), (size, digest))
            with self.assertRaises(ValueError):
                M.create_engine_archive(engine_root, staged)

            if platform == "windows-x64":
                with zipfile.ZipFile(archive) as handle:
                    names = handle.namelist()
                    root_name = f"Utterlane-CrispASR-{identity['engine_id']}-{platform}"
                    self.assertIn(f"{root_name}/engine.json", names)
                    self.assertIn(f"{root_name}/crispasr/crispasr", names)
                    self.assertFalse([name for name in names if name.lower().endswith(".gguf")])
            else:
                with tarfile.open(archive, "r:gz") as handle:
                    modes = {member.name: member.mode for member in handle.getmembers()}
                    root_name = f"Utterlane-CrispASR-{identity['engine_id']}-{platform}"
                    self.assertEqual(modes[f"{root_name}/engine.json"], 0o644)
                    self.assertEqual(modes[f"{root_name}/crispasr/crispasr"], 0o755)
                    self.assertEqual(modes[f"{root_name}/crispasr/libcrispasr.so"], 0o644)
                    self.assertFalse([name for name in modes if name.lower().endswith(".gguf")])

        # Unsafe archives are refused without extraction.
        base_root = f"Utterlane-CrispASR-{EXPECTED_ENGINE_ID}-windows-x64"
        identity = json.loads((self.root / "engine-windows-x64/engine.json").read_text(encoding="utf-8"))
        identity_bytes = json.dumps(identity).encode()

        def malicious(name: str, members: list[tuple[str, bytes, int | None]]) -> Path:
            path = self.root / name
            import warnings
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                with zipfile.ZipFile(path, "w") as archive:
                    for member_name, data, mode in members:
                        info = zipfile.ZipInfo(member_name)
                        if mode is not None:
                            info.external_attr = mode << 16
                        archive.writestr(info, data)
            return path

        valid_members = [
            (f"{base_root}/engine.json", identity_bytes, None),
            (f"{base_root}/crispasr/crispasr", b"engine fixture\n", None),
        ]
        for name, members in (
            ("traversal.zip", valid_members + [(f"{base_root}/../escape", b"x", None)]),
            ("absolute.zip", valid_members + [("/abs", b"x", None)]),
            ("collision.zip", valid_members + [(f"{base_root}/crispasr/CRISPASR", b"x", None)]),
            ("duplicate.zip", valid_members + [valid_members[1]]),
            ("link.zip", valid_members + [(f"{base_root}/crispasr/link", b"target", 0o120777)]),
            ("gguf.zip", valid_members + [(f"{base_root}/crispasr/extra.gguf", b"weights", None)]),
            ("extra.zip", valid_members + [(f"{base_root}/extra.txt", b"extra", None)]),
            ("missing.zip", valid_members[:1]),
        ):
            with self.subTest(name=name):
                path = malicious(name, members)
                with self.assertRaises(ValueError):
                    M.read_engine_archive_identity(path)
        self.assertFalse((self.root / "escape").exists())

        # Wrong hash for one inventory member in a tar.gz is refused too.
        tar_path = self.root / "bad.tar.gz"
        with tarfile.open(tar_path, "w:gz") as archive:
            root_name = f"Utterlane-CrispASR-{EXPECTED_ENGINE_ID}-linux-x64"
            linux_identity = json.loads((self.root / "engine-linux-x64/engine.json").read_text(encoding="utf-8"))
            data = json.dumps(linux_identity).encode()
            entry = tarfile.TarInfo(f"{root_name}/engine.json")
            entry.size = len(data)
            entry.mode = 0o644
            archive.addfile(entry, io.BytesIO(data))
            bad = tarfile.TarInfo(f"{root_name}/crispasr/crispasr")
            bad.size = 1
            bad.mode = 0o755
            archive.addfile(bad, io.BytesIO(b"x"))
        with self.assertRaises(ValueError):
            M.read_engine_archive_identity(tar_path)

    def test_update_manifest_generation_verification_and_cli(self) -> None:
        staged = self.root / "staged"
        staged.mkdir()
        version = "0.51.0"
        metadata = fixture_metadata(
            app_migrations={"windows-x64": [{"id": "settings-v2", "summary": "Update settings layout"}]},
            engine_migrations={"linux-x64": [{"id": "engine-cache-v2", "summary": "Move engine cache"}]},
        )
        metadata_path = self.root / "metadata.json"
        metadata_path.write_text(json.dumps(metadata), encoding="utf-8")
        app_assets = {}
        for platform in M.PLATFORMS:
            name, size, digest = stage_app_archive(staged, version, platform, f"app {platform}".encode())
            app_assets[platform] = (name, size, digest)
            engine_root = self.root / f"manifest-engine-{platform}"
            fill_engine(engine_root, platform)
            M.create_engine_archive(engine_root, staged)

        manifest = M.build_update_manifest(staged, version, "v0.51.0", COMMIT, metadata)
        self.assertEqual(
            set(manifest),
            {"schema", "version", "tag", "release_url", "platforms", "engines"},
        )
        self.assertEqual(manifest["schema"], 1)
        self.assertEqual(manifest["version"], version)
        self.assertEqual(manifest["tag"], "v0.51.0")
        self.assertEqual(manifest["release_url"], "https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v0.51.0")
        self.assertEqual(set(manifest["platforms"]), set(M.PLATFORMS))
        self.assertEqual(set(manifest["engines"]), set(M.PLATFORMS))
        for platform, (name, size, digest) in app_assets.items():
            app = manifest["platforms"][platform]
            self.assertEqual(app["asset"], name)
            self.assertEqual((app["bytes"], app["sha256"]), (size, digest))
            self.assertEqual(app["format"], "zip" if platform == "windows-x64" else "tar.gz")
            self.assertNotIn("installer", app)
            engine = manifest["engines"][platform]
            self.assertEqual(engine["engine_id"], EXPECTED_ENGINE_ID)
            self.assertEqual(engine["version"], "CrispASR 1.2.3")
            self.assertEqual(engine["crispasr_revision"], CRISPASR_REVISION)
            self.assertEqual(engine["ggml_revision"], GGML_REVISION)
            self.assertEqual(engine["min_app_version"], "0.51.0")
            self.assertEqual(
                engine["asset"], M.engine_archive_name(EXPECTED_ENGINE_ID, platform)
            )
            self.assertEqual(engine["format"], "zip" if platform == "windows-x64" else "tar.gz")
            archive = staged / engine["asset"]
            self.assertEqual(engine["bytes"], archive.stat().st_size)
            self.assertEqual(engine["sha256"], sha256(archive.read_bytes()))
        self.assertEqual(
            manifest["platforms"]["windows-x64"]["data_migrations"],
            [{"id": "settings-v2", "summary": "Update settings layout"}],
        )
        self.assertEqual(
            manifest["engines"]["linux-x64"]["data_migrations"],
            [{"id": "engine-cache-v2", "summary": "Move engine cache"}],
        )
        self.assertEqual(manifest["platforms"]["linux-x64"]["data_migrations"], [])
        self.assertEqual(manifest["engines"]["windows-x64"]["data_migrations"], [])

        path = M.write_update_manifest(staged, version, "v0.51.0", COMMIT, metadata_path)
        self.assertEqual(path, staged / M.update_manifest_name(version))
        self.assertEqual(json.loads(path.read_text(encoding="utf-8")), manifest)
        M.verify_update_manifest(staged, version, "v0.51.0", COMMIT, metadata)

        # Extraction/weight names anywhere in the staged dir are refused.
        weight = staged / "extra.gguf"
        weight.write_bytes(b"weights")
        with self.assertRaises(ValueError):
            M.build_update_manifest(staged, version, "v0.51.0", COMMIT, metadata)
        weight.unlink()

        # Tampering with the saved manifest or a referenced archive is detected.
        path.write_text(json.dumps({**manifest, "version": "0.52.0"}), encoding="utf-8")
        with self.assertRaises(ValueError):
            M.verify_update_manifest(staged, version, "v0.51.0", COMMIT, metadata)
        path.write_text(json.dumps(manifest), encoding="utf-8")
        (staged / app_assets["linux-x64"][0]).write_bytes(b"changed app")
        with self.assertRaises(ValueError):
            M.verify_update_manifest(staged, version, "v0.51.0", COMMIT, metadata)

        # The CLI generates the same manifest from a fresh staged directory.
        cli_stage = self.root / "cli-staged"
        cli_stage.mkdir()
        for platform in M.PLATFORMS:
            stage_app_archive(cli_stage, version, platform, f"app {platform}".encode())
            engine_root = self.root / f"cli-engine-{platform}"
            fill_engine(engine_root, platform)
            M.create_engine_archive(engine_root, cli_stage)
        result = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), "generate", "--staged", str(cli_stage),
             "--version", version, "--tag", "v0.51.0", "--source-commit", COMMIT,
             "--metadata", str(metadata_path)],
            cwd=ROOT, capture_output=True, text=True, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(M.update_manifest_name(version), result.stdout)
        generated = json.loads((cli_stage / M.update_manifest_name(version)).read_text(encoding="utf-8"))
        self.assertEqual(generated["version"], version)
        self.assertEqual(generated["engines"]["windows-x64"]["engine_id"], EXPECTED_ENGINE_ID)


if __name__ == "__main__":
    unittest.main()
