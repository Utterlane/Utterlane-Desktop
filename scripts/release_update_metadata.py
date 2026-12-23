# SPDX-License-Identifier: Apache-2.0
"""Generate and verify Utterlane release update metadata and engine archives.

The runtime contract lives in crates/local-asr/src/engine.rs and
crates/update/src/model.rs. This standard-library module is the packaging
counterpart: it builds `engine.json` inventories, writes engine-only ZIP and
tar.gz archives without extracting untrusted input, and emits/verifies the
schema-1 update manifest from the exact staged release bytes. No file in a
release archive may carry `.gguf` model weights, and engine pins never change
here; they are supplied by the callers that read the canonical release pins.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import sys
import tarfile
import tempfile
import zipfile


ENGINE_SCHEMA = 1
REPOSITORY_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_METADATA = REPOSITORY_ROOT / "native" / "release-update.json"
PLATFORMS = ("windows-x64", "linux-x64", "macos-arm64", "macos-x64")
FIRST_UPDATE_CENTER_VERSION = (0, 51, 0)
MODEL_WEIGHT_SUFFIX = ".gguf"
UNIX_ENGINE_EXECUTABLES = frozenset({
    "crispasr/crispasr",
    "crispasr/utterlane-speech-worker",
    "crispasr/utterlane-speaker-stream",
})
HASH_CHUNK = 1024 * 1024
MAX_JSON_BYTES = 4 * 1024 * 1024
MAX_ENTRIES = 20_000
MAX_ENTRY_BYTES = 4 * 1024**3
MAX_EXPANDED_BYTES = 8 * 1024**3
RELEASE_VERSION_PATTERN = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
MIGRATION_ID_PATTERN = re.compile(r"[a-z0-9][a-z0-9._-]{0,63}")
ENGINE_ID_PATTERN = re.compile(r"crispasr-[0-9a-f]{12}-ggml-[0-9a-f]{12}")
HEX_PATTERN = re.compile(r"[0-9a-f]+")
COMMIT_PATTERN = re.compile(r"[0-9a-f]{40}")
ENGINE_VERSION_LABEL = "CrispASR"
BUILD_INFO_HEADER = "=== build info ==="
REQUIRED_BUILD_INFO_FIELDS = frozenset({
    "version",
    "git sha",
    "git date",
    "git subject",
    "build date",
    "build type",
    "compiler",
    "os",
    "arch",
    "ggml backends",
})
MAX_ENGINE_VERSION_CHARS = 128
MAX_ENGINE_VERSION_OUTPUT_CHARS = 4096


def _is_link_or_reparse(st: os.stat_result) -> bool:
    if stat.S_ISLNK(st.st_mode):
        return True
    attributes = getattr(st, "st_file_attributes", 0)
    return bool(attributes & 0x400)


def _lstat(path: Path, label: str) -> os.stat_result:
    try:
        return os.lstat(path)
    except OSError as error:
        raise ValueError(f"{label}: unavailable ({error})") from error


def _require_real_dir(path: Path, label: str) -> os.stat_result:
    st = _lstat(path, label)
    if _is_link_or_reparse(st) or not stat.S_ISDIR(st.st_mode):
        raise ValueError(f"{label}: must be a regular directory")
    return st


def _require_regular_file(path: Path, label: str, *, limit: int | None = None) -> os.stat_result:
    st = _lstat(path, label)
    if _is_link_or_reparse(st) or not stat.S_ISREG(st.st_mode):
        raise ValueError(f"{label}: must be a regular file")
    if limit is not None and st.st_size > limit:
        raise ValueError(f"{label}: file is too large")
    return st


def _read_bounded(path: Path, label: str, limit: int = MAX_JSON_BYTES) -> bytes:
    st = _require_regular_file(path, label, limit=limit)
    if st.st_size > limit:
        raise ValueError(f"{label}: file is too large")
    try:
        with path.open("rb") as stream:
            data = stream.read(limit + 1)
    except OSError as error:
        raise ValueError(f"{label}: cannot be read ({error})") from error
    if len(data) > limit:
        raise ValueError(f"{label}: file is too large")
    return data


def _json_loads_strict(data: bytes, label: str):
    def object_pairs(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"{label}: duplicate JSON key {key!r}")
            result[key] = value
        return result

    def reject_constant(value):
        raise ValueError(f"{label}: invalid JSON constant {value}")

    try:
        text = data.decode("utf-8")
        return json.loads(text, object_pairs_hook=object_pairs, parse_constant=reject_constant)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"{label}: malformed JSON ({error})") from error


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    try:
        with path.open("rb") as stream:
            while chunk := stream.read(HASH_CHUNK):
                digest.update(chunk)
    except OSError as error:
        raise ValueError(f"{path}: cannot be hashed ({error})") from error
    return digest.hexdigest()


def _valid_sha256(value: object) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and HEX_PATTERN.fullmatch(value) is not None
    )


def _parse_release_version(value: object, label: str) -> tuple[int, int, int]:
    if not isinstance(value, str) or not RELEASE_VERSION_PATTERN.fullmatch(value):
        raise ValueError(f"{label}: expected a plain major.minor.patch release version")
    major, minor, patch = value.split(".")
    return int(major), int(minor), int(patch)


def _is_model_weight(name: str) -> bool:
    return name.casefold().endswith(MODEL_WEIGHT_SUFFIX)


def engine_id(crispasr_revision: str, ggml_revision: str) -> str:
    """Return the runtime's engine identity derived from both source pins."""
    def short(name: str, value: object) -> str:
        if (
            not isinstance(value, str)
            or len(value) < 12
            or any(character not in "0123456789abcdefABCDEF" for character in value)
        ):
            raise ValueError(f"Invalid {name} revision for engine identity")
        return value[:12].lower()

    return f"crispasr-{short('CrispASR', crispasr_revision)}-ggml-{short('ggml', ggml_revision)}"


