#!/usr/bin/env python3
"""Create the NoCloud CIDATA seed ISO for the Linux HUD VM.

Usage: python3 make-seed-iso.py STAGING_DIR OUTPUT.iso

STAGING_DIR must contain user-data, meta-data and network-config. The ISO uses
Joliet and Rock Ridge names so Linux and cloud-init read `user-data` and
`meta-data` verbatim. pycdlib is the only Python dependency.
"""
import os
import sys

import pycdlib


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    stage, output = sys.argv[1], sys.argv[2]
    items = [
        ("user-data", "USER_DAT.;1"),
        ("meta-data", "META_DAT.;1"),
        ("network-config", "NETWORK_.;1"),
    ]
    for name, _ in items:
        path = os.path.join(stage, name)
        if not os.path.isfile(path):
            print(f"missing seed file: {path}", file=sys.stderr)
            return 1

    iso = pycdlib.PyCdlib()
    iso.new(interchange_level=3, joliet=3, rock_ridge="1.09", vol_ident="CIDATA")
    for name, iso_name in items:
        iso.add_file(
            os.path.join(stage, name),
            iso_path="/" + iso_name,
            rr_name=name,
            joliet_path="/" + name,
        )
    iso.write(output)
    iso.close()
    print(f"wrote {output} ({os.path.getsize(output)} bytes, volume CIDATA)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
