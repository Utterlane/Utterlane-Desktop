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

from package_unix import PLATFORMS, PREFIX, check_identity
from package_windows import PackagerError, sha256_file


def verify_asset(path, expected):
    if path.is_symlink() or not path.is_file() or path.stat().st_size != expected["bytes"]:
        raise ValueError(f"{path.name}: missing asset or byte count mismatch")
    if sha256_file(path) != expected["sha256"]:
        raise ValueError(f"{path.name}: SHA-256 mismatch")


def verify_set(args):
    check_identity("linux-x64", args.version, args.source_commit, args.tag)
    # A release never carries model weights, and no workflow step may stage one
    # for attachment. Refuse by name before any asset is hashed or uploaded.
    for staged in args.staged.iterdir():
        if staged.name.lower().endswith(".gguf"):
            raise ValueError(f"{staged.name}: model weights are never attached to a release")
    assets = {
        f"{PREFIX}-{args.version}-windows-x64.zip": {
            "bytes": args.windows_bytes, "sha256": args.windows_sha256,
        },
    }
    for platform in PLATFORMS:
        prefix = f"{PREFIX}-{args.version}-{platform}"
        manifest_path = args.staged / f"{prefix}-release-manifest.json"
        if manifest_path.is_symlink() or not manifest_path.is_file():
            raise ValueError(f"{platform}: missing native release manifest")
        manifest = json.loads(manifest_path.read_bytes())
        if (manifest["schema"], manifest["version"], manifest["source_commit"], manifest["platform"]) != (
            1, args.version, args.source_commit, platform,
        ):
            raise ValueError(f"{platform}: native manifest identity differs from release")
        if not manifest["native_linkage"] or not manifest["witnesses"]:
            raise ValueError(f"{platform}: missing native validation evidence")
        if manifest["files"].keys() != {f"{prefix}.tar.gz", f"{prefix}-sources.tar.gz"}:
            raise ValueError(f"{platform}: expected a runtime archive and a corresponding-source archive")
        assets.update(manifest["files"])
        assets[manifest_path.name] = {"bytes": manifest_path.stat().st_size, "sha256": sha256_file(manifest_path)}
    for name, evidence in assets.items():
        verify_asset(args.staged / name, evidence)
    return assets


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