def _is_control_character(character: str) -> bool:
    return ord(character) < 32 or 127 <= ord(character) <= 159


def normalize_engine_version(raw: str) -> str:
    """Collapse whitespace to one line matching local_asr::engine::normalize_version."""
    if not isinstance(raw, str):
        raise ValueError("Engine version must be a string")
    if any(_is_control_character(character) for character in raw):
        raise ValueError("Engine version must not contain control characters")
    normalized = " ".join(raw.split())
    if not normalized or len(normalized) > MAX_ENGINE_VERSION_CHARS:
        raise ValueError("Engine version must be one bounded non-empty line")
    return normalized


def _validate_engine_version_token(token: str) -> None:
    """Validate the version token shared by legacy and build-info stdout."""
    if not token:
        raise ValueError("Engine build info contains an empty version value")
    if not (token[0].isascii() and token[0].isalnum()):
        raise ValueError("Engine build info contains an invalid version value")
    has_digit = "0" <= token[0] <= "9"
    for character in token[1:]:
        if "0" <= character <= "9":
            has_digit = True
        elif not (
            (character.isascii() and character.isalnum())
            or character in ".-+_"
        ):
            raise ValueError("Engine build info contains an invalid version value")
    if not has_digit:
        raise ValueError("Engine build info version value must contain a digit")


def _legacy_engine_version(line: str) -> str:
    parts = [part for part in line.strip(" ").split(" ") if part]
    if len(parts) != 2 or parts[0] != ENGINE_VERSION_LABEL:
        raise ValueError(
            "Engine version output is not a valid single-line CrispASR version"
        )
    _validate_engine_version_token(parts[1])
    return parts[1]


def _build_info_engine_version(lines: list[str]) -> str:
    if lines[0].strip(" ") != BUILD_INFO_HEADER:
        raise ValueError(
            "Engine version output is not a recognized build-info block"
        )
    # Both sides require every labeled field exactly once. That rejects
    # truncated blocks, unrelated trailing text and duplicate version fields
    # instead of scraping the first version-like token from arbitrary output.
    seen: set[str] = set()
    version: str | None = None
    for raw_line in lines[1:]:
        line = raw_line.strip(" ")
        if ":" not in line:
            raise ValueError("Engine build info contains a malformed field line")
        label, value = line.split(":", 1)
        label = label.strip(" ")
        value = value.strip(" ")
        if label not in REQUIRED_BUILD_INFO_FIELDS:
            raise ValueError("Engine build info contains an unknown field")
        if label in seen:
            raise ValueError("Engine build info contains a duplicate field")
        if not value:
            raise ValueError("Engine build info contains an empty field value")
        seen.add(label)
        if label == "version":
            _validate_engine_version_token(value)
            version = value
    if seen != REQUIRED_BUILD_INFO_FIELDS or version is None:
        raise ValueError("Engine build info is missing required fields")
    return version


def parse_engine_version_output(raw: str) -> str:
    """Parse raw `crispasr --version` stdout into the canonical engine version.

    Older engines print one `CrispASR <version>` line. Newer engines print a
    complete labeled build-info block whose `version` field is combined with
    the established `CrispASR` label used by `engine.json` and update metadata.
    The parser is strict about block structure so unrelated diagnostics or
    truncated output are rejected rather than searched permissively.
    """
    if not isinstance(raw, str):
        raise ValueError("Engine version output must be a string")
    if len(raw) > MAX_ENGINE_VERSION_OUTPUT_CHARS:
        raise ValueError("Engine version output exceeds the bounded size")
    unified = raw.replace("\r\n", "\n")
    if any(
        character == "\r"
        or (_is_control_character(character) and character != "\n")
        for character in unified
    ):
        raise ValueError("Engine version output contains unsupported control characters")
    trimmed = unified.strip(" \n")
    if not trimmed:
        raise ValueError("Engine version output is empty")
    lines = trimmed.split("\n")
    version = (
        _legacy_engine_version(lines[0])
        if len(lines) == 1
        else _build_info_engine_version(lines)
    )
    return normalize_engine_version(f"{ENGINE_VERSION_LABEL} {version}")


def _validate_migrations(value: object, label: str) -> list[dict]:
    if not isinstance(value, list):
        raise ValueError(f"{label}: migrations must be a list")
    validated: list[dict] = []
    seen: set[str] = set()
    for entry in value:
        if not isinstance(entry, dict) or set(entry) != {"id", "summary"}:
            raise ValueError(f"{label}: each migration must have exactly id and summary")
        identifier = entry["id"]
        summary = entry["summary"]
        if not isinstance(identifier, str) or not MIGRATION_ID_PATTERN.fullmatch(identifier):
            raise ValueError(f"{label}: invalid migration id {identifier!r}")
        if (
            not isinstance(summary, str)
            or not summary.strip()
            or summary.strip() != summary
            or len(summary) > 200
            or any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in summary)
        ):
            raise ValueError(f"{label}: invalid migration summary for {identifier}")
        if identifier in seen:
            raise ValueError(f"{label}: duplicate migration id {identifier}")
        seen.add(identifier)
        validated.append({"id": identifier, "summary": summary})
    return validated


def _validate_metadata_dict(metadata: object) -> dict:
    if not isinstance(metadata, dict) or set(metadata) != {"schema", "engine_min_app_version", "platforms"}:
        raise ValueError("Release metadata must contain schema, engine_min_app_version and platforms")
    if type(metadata["schema"]) is not int or metadata["schema"] != 1:
        raise ValueError("Release metadata schema must be 1")
    minimum = metadata["engine_min_app_version"]
    minimum_parts = _parse_release_version(minimum, "engine_min_app_version")
    if minimum_parts < FIRST_UPDATE_CENTER_VERSION:
        raise ValueError("engine_min_app_version must not precede the first update-center release 0.51.0")
    platforms = metadata["platforms"]
    if not isinstance(platforms, dict) or set(platforms) != set(PLATFORMS):
        raise ValueError("Release metadata must list exactly the four supported platforms")
    validated_platforms = {}
    for platform in PLATFORMS:
        entry = platforms[platform]
        if not isinstance(entry, dict) or set(entry) != {"app", "engine"}:
            raise ValueError(f"{platform}: platform entry must contain app and engine migration lists")
        validated_platforms[platform] = {
            "app": _validate_migrations(entry["app"], f"{platform} app"),
            "engine": _validate_migrations(entry["engine"], f"{platform} engine"),
        }
    return {
        "schema": 1,
        "engine_min_app_version": minimum,
        "platforms": validated_platforms,
    }


