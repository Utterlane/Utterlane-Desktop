# SPDX-License-Identifier: Apache-2.0
"""Verify the assembled release set before attaching any asset to a draft."""

import argparse
import json
from pathlib import Path
import subprocess

from package_unix import PLATFORMS, PREFIX, check_identity
from package_windows import PackagerError, sha256_file


def verify_asset(path, expected):
    if path.is_symlink() or not path.is_file() or path.stat().st_size != expected["bytes"]:
        raise ValueError(f"{path.name}: missing asset or byte count mismatch")
    if sha256_file(path) != expected["sha256"]:
        raise ValueError(f"{path.name}: SHA-256 mismatch")


def verify_set(args):
    check_identity("linux-x64", args.version, args.source_commit, args.tag)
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


def draft_assets(tag):
    command = ["gh", "release", "view", tag, "--json", "tagName,isDraft,assets"]
    release = json.loads(subprocess.check_output(command, text=True))
    if release["tagName"] != tag or release["isDraft"] is not True:
        raise ValueError(f"release {tag}: expected an existing draft for this tag")
    return {entry["name"]: entry for entry in release["assets"]}


def check_remote(name, actual, expected):
    if actual["size"] != expected["bytes"] or actual["digest"] != f"sha256:{expected['sha256']}":
        raise ValueError(f"{name}: draft asset size or reported SHA-256 differs; review before replacing it")


def attach(args, assets):
    if args.tag is None:
        raise ValueError("attaching assets requires the exact release tag")
    present = draft_assets(args.tag)
    missing = []
    for name, expected in assets.items():
        if name in present:
            check_remote(name, present[name], expected)
        else:
            missing.append(args.staged / name)
    if missing:
        subprocess.run(["gh", "release", "upload", args.tag, *map(str, missing)], check=True)
    present = draft_assets(args.tag)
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
    except (OSError, KeyError, TypeError, ValueError, PackagerError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Release asset set refused: {error}\n")


if __name__ == "__main__":
    main()
