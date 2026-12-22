# SPDX-License-Identifier: Apache-2.0
"""Verify the assembled release set before attaching any asset to a draft."""

import argparse
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
from urllib.parse import urlencode

if __package__:
    from .package_unix import CRISPASR_REVISION, GGML_REVISION, PLATFORMS, PREFIX, check_identity
    from .package_windows import PackagerError, sha256_file
    from . import release_update_metadata as update_metadata
else:
    from package_unix import CRISPASR_REVISION, GGML_REVISION, PLATFORMS, PREFIX, check_identity
    from package_windows import PackagerError, sha256_file
    import release_update_metadata as update_metadata


def verify_asset(path, expected):
    if path.is_symlink() or not path.is_file() or path.stat().st_size != expected["bytes"]:
        raise ValueError(f"{path.name}: missing asset or byte count mismatch")
    if sha256_file(path) != expected["sha256"]:
        raise ValueError(f"{path.name}: SHA-256 mismatch")


def _staged_entries(staged):
    staged = Path(staged)
    if staged.is_symlink() or not staged.is_dir():
        raise ValueError(f"{staged}: staged release set must be a regular directory")
    entries = []
    for path in sorted(staged.iterdir(), key=lambda item: item.name):
        if path.is_symlink():
            raise ValueError(f"{path.name}: links are not allowed in the staged release set")
        if path.name.lower().endswith(".gguf"):
            raise ValueError(f"{path.name}: model weights are never attached to a release")
        if not path.is_file():
            raise ValueError(f"{path.name}: unexpected staged release entry")
        entries.append(path)
    return entries


def expected_assets(staged, version, source_commit, metadata):
    """Build the exact 15-asset verification map and reject anything else."""
    staged = Path(staged)
    entries = _staged_entries(staged)
    names = {path.name for path in entries}
    metadata = update_metadata._validate_metadata_dict(metadata)
    update_metadata.validate_release_compatibility(metadata, version)
    assets = {}

    windows_name = f"{PREFIX}-{version}-windows-x64.zip"
    if windows_name not in names:
        raise ValueError(f"windows-x64: missing application archive {windows_name}")
    windows_path = staged / windows_name
    assets[windows_name] = {"bytes": windows_path.stat().st_size, "sha256": sha256_file(windows_path)}

    for platform in PLATFORMS:
        if platform == "windows-x64":
            continue
        prefix = f"{PREFIX}-{version}-{platform}"
        manifest_name = f"{prefix}-release-manifest.json"
        manifest_path = staged / manifest_name
        if manifest_name not in names:
            raise ValueError(f"{platform}: missing native release manifest {manifest_name}")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if (manifest.get("schema"), manifest.get("version"), manifest.get("source_commit"), manifest.get("platform")) != (
            1, version, source_commit, platform,
        ):
            raise ValueError(f"{platform}: native manifest identity differs from release")
        if not manifest.get("native_linkage") or not manifest.get("witnesses"):
            raise ValueError(f"{platform}: missing native validation evidence")
        expected_files = {f"{prefix}.tar.gz", f"{prefix}-sources.tar.gz"}
        files = manifest.get("files")
        if not isinstance(files, dict) or set(files) != expected_files:
            raise ValueError(f"{platform}: expected a runtime archive and a corresponding-source archive")
        for name, evidence in files.items():
            if (
                not isinstance(evidence, dict)
                or not isinstance(evidence.get("bytes"), int)
                or evidence["bytes"] <= 0
                or not isinstance(evidence.get("sha256"), str)
                or not re.fullmatch(r"[0-9a-f]{64}", evidence["sha256"])
            ):
                raise ValueError(f"{platform}: invalid native release manifest entry {name}")
        assets.update(files)
        assets[manifest_name] = {"bytes": manifest_path.stat().st_size, "sha256": sha256_file(manifest_path)}

    pinned_engine_id = update_metadata.engine_id(CRISPASR_REVISION, GGML_REVISION)
    expected_engine_names = set()
    for platform in ("windows-x64", *PLATFORMS):
        expected_name = update_metadata.engine_archive_name(pinned_engine_id, platform)
        expected_engine_names.add(expected_name)
        if expected_name not in names:
            raise ValueError(f"{platform}: missing engine archive {expected_name}")
        engine_path = staged / expected_name
        identity, archive_bytes, archive_sha256 = update_metadata.read_engine_archive_identity(engine_path)
        if identity["platform"] != platform:
            raise ValueError(f"{platform}: engine archive identity is for another platform")
        if identity["engine_id"] != pinned_engine_id:
            raise ValueError(f"{platform}: engine archive identity differs from the pinned engine id")
        if (identity["crispasr_revision"], identity["ggml_revision"]) != (CRISPASR_REVISION, GGML_REVISION):
            raise ValueError(f"{platform}: engine archive revisions differ from the pinned release revisions")
        if identity["min_app_version"] != metadata["engine_min_app_version"]:
            raise ValueError(f"{platform}: engine archive min_app_version differs from release metadata")
        if archive_bytes <= 0 or update_metadata._sha256_file(engine_path) != archive_sha256:
            raise ValueError(f"{platform}: engine archive changed while verifying")
        assets[expected_name] = {"bytes": archive_bytes, "sha256": archive_sha256}
    extra_engine = sorted(
        name for name in names
        if name.startswith("Utterlane-CrispASR-") and name not in expected_engine_names
    )
    if extra_engine:
        raise ValueError(f"unexpected engine archive(s): {', '.join(extra_engine)}")

    update_name = update_metadata.update_manifest_name(version)
    if update_name not in names:
        raise ValueError(f"missing update manifest {update_name}")
    expected_manifest = update_metadata.build_update_manifest(
        staged, version, f"v{version}", source_commit, metadata
    )
    update_path = staged / update_name
    try:
        stored_manifest = json.loads(update_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"update manifest cannot be read: {error}") from error
    if stored_manifest != expected_manifest:
        raise ValueError("update manifest differs from the staged release assets or metadata")
    assets[update_name] = {"bytes": update_path.stat().st_size, "sha256": sha256_file(update_path)}

    unknown = sorted(names - set(assets))
    if unknown:
        raise ValueError(f"unexpected staged release asset(s): {', '.join(unknown)}")
    if len(assets) != 15:
        raise ValueError(f"release set must contain exactly 15 assets, found {len(assets)}")
    for name, evidence in assets.items():
        verify_asset(staged / name, evidence)
    return assets