def load_release_metadata(path: Path) -> dict:
    """Load and strictly validate native/release-update.json."""
    path = Path(path)
    data = _read_bounded(path, f"release metadata {path}")
    return _validate_metadata_dict(_json_loads_strict(data, f"release metadata {path}"))


def validate_release_compatibility(metadata: dict, version: str) -> None:
    """Require the engine minimum application version to fit this release."""
    validated = _validate_metadata_dict(metadata)
    release_parts = _parse_release_version(version, "release version")
    minimum_parts = _parse_release_version(
        validated["engine_min_app_version"], "engine_min_app_version"
    )
    if release_parts < minimum_parts:
        raise ValueError(
            f"engine_min_app_version {validated['engine_min_app_version']} is newer than release {version}"
        )


def validate_engine_inventory_path(path: object) -> None:
    if (
        not isinstance(path, str)
        or not path
        or len(path) > 1024
        or path.startswith("/")
        or path.endswith("/")
        or "\\" in path
        or ":" in path
        or any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in path)
    ):
        raise ValueError(f"Unsafe engine inventory path {path!r}")
    parts = path.split("/")
    if not parts or parts[0] != "crispasr":
        raise ValueError("Engine inventory paths must live under crispasr/")
    for part in parts:
        if part in ("", ".", ".."):
            raise ValueError(f"Unsafe engine inventory path {path!r}")
        if _is_model_weight(part):
            raise ValueError("Model weights are not allowed in an engine inventory")
        if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in part):
            raise ValueError(f"Unsafe engine inventory path {path!r}")


def validate_engine_identity(identity: object) -> None:
    """Validate the exact schema-1 engine.json contract shared with Rust."""
    if not isinstance(identity, dict) or set(identity) != {
        "schema", "engine_id", "version", "crispasr_revision", "ggml_revision",
        "platform", "min_app_version", "files",
    }:
        raise ValueError("Engine identity has unexpected or missing fields")
    if type(identity["schema"]) is not int or identity["schema"] != ENGINE_SCHEMA:
        raise ValueError("Unsupported engine identity schema")
    platform = identity["platform"]
    if platform not in PLATFORMS:
        raise ValueError("Unsupported engine platform")
    crispasr_revision = identity["crispasr_revision"]
    ggml_revision = identity["ggml_revision"]
    if identity["engine_id"] != engine_id(crispasr_revision, ggml_revision):
        raise ValueError("Engine identity does not match its pinned revisions")
    if not isinstance(identity["engine_id"], str) or not ENGINE_ID_PATTERN.fullmatch(identity["engine_id"]):
        raise ValueError("Invalid engine identity")
    version = identity["version"]
    if not isinstance(version, str) or normalize_engine_version(version) != version:
        raise ValueError("Engine version is not normalized")
    _parse_release_version(identity["min_app_version"], "min_app_version")
    files = identity["files"]
    if not isinstance(files, list) or not files:
        raise ValueError("Engine inventory is empty")
    seen: set[str] = set()
    for entry in files:
        if not isinstance(entry, dict):
            raise ValueError("Engine inventory entry must be an object")
        expected_keys = {"path", "bytes", "sha256"} if platform == "windows-x64" else {"path", "bytes", "sha256", "mode"}
        if set(entry) != expected_keys:
            raise ValueError("Engine inventory entry keys do not match the platform contract")
        validate_engine_inventory_path(entry["path"])
        folded = entry["path"].casefold()
        if folded in seen:
            raise ValueError("Duplicate engine inventory path")
        seen.add(folded)
        if type(entry["bytes"]) is not int or entry["bytes"] <= 0:
            raise ValueError("Engine inventory files must have positive byte counts")
        if not _valid_sha256(entry["sha256"]):
            raise ValueError("Invalid engine inventory SHA-256")
        if platform != "windows-x64":
            mode = entry["mode"]
            if type(mode) is not int or mode not in (0o755, 0o644):
                raise ValueError("Engine inventory mode must be 0o755 or 0o644")


def _scan_engine_tree(engine_root: Path) -> tuple[dict[str, os.stat_result], set[str]]:
    _require_real_dir(engine_root, "engine root")
    crispasr = engine_root / "crispasr"
    _require_real_dir(crispasr, "engine crispasr directory")
    files: dict[str, os.stat_result] = {}
    directories: set[str] = {"crispasr"}
    stack = [crispasr]
    while stack:
        directory = stack.pop()
        try:
            names = sorted(os.listdir(directory))
        except OSError as error:
            raise ValueError(f"engine directory {directory}: cannot be listed ({error})") from error
        for name in names:
            path = directory / name
            relative = path.relative_to(engine_root).as_posix()
            validate_engine_inventory_path(relative)
            st = _lstat(path, relative)
            if _is_link_or_reparse(st):
                raise ValueError(f"{relative}: links are not allowed in an engine tree")
            if stat.S_ISDIR(st.st_mode):
                directories.add(relative)
                stack.append(path)
            elif stat.S_ISREG(st.st_mode):
                if st.st_size <= 0:
                    raise ValueError(f"{relative}: empty engine files are not allowed")
                files[relative] = st
            else:
                raise ValueError(f"{relative}: special files are not allowed in an engine tree")
    if not files:
        raise ValueError("Engine crispasr tree is empty")
    folded = [path.casefold() for path in files]
    if len(set(folded)) != len(folded):
        raise ValueError("Engine tree contains case-colliding paths")
    allowed_dirs: set[str] = set()
    for path in files:
        parts = path.split("/")
        for index in range(1, len(parts)):
            allowed_dirs.add("/".join(parts[:index]))
    if directories != allowed_dirs:
        raise ValueError("Engine tree contains an unexpected directory")
    return files, directories


