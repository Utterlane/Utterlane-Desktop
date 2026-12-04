# SPDX-License-Identifier: Apache-2.0
"""Build a relocatable GNOME extension ZIP without installing or enabling it."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import zipfile


ROOT = Path(__file__).resolve().parent
EXTENSION = ROOT / "utterlane-hud@utterlane.github.io"
LICENSE = ROOT.parents[1] / "crates" / "LICENSE-APACHE"
EXTENSION_FILES = (
    "endpoint.js", "extension.js", "hud.js", "metadata.json", "peer.js",
    "protocol.js", "stylesheet.css", "wire.js",
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    profile_choice = parser.add_mutually_exclusive_group()
    profile_choice.add_argument("--fixture", action="store_true", help="use only the synthetic publisher")
    profile_choice.add_argument("--publisher-sha256", help="pin the approved installed Utterlane executable")
    args = parser.parse_args()
    profile = {}
    if args.fixture:
        profile["fixture"] = True
    elif args.publisher_sha256 is not None:
        if not re.fullmatch(r"[a-fA-F0-9]{64}", args.publisher_sha256):
            parser.error("--publisher-sha256 must have 64 hexadecimal digits")
        profile["publisherSha256"] = args.publisher_sha256.lower()

    files = {name: (EXTENSION / name).read_bytes() for name in EXTENSION_FILES}
    files["LICENSE"] = LICENSE.read_bytes()
    files["profile.json"] = (json.dumps(profile, sort_keys=True) + "\n").encode("utf-8")
    try:
        with zipfile.ZipFile(args.output, "x", compression=zipfile.ZIP_DEFLATED) as package:
            for name in sorted(files):
                entry = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
                entry.create_system = 3
                entry.external_attr = 0o100644 << 16
                package.writestr(entry, files[name], compress_type=zipfile.ZIP_DEFLATED)
    except FileExistsError:
        parser.error(f"output already exists: {args.output}")
    print(f"{hashlib.sha256(args.output.read_bytes()).hexdigest()}  {args.output}")


if __name__ == "__main__":
    main()