def verify_set(args):
    check_identity("linux-x64", args.version, args.source_commit, args.tag)
    metadata_path = getattr(args, "update_metadata", None) or update_metadata.DEFAULT_METADATA
    metadata = update_metadata.load_release_metadata(Path(metadata_path))
    assets = expected_assets(args.staged, args.version, args.source_commit, metadata)
    windows_name = f"{PREFIX}-{args.version}-windows-x64.zip"
    staged_windows = assets[windows_name]
    if (args.windows_bytes, args.windows_sha256) != (staged_windows["bytes"], staged_windows["sha256"]):
        raise ValueError(
            f"{windows_name}: staged bytes differ from the Windows release job outputs"
        )
    return assets


def generate_manifest(args):
    """Generate the verified update manifest into the staged release directory."""
    if args.tag is None:
        raise ValueError("generating the update manifest requires the exact release tag")
    return update_metadata.write_update_manifest(
        Path(args.staged), args.version, args.tag, args.source_commit, Path(args.update_metadata)
    )


def draft_id(repository, upload_url):
    match = re.fullmatch(
        rf"https://uploads\.github\.com/repos/{re.escape(repository)}/releases/([0-9]+)/assets"
        r"\{\?name,label\}",
        upload_url,
    )
    if not match:
        raise ValueError("unexpected draft asset upload URL")
    return match[1]


def resolve_draft(repository, tag):
    command = ["gh", "release", "view", tag, "--json", "tagName,isDraft,uploadUrl"]
    release = json.loads(subprocess.check_output(command, text=True))
    if release["tagName"] != tag or release["isDraft"] is not True:
        raise ValueError(f"release {tag}: expected an existing draft for this tag")
    return draft_id(repository, release["uploadUrl"])


def draft_assets(repository, release_id, tag):
    command = ["gh", "api", f"repos/{repository}/releases/{release_id}"]
    release = json.loads(subprocess.check_output(command, text=True))
    if (str(release["id"]) != release_id or release["tag_name"] != tag or release["draft"] is not True):
        raise ValueError(f"release {tag}: the verified draft changed")
    return {entry["name"]: entry for entry in release["assets"]}


def check_remote(name, actual, expected):
    if actual["size"] != expected["bytes"] or actual["digest"] != f"sha256:{expected['sha256']}":
        raise ValueError(f"{name}: draft asset size or reported SHA-256 differs; review before replacing it")


def upload_asset(repository, release_id, path):
    # Use the verified numeric release ID throughout. The upload host is
    # constant and this client does not follow redirects or replay writes.
    host = http.client.HTTPSConnection("uploads.github.com", timeout=180)
    endpoint = f"/repos/{repository}/releases/{release_id}/assets?{urlencode({'name': path.name})}"
    try:
        with path.open("rb") as stream:
            host.request("POST", endpoint, body=stream, headers={
                "Authorization": f"Bearer {os.environ['GH_TOKEN']}",
                "Accept": "application/vnd.github+json",
                "Content-Type": "application/octet-stream",
                "Content-Length": str(path.stat().st_size),
                "User-Agent": "Utterlane Desktop release workflow",
            })
            response = host.getresponse()
            if response.status != 201:
                raise ValueError(f"{path.name}: GitHub returned HTTP {response.status} for draft attachment")
    finally:
        host.close()


def attach(args, assets):
    if args.tag is None:
        raise ValueError("attaching assets requires the exact release tag")
    repository = os.environ["GH_REPO"]
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("invalid GitHub repository")
    release_id = resolve_draft(repository, args.tag)
    present = draft_assets(repository, release_id, args.tag)
    missing = []
    for name, expected in assets.items():
        if name in present:
            check_remote(name, present[name], expected)
        else:
            missing.append(name)
    for name in missing:
        present = draft_assets(repository, release_id, args.tag)
        if name in present:
            check_remote(name, present[name], assets[name])
        else:
            upload_asset(repository, release_id, args.staged / name)
    present = draft_assets(repository, release_id, args.tag)
    for name, expected in assets.items():
        if name not in present:
            raise ValueError(f"{name}: asset missing after draft attachment")
        check_remote(name, present[name], expected)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("verify", "attach"))
    parser.add_argument("--staged", type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--windows-bytes", type=int, required=True)
    parser.add_argument("--windows-sha256", required=True)
    parser.add_argument("--tag")
    parser.add_argument("--update-metadata", type=Path, default=update_metadata.DEFAULT_METADATA)
    args = parser.parse_args()
    try:
        assets = verify_set(args)
        if args.command == "attach":
            attach(args, assets)
        print(json.dumps(assets, indent=2, sort_keys=True))
    except (OSError, KeyError, TypeError, ValueError, PackagerError,
            http.client.HTTPException, subprocess.SubprocessError) as error:
        parser.exit(1, f"Release asset set refused: {error}\n")


if __name__ == "__main__":
    main()