def build_engine_identity(
    engine_root: Path,
    platform: str,
    version: str,
    crispasr_revision: str,
    ggml_revision: str,
    metadata: dict,
) -> dict:
    """Build the engine.json identity from the actual engine tree beneath engine_root."""
    engine_root = Path(engine_root)
    metadata = _validate_metadata_dict(metadata)
    if platform not in PLATFORMS:
        raise ValueError(f"Unsupported platform {platform!r}")
    normalized_version = normalize_engine_version(version)
    derived = engine_id(crispasr_revision, ggml_revision)
    files, _directories = _scan_engine_tree(engine_root)
    inventory = []
    for relative in sorted(files):
        st = files[relative]
        entry = {
            "path": relative,
            "bytes": st.st_size,
            "sha256": _sha256_file(engine_root / relative),
        }
        if platform != "windows-x64":
            entry["mode"] = 0o755 if relative in UNIX_ENGINE_EXECUTABLES else 0o644
        inventory.append(entry)
    identity = {
        "schema": ENGINE_SCHEMA,
        "engine_id": derived,
        "version": normalized_version,
        "crispasr_revision": crispasr_revision,
        "ggml_revision": ggml_revision,
        "platform": platform,
        "min_app_version": metadata["engine_min_app_version"],
        "files": inventory,
    }
    validate_engine_identity(identity)
    return identity


def write_engine_identity(engine_root: Path, identity: dict) -> Path:
    """Atomically write engine.json at the engine root."""
    validate_engine_identity(identity)
    engine_root = Path(engine_root)
    _require_real_dir(engine_root, "engine root")
    target = engine_root / "engine.json"
    try:
        st = os.lstat(target)
    except FileNotFoundError:
        pass
    except OSError as error:
        raise ValueError(f"engine.json: unavailable ({error})") from error
    else:
        if _is_link_or_reparse(st) or not stat.S_ISREG(st.st_mode):
            raise ValueError("engine.json: existing path must be a regular file")
    payload = (json.dumps(identity, indent=2, sort_keys=True) + "\n").encode("utf-8")
    descriptor, temporary_name = tempfile.mkstemp(prefix=".engine-", suffix=".tmp", dir=engine_root)
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
        if os.name == "posix":
            os.chmod(temporary, 0o644)
        os.replace(temporary, target)
    except BaseException:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass
        raise
    return target


def verify_engine_identity(engine_root: Path, identity: dict) -> None:
    """Verify engine.json and its complete inventory under engine_root/crispasr."""
    validate_engine_identity(identity)
    engine_root = Path(engine_root)
    stored = _json_loads_strict(
        _read_bounded(engine_root / "engine.json", "engine.json"),
        "engine.json",
    )
    if stored != identity:
        raise ValueError("engine.json differs from the expected identity")
    files, _directories = _scan_engine_tree(engine_root)
    expected = {entry["path"]: entry for entry in identity["files"]}
    if set(files) != set(expected):
        missing = sorted(set(expected) - set(files))
        extra = sorted(set(files) - set(expected))
        raise ValueError(f"engine inventory differs (missing {missing}, extra {extra})")
    for relative, entry in expected.items():
        st = files[relative]
        if st.st_size != entry["bytes"] or _sha256_file(engine_root / relative) != entry["sha256"]:
            raise ValueError(f"{relative}: engine inventory bytes or SHA-256 differ")


def _read_engine_identity(engine_root: Path) -> tuple[dict, bytes]:
    engine_root = Path(engine_root)
    destination = engine_root / "engine.json"
    data = _read_bounded(destination, "engine.json")
    identity = _json_loads_strict(data, "engine.json")
    validate_engine_identity(identity)
    verify_engine_identity(engine_root, identity)
    return identity, data


def read_engine_identity(engine_root: Path) -> tuple[dict, bytes]:
    """Read and verify engine.json plus the engine tree beneath engine_root."""
    return _read_engine_identity(engine_root)


def engine_archive_name(engine_id_value: str, platform: str) -> str:
    if not isinstance(engine_id_value, str) or not ENGINE_ID_PATTERN.fullmatch(engine_id_value):
        raise ValueError("Invalid engine identity for an engine archive name")
    if platform not in PLATFORMS:
        raise ValueError("Unsupported platform for an engine archive name")
    extension = "zip" if platform == "windows-x64" else "tar.gz"
    return f"Utterlane-CrispASR-{engine_id_value}-{platform}.{extension}"


def engine_archive_root(identity: dict) -> str:
    return f"Utterlane-CrispASR-{identity['engine_id']}-{identity['platform']}"


def _publish_no_overwrite(temporary: Path, final: Path) -> None:
    if final.exists() or final.is_symlink():
        raise ValueError(f"output already exists: {final}")
    try:
        os.link(temporary, final)
    except OSError as error:
        if final.exists() or final.is_symlink():
            raise ValueError(f"output already exists: {final}") from error
        os.replace(temporary, final)
    else:
        temporary.unlink()


