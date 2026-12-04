# SPDX-License-Identifier: Apache-2.0
"""Stage an explicitly approved local helper for the app's paired-launch path."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import stat


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("workspace_root", type=Path)
    parser.add_argument("--approved-sha256", required=True)
    args = parser.parse_args()
    if os.name != "posix" or not re.fullmatch(r"[a-f0-9]{64}", args.approved_sha256):
        parser.error("Use a Linux guest and the exact approved lowercase binary SHA-256.")
    if not args.workspace_root.is_absolute() or args.workspace_root.is_symlink() or not args.workspace_root.is_dir():
        parser.error("Use the existing absolute workspace root in the isolated guest.")
    here = Path(__file__).resolve().parent
    repo = here.parent.parent
    manifest = (here / "manifest.json").read_bytes()
    package = json.loads(manifest)
    fd = os.open(args.binary, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        mode = os.fstat(source.fileno())
        limit = 128 * 1024 * 1024
        if not stat.S_ISREG(mode.st_mode) or not 0 < mode.st_size <= limit:
            parser.error("The helper must be a regular ELF executable of at most 128 MiB.")
        binary = source.read(limit + 1)
    if not binary.startswith(b"\x7fELF") or len(binary) > limit:
        parser.error("The helper is not a bounded ELF executable.")
    if hashlib.sha256(binary).hexdigest() != args.approved_sha256:
        parser.error("The helper differs from the approved digest.")
    root = args.workspace_root / "wayland-hud"
    root.mkdir(mode=0o700, exist_ok=True)
    mode = root.lstat()
    if not stat.S_ISDIR(mode.st_mode) or mode.st_uid != os.getuid() or mode.st_mode & 0o077:
        parser.error("The helper root must be a private directory owned by this user.")
    target = root / package["id"]
    target.mkdir(mode=0o700)  # Existing or partially staged packages are never overwritten.
    payload = {
        package["host"]: binary,
        "manifest.json": manifest,
        "LICENSE-GPL": (repo / "licenses/GPL-3.0-only.txt").read_bytes(),
        "LICENSE-APACHE": (repo / "crates/LICENSE-APACHE").read_bytes(),
    }

    def write(name, data, mode=0o600):
        spec = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        with os.fdopen(os.open(target / name, spec, mode), "wb") as file:
            file.write(data)
            file.flush()
            os.fsync(file.fileno())

    for name, data in payload.items():
        write(name, data, 0o700 if name == package["host"] else 0o600)
    receipt = {name: hashlib.sha256(data).hexdigest() for name, data in payload.items()}
    write("installed.json", json.dumps(receipt, sort_keys=True).encode())
    write("trusted-host.sha256", args.approved_sha256.encode())
    # This final marker is the explicit enable action. An interrupted install stays disabled.
    write("enabled", secrets.token_hex(16).encode())
    print(target)


if __name__ == "__main__":
    main()