def _write_zip_archive(temporary: Path, engine_root: Path, identity: dict) -> None:
    root_name = engine_archive_root(identity)
    with zipfile.ZipFile(temporary, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        archive.write(engine_root / "engine.json", f"{root_name}/engine.json")
        for entry in sorted(identity["files"], key=lambda item: item["path"]):
            archive.write(engine_root / entry["path"], f"{root_name}/{entry['path']}")


def _write_tar_archive(temporary: Path, engine_root: Path, identity: dict) -> None:
    root_name = engine_archive_root(identity)
    with tarfile.open(temporary, "w:gz", compresslevel=3) as archive:
        def add(relative: str, mode: int) -> None:
            source = engine_root / relative
            st = _require_regular_file(source, relative)
            member = tarfile.TarInfo(f"{root_name}/{relative}")
            member.size = st.st_size
            member.mode = mode
            member.mtime = 0
            member.uid = 0
            member.gid = 0
            member.uname = ""
            member.gname = ""
            member.type = tarfile.REGTYPE
            with source.open("rb") as stream:
                archive.addfile(member, stream)

        add("engine.json", 0o644)
        for entry in sorted(identity["files"], key=lambda item: item["path"]):
            add(entry["path"], entry["mode"])


def create_engine_archive(engine_root: Path, output_dir: Path) -> tuple[Path, int, str]:
    """Create and verify one engine-only archive beside the application package."""
    engine_root = Path(engine_root)
    output_dir = Path(output_dir)
    _require_real_dir(engine_root, "engine root")
    if not output_dir.exists():
        output_dir.mkdir(parents=True, exist_ok=True)
    _require_real_dir(output_dir, "engine archive output directory")
    identity, _identity_bytes = _read_engine_identity(engine_root)
    name = engine_archive_name(identity["engine_id"], identity["platform"])
    final = output_dir / name
    if final.exists() or final.is_symlink():
        raise ValueError(f"output already exists: {final}")
    descriptor, temporary_name = tempfile.mkstemp(prefix=f".{name}.", suffix=".tmp", dir=output_dir)
    os.close(descriptor)
    temporary = Path(temporary_name)
    try:
        if identity["platform"] == "windows-x64":
            _write_zip_archive(temporary, engine_root, identity)
        else:
            _write_tar_archive(temporary, engine_root, identity)
        read_identity, read_bytes, read_sha256 = read_engine_archive_identity(temporary)
        if read_identity != identity:
            raise ValueError("engine archive identity differs from the source engine tree")
        _publish_no_overwrite(temporary, final)
        return final, read_bytes, read_sha256
    finally:
        if temporary.exists():
            try:
                temporary.unlink()
            except OSError:
                pass


def _safe_member_name(name: str, label: str) -> list[str]:
    if (
        not isinstance(name, str)
        or not name
        or len(name) > 2048
        or name.startswith("/")
        or "\\" in name
        or ":" in name
        or any(ord(character) < 32 or 127 <= ord(character) <= 159 or character == "\0" for character in name)
    ):
        raise ValueError(f"{label}: unsafe archive member name {name!r}")
    trimmed = name.rstrip("/")
    parts = trimmed.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise ValueError(f"{label}: unsafe archive member name {name!r}")
    if any(_is_model_weight(part) for part in parts):
        raise ValueError(f"{label}: model weights are never packaged")
    return parts


def _read_identity_from_archive_member(
    data: bytes,
    label: str,
    expected_platform: str | None = None,
) -> dict:
    identity = _json_loads_strict(data, f"{label} engine.json")
    validate_engine_identity(identity)
    if expected_platform is not None and identity["platform"] != expected_platform:
        raise ValueError(f"{label}: engine identity platform differs from the archive format")
    return identity


def _verify_archive_file_members(
    identity: dict,
    members: dict[str, tuple[int, str, int | None]],
    label: str,
) -> None:
    expected = {entry["path"]: entry for entry in identity["files"]}
    archived = dict(members)
    archived.pop("engine.json", None)
    if set(archived) != set(expected):
        missing = sorted(set(expected) - set(archived))
        extra = sorted(set(archived) - set(expected))
        raise ValueError(f"{label}: engine archive inventory differs (missing {missing}, extra {extra})")
    for relative, entry in expected.items():
        size, digest, mode = archived[relative]
        if size != entry["bytes"] or digest != entry["sha256"]:
            raise ValueError(f"{label}: {relative} bytes or SHA-256 differ from engine.json")
        if identity["platform"] != "windows-x64" and mode != entry["mode"]:
            raise ValueError(f"{label}: {relative} mode differs from engine.json")


def _read_zip_engine_archive(archive: Path) -> dict:
    label = archive.name
    try:
        with zipfile.ZipFile(archive) as bundle:
            entries = bundle.infolist()
            if not entries or len(entries) > MAX_ENTRIES:
                raise ValueError(f"{label}: invalid engine archive entry count")
            folded_seen: set[str] = set()
            total = 0
            engine_json_info: zipfile.ZipInfo | None = None
            allowed_names: list[tuple[str, list[str], zipfile.ZipInfo]] = []
            for info in entries:
                raw = info.filename
                is_directory = raw.endswith("/")
                parts = _safe_member_name(raw, label)
                normalized = "/".join(parts)
                folded = normalized.casefold()
                if folded in folded_seen:
                    raise ValueError(f"{label}: duplicate or case-colliding archive member {raw!r}")
                folded_seen.add(folded)
                if info.flag_bits & 1:
                    raise ValueError(f"{label}: encrypted archive entries are not allowed")
                unix_mode = info.external_attr >> 16
                mode_type = stat.S_IFMT(unix_mode)
                if mode_type == stat.S_IFLNK:
                    raise ValueError(f"{label}: symbolic links are not allowed in archives")
                if is_directory or info.is_dir():
                    if mode_type not in (0, stat.S_IFDIR):
                        raise ValueError(f"{label}: special archive entries are not allowed")
                    continue
                if mode_type not in (0, stat.S_IFREG):
                    raise ValueError(f"{label}: special archive entries are not allowed")
                if info.file_size <= 0 or info.file_size > MAX_ENTRY_BYTES:
                    raise ValueError(f"{label}: invalid engine archive member size")
                total += info.file_size
                if total > MAX_EXPANDED_BYTES:
                    raise ValueError(f"{label}: engine archive expands beyond the allowed bound")
                allowed_names.append((normalized, parts, info))
                if len(parts) == 2 and parts[1] == "engine.json":
                    if engine_json_info is not None:
                        raise ValueError(f"{label}: multiple engine.json entries")
                    engine_json_info = info

            if engine_json_info is None:
                raise ValueError(f"{label}: missing engine.json")
            parts = _safe_member_name(engine_json_info.filename, label)
            root = parts[0]
            if not re.fullmatch(r"Utterlane-CrispASR-[a-z0-9-]+-(?:windows-x64|linux-x64|macos-arm64|macos-x64)", root):
                raise ValueError(f"{label}: unexpected engine archive root {root!r}")
            with bundle.open(engine_json_info) as stream:
                data = stream.read(MAX_JSON_BYTES + 1)
                if len(data) > MAX_JSON_BYTES:
                    raise ValueError(f"{label}: engine.json is too large")
                engine_json_bytes = data
            identity = _read_identity_from_archive_member(engine_json_bytes, label)
            if identity["platform"] != "windows-x64":
                raise ValueError(f"{label}: ZIP engine archives are only valid for windows-x64")
            if root != engine_archive_root(identity):
                raise ValueError(f"{label}: unexpected engine archive root {root!r}")

            expected_paths = {entry["path"] for entry in identity["files"]}
            members: dict[str, tuple[int, str, int | None]] = {}
            for normalized, parts, info in allowed_names:
                if parts[0] != root:
                    raise ValueError(f"{label}: archive member escapes the single engine root")
                relative = "/".join(parts[1:])
                if relative == "engine.json":
                    members[relative] = (
                        len(engine_json_bytes),
                        hashlib.sha256(engine_json_bytes).hexdigest(),
                        None,
                    )
                    continue
                if relative not in expected_paths:
                    raise ValueError(f"{label}: unexpected engine archive member {normalized!r}")
                digest = hashlib.sha256()
                written = 0
                with bundle.open(info) as stream:
                    while chunk := stream.read(HASH_CHUNK):
                        written += len(chunk)
                        if written > info.file_size or written > MAX_ENTRY_BYTES:
                            raise ValueError(f"{label}: archive member exceeded its declared size")
                        digest.update(chunk)
                if written != info.file_size:
                    raise ValueError(f"{label}: truncated engine archive member")
                members[relative] = (written, digest.hexdigest(), None)
            _verify_archive_file_members(identity, members, label)
            return identity
    except (zipfile.BadZipFile, OSError, EOFError, RuntimeError, NotImplementedError) as error:
        raise ValueError(f"{label}: cannot read ZIP engine archive ({error})") from error


def _read_tar_engine_archive(archive: Path) -> dict:
    label = archive.name
    try:
        with tarfile.open(archive, "r:gz") as bundle:
            try:
                all_members = bundle.getmembers()
            except (tarfile.TarError, OSError, EOFError) as error:
                raise ValueError(f"{label}: cannot read tar.gz engine archive ({error})") from error
            if not all_members or len(all_members) > MAX_ENTRIES:
                raise ValueError(f"{label}: invalid engine archive entry count")
            count = 0
            total = 0
            parsed_members: list[tuple[str, list[str], tarfile.TarInfo]] = []
            engine_json_member: tuple[str, list[str], tarfile.TarInfo] | None = None
            seen_names: set[str] = set()
            for member in all_members:
                count += 1
                parts = _safe_member_name(member.name, label)
                normalized = "/".join(parts)
                folded = normalized.casefold()
                if folded in seen_names:
                    raise ValueError(f"{label}: duplicate or case-colliding archive member {member.name!r}")
                seen_names.add(folded)
                if member.isdir():
                    if member.issym() or member.islnk():
                        raise ValueError(f"{label}: links are not allowed in archives")
                    continue
                if not member.isreg() or member.issym() or member.islnk():
                    raise ValueError(f"{label}: special or link archive entries are not allowed")
                if member.size <= 0 or member.size > MAX_ENTRY_BYTES:
                    raise ValueError(f"{label}: invalid engine archive member size")
                total += member.size
                if total > MAX_EXPANDED_BYTES:
                    raise ValueError(f"{label}: engine archive expands beyond the allowed bound")
                parsed_members.append((normalized, parts, member))
                if len(parts) == 2 and parts[1] == "engine.json":
                    if engine_json_member is not None:
                        raise ValueError(f"{label}: multiple engine.json entries")
                    engine_json_member = (normalized, parts, member)
            if engine_json_member is None:
                raise ValueError(f"{label}: missing engine.json")
            root = engine_json_member[1][0]
            platform = next(
                (name for name in PLATFORMS if root.endswith(f"-{name}")),
                None,
            )
            if platform is None or platform == "windows-x64":
                raise ValueError(f"{label}: unexpected engine archive root {root!r}")
            stream = bundle.extractfile(engine_json_member[2])
            if stream is None:
                raise ValueError(f"{label}: missing engine.json content")
            with stream:
                data = stream.read(MAX_JSON_BYTES + 1)
            if len(data) > MAX_JSON_BYTES:
                raise ValueError(f"{label}: engine.json is too large")
            identity = _read_identity_from_archive_member(data, label, platform)
            if root != engine_archive_root(identity):
                raise ValueError(f"{label}: unexpected engine archive root {root!r}")
            if (engine_json_member[2].mode & 0o7777) != 0o644:
                raise ValueError(f"{label}: engine.json mode must be 0o644")
            expected_paths = {entry["path"] for entry in identity["files"]}
            files: dict[str, tuple[int, str, int | None]] = {
                "engine.json": (len(data), hashlib.sha256(data).hexdigest(), 0o644)
            }
            for normalized, parts, member in parsed_members:
                if parts[0] != root:
                    raise ValueError(f"{label}: archive member escapes the single engine root")
                relative = "/".join(parts[1:])
                if relative == "engine.json":
                    continue
                if relative not in expected_paths:
                    raise ValueError(f"{label}: unexpected engine archive member {member.name!r}")
                stream = bundle.extractfile(member)
                if stream is None:
                    raise ValueError(f"{label}: missing engine archive member content")
                digest = hashlib.sha256()
                written = 0
                with stream:
                    while chunk := stream.read(HASH_CHUNK):
                        written += len(chunk)
                        if written > member.size or written > MAX_ENTRY_BYTES:
                            raise ValueError(f"{label}: archive member exceeded its declared size")
                        digest.update(chunk)
                if written != member.size:
                    raise ValueError(f"{label}: truncated engine archive member")
                files[relative] = (written, digest.hexdigest(), member.mode & 0o7777)
            _verify_archive_file_members(identity, files, label)
            return identity
    except (tarfile.TarError, OSError, EOFError, RuntimeError, NotImplementedError) as error:
        raise ValueError(f"{label}: cannot read tar.gz engine archive ({error})") from error


def read_engine_archive_identity(archive: Path) -> tuple[dict, int, str]:
    """Read and verify an engine archive without extracting it."""
    archive = Path(archive)
    _require_regular_file(archive, f"engine archive {archive.name}")
    is_zip = zipfile.is_zipfile(archive)
    if is_zip:
        identity = _read_zip_engine_archive(archive)
    else:
        identity = _read_tar_engine_archive(archive)
    if identity["platform"] != "windows-x64" and is_zip:
        raise ValueError(f"{archive.name}: Unix engine archives must be tar.gz")
    if identity["platform"] == "windows-x64" and not is_zip:
        raise ValueError(f"{archive.name}: Windows engine archives must be ZIP")
    size = archive.stat().st_size
    digest = _sha256_file(archive)
    return identity, size, digest


def update_manifest_name(version: str) -> str:
    _parse_release_version(version, "release version")
    return f"Utterlane-Desktop-{version}-update.json"


def canonical_release_url(version: str) -> str:
    return f"https://github.com/Utterlane/Utterlane-Desktop/releases/tag/v{version}"


def _app_asset_name(version: str, platform: str) -> str:
    extension = "zip" if platform == "windows-x64" else "tar.gz"
    return f"Utterlane-Desktop-{version}-{platform}.{extension}"


def _archive_format(platform: str) -> str:
    return "zip" if platform == "windows-x64" else "tar.gz"


def _reject_staged_directories_and_weights(staged_dir: Path) -> list[Path]:
    _require_real_dir(staged_dir, "staged directory")
    entries = sorted(staged_dir.iterdir(), key=lambda path: path.name)
    for path in entries:
        st = _lstat(path, f"staged entry {path.name}")
        if _is_link_or_reparse(st):
            raise ValueError(f"{path.name}: links are not allowed in staged release assets")
        if _is_model_weight(path.name):
            raise ValueError(f"{path.name}: model weights are never attached to a release")
        if not stat.S_ISREG(st.st_mode):
            raise ValueError(f"{path.name}: staged release assets must be regular files")
    return entries


def _validate_release_manifest_companion(
    staged_dir: Path,
    version: str,
    source_commit: str,
    platform: str,
    app_name: str,
    app_bytes: int,
    app_sha256: str,
) -> None:
    manifest_path = staged_dir / f"Utterlane-Desktop-{version}-{platform}-release-manifest.json"
    try:
        st = os.lstat(manifest_path)
    except FileNotFoundError:
        return
    except OSError as error:
        raise ValueError(f"{platform}: native release manifest unavailable ({error})") from error
    if _is_link_or_reparse(st) or not stat.S_ISREG(st.st_mode):
        raise ValueError(f"{platform}: native release manifest must be a regular file")
    manifest = _json_loads_strict(
        _read_bounded(manifest_path, f"{platform} release manifest"),
        f"{platform} release manifest",
    )
    if (
        not isinstance(manifest, dict)
        or manifest.get("schema") != 1
        or manifest.get("version") != version
        or manifest.get("platform") != platform
        or manifest.get("source_commit") != source_commit
    ):
        raise ValueError(f"{platform}: native release manifest identity differs from the release")
    files = manifest.get("files")
    if isinstance(files, dict) and app_name in files:
        entry = files[app_name]
        if (
            not isinstance(entry, dict)
            or entry.get("bytes") != app_bytes
            or entry.get("sha256") != app_sha256
        ):
            raise ValueError(f"{platform}: native release manifest application bytes differ")


def build_update_manifest(
    staged_dir: Path,
    version: str,
    tag: str,
    source_commit: str,
    metadata: dict,
) -> dict:
    """Compute the schema-1 update manifest from the exact staged release assets."""
    staged_dir = Path(staged_dir)
    validated = _validate_metadata_dict(metadata)
    _parse_release_version(version, "release version")
    if tag != f"v{version}":
        raise ValueError(f"release tag must be v{version}")
    if not isinstance(source_commit, str) or not COMMIT_PATTERN.fullmatch(source_commit):
        raise ValueError("source commit must be a full 40-character lowercase hash")
    validate_release_compatibility(validated, version)
    entries = _reject_staged_directories_and_weights(staged_dir)
    entry_names = {path.name for path in entries}
    engine_entries: dict[str, dict] = {}
    apps: dict[str, dict] = {}
    engine_assets_seen: set[str] = set()
    for platform in PLATFORMS:
        app_name = _app_asset_name(version, platform)
        app_path = staged_dir / app_name
        if app_name not in entry_names:
            raise ValueError(f"{platform}: missing application archive {app_name}")
        _require_regular_file(app_path, app_name)
        app_bytes = app_path.stat().st_size
        if app_bytes <= 0:
            raise ValueError(f"{platform}: application archive is empty")
        app_sha256 = _sha256_file(app_path)
        _validate_release_manifest_companion(
            staged_dir, version, source_commit, platform, app_name, app_bytes, app_sha256
        )
        apps[platform] = {
            "asset": app_name,
            "bytes": app_bytes,
            "sha256": app_sha256,
            "format": _archive_format(platform),
            "data_migrations": [dict(entry) for entry in validated["platforms"][platform]["app"]],
        }

        pattern = re.compile(
            rf"Utterlane-CrispASR-([a-z0-9-]+)-{re.escape(platform)}\.(zip|tar\.gz)"
        )
        candidates = [
            path for path in entries
            if path.name.startswith("Utterlane-CrispASR-") and pattern.fullmatch(path.name)
        ]
        if len(candidates) != 1:
            raise ValueError(
                f"{platform}: expected exactly one engine archive, found {len(candidates)}"
            )
        engine_path = candidates[0]
        if any(name in engine_assets_seen for name in [engine_path.name]):
            raise ValueError(f"{platform}: duplicate engine archive {engine_path.name}")
        engine_assets_seen.add(engine_path.name)
        identity, archive_bytes, archive_sha256 = read_engine_archive_identity(engine_path)
        if identity["platform"] != platform:
            raise ValueError(f"{platform}: engine archive identity is for another platform")
        if identity["min_app_version"] != validated["engine_min_app_version"]:
            raise ValueError(f"{platform}: engine identity min_app_version differs from metadata")
        expected_name = engine_archive_name(identity["engine_id"], platform)
        if engine_path.name != expected_name:
            raise ValueError(f"{platform}: engine archive name differs from its identity")
        engine_entries[platform] = {
            "engine_id": identity["engine_id"],
            "version": identity["version"],
            "crispasr_revision": identity["crispasr_revision"],
            "ggml_revision": identity["ggml_revision"],
            "asset": engine_path.name,
            "bytes": archive_bytes,
            "sha256": archive_sha256,
            "format": _archive_format(platform),
            "min_app_version": identity["min_app_version"],
            "data_migrations": [dict(entry) for entry in validated["platforms"][platform]["engine"]],
        }
    all_engine_assets = {
        path.name for path in entries if path.name.startswith("Utterlane-CrispASR-")
    }
    if all_engine_assets != engine_assets_seen:
        extra = sorted(all_engine_assets - engine_assets_seen)
        raise ValueError(f"unexpected staged engine archive(s): {extra}")
    return {
        "schema": 1,
        "version": version,
        "tag": tag,
        "release_url": canonical_release_url(version),
        "platforms": apps,
        "engines": engine_entries,
    }


def write_update_manifest(
    staged_dir: Path,
    version: str,
    tag: str,
    source_commit: str,
    metadata_path: Path,
) -> Path:
    """Generate Utterlane-Desktop-<version>-update.json atomically into the staged dir."""
    staged_dir = Path(staged_dir)
    _require_real_dir(staged_dir, "staged directory")
    metadata = load_release_metadata(Path(metadata_path))
    manifest = build_update_manifest(staged_dir, version, tag, source_commit, metadata)
    target = staged_dir / update_manifest_name(version)
    try:
        st = os.lstat(target)
    except FileNotFoundError:
        pass
    except OSError as error:
        raise ValueError(f"update manifest target unavailable ({error})") from error
    else:
        if _is_link_or_reparse(st) or not stat.S_ISREG(st.st_mode):
            raise ValueError("update manifest target must be a regular file")
    payload = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=".update-manifest-", suffix=".tmp", dir=staged_dir
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, target)
    except BaseException:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass
        raise
    return target


def verify_update_manifest(
    staged_dir: Path,
    version: str,
    tag: str,
    source_commit: str,
    metadata: dict,
) -> None:
    """Verify the saved update manifest exactly matches staged assets and metadata."""
    staged_dir = Path(staged_dir)
    expected = build_update_manifest(staged_dir, version, tag, source_commit, metadata)
    path = staged_dir / update_manifest_name(version)
    stored = _json_loads_strict(
        _read_bounded(path, update_manifest_name(version)),
        update_manifest_name(version),
    )
    if stored != expected:
        raise ValueError("update manifest differs from the staged release assets or metadata")


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(description=__doc__)
    commands = result.add_subparsers(dest="command", required=True)
    generate = commands.add_parser("generate", help="generate the update manifest into a staged release directory")
    generate.add_argument("--staged", type=Path, required=True)
    generate.add_argument("--version", required=True)
    generate.add_argument("--tag", required=True)
    generate.add_argument("--source-commit", required=True)
    generate.add_argument("--metadata", type=Path, default=DEFAULT_METADATA)
    parse_version = commands.add_parser(
        "parse-engine-version",
        help="parse raw CrispASR --version stdout into the canonical engine version",
    )
    parse_version.add_argument("--input", type=Path, required=True)
    return result


def main(argv: list[str] | None = None) -> int:
    arguments = parser().parse_args(argv)
    try:
        if arguments.command == "parse-engine-version":
            try:
                raw_bytes = _read_bounded(
                    arguments.input,
                    "engine version output",
                    limit=MAX_ENGINE_VERSION_OUTPUT_CHARS * 4,
                )
            except ValueError as error:
                raise ValueError(f"engine version output unavailable: {error}") from error
            try:
                raw = raw_bytes.decode("utf-8")
            except UnicodeDecodeError as error:
                raise ValueError("engine version output is not valid UTF-8") from error
            print(parse_engine_version_output(raw))
            return 0
        if arguments.command == "generate":
            path = write_update_manifest(
                arguments.staged, arguments.version, arguments.tag,
                arguments.source_commit, arguments.metadata,
            )
            print(path)
            return 0
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"Update metadata refused: {error}", file=sys.stderr)
        return 1
    return 2


if __name__ == "__main__":
    sys.exit(main())
