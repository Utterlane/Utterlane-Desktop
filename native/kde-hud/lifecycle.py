# SPDX-License-Identifier: Apache-2.0
"""Install and control a user-owned W7 package in one explicitly selected root."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import uuid


COMPONENT = "io.github.lrq3000.Utterlane.KdeHud"
HOST = "utterlane-kde-hud"
FILES = ("manifest.json", HOST, "HudView.qml", "Surface.qml", "view-state.js", "LICENSE-APACHE")
RECEIPT = "installed.json"
ENABLED = "enabled"
HOST_PIN = "trusted-host.sha256"


def present(path):
    return os.path.lexists(path)


def regular(path):
    return path.is_file() and not path.is_symlink()


def write_control_file(path, value, encoding):
    # The publisher rejects writable-by-others admission files, even in a private directory.
    with open(path, "x", encoding=encoding, opener=lambda name, flags: os.open(name, flags, 0o600)) as stream:
        stream.write(value)


def generation(marker):
    if not regular(marker) or marker.stat().st_size != 32:
        raise ValueError("Invalid enable marker")
    value = marker.read_text(encoding="ascii")
    if not re.fullmatch(r"[0-9a-f]{32}", value):
        raise ValueError("Invalid enable marker")
    return value


def read_manifest(path):
    if not regular(path) or path.stat().st_size > 4096:
        raise ValueError("Missing or invalid component manifest")
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if (not isinstance(manifest, dict) or manifest.get("id") != COMPONENT
            or manifest.get("contract") != "1.0" or manifest.get("host") != HOST
            or manifest.get("license") != "Apache-2.0"
            or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", str(manifest.get("version")))):
        raise ValueError("Incompatible component manifest")
    return manifest


def hashes(directory):
    result = {}
    for name in FILES:
        path = directory / name
        if not regular(path):
            raise ValueError(f"Missing regular package file: {name}")
        with path.open("rb") as stream:
            result[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    return result


def status(component):
    if not present(component):
        return {"state": "absent"}
    try:
        if not component.is_dir() or component.is_symlink():
            return {"state": "invalid"}
        receipt = component / RECEIPT
        if not regular(receipt) or receipt.stat().st_size > 4096:
            return {"state": "invalid"}
        manifest = read_manifest(component / "manifest.json")
        if hashes(component) != json.loads(receipt.read_text(encoding="utf-8")):
            return {"state": "invalid"}
        result = {"state": "disabled", "version": manifest["version"], "host": str(component / HOST)}
        marker = component / ENABLED
        if present(marker):
            result.update(state="enabled", generation=generation(marker))
        return result
    except (OSError, ValueError):
        return {"state": "invalid"}


def install(source, component, host_pin):
    if present(component):
        raise ValueError("A component already exists; replacement requires explicit uninstall")
    if source.is_symlink() or not source.is_dir():
        raise ValueError("Select a regular staged component directory")
    read_manifest(source / "manifest.json")
    expected = hashes(source)
    if host_pin is not None and host_pin != expected[HOST]:
        raise ValueError("The host does not match the explicitly trusted SHA-256")
    if os.name == "posix" and not os.access(source / HOST, os.X_OK):
        raise ValueError("The staged host is not executable")
    with tempfile.TemporaryDirectory(prefix=".install-", dir=component.parent) as scratch:
        staged = Path(scratch) / COMPONENT
        staged.mkdir(mode=0o700)
        for name in FILES:
            shutil.copy2(source / name, staged / name, follow_symlinks=False)
        if hashes(staged) != expected:
            raise ValueError("Staged package changed during installation")
        if os.name == "posix":
            # Normalize private copies before publication; an extraction umask must not defeat launcher admission.
            for name in FILES:
                (staged / name).chmod(0o700 if name == HOST else 0o600)
        write_control_file(staged / RECEIPT, json.dumps(expected), "utf-8")
        if host_pin is not None:
            write_control_file(staged / HOST_PIN, host_pin, "ascii")
        staged.rename(component)


def change(root, action, source, host_pin):
    if root.is_symlink():
        raise ValueError("Installation root may not be a symlink")
    component = root / COMPONENT
    if action == "status":
        print(json.dumps(status(component)))
        return
    if action in ("disable", "uninstall") and not present(component):
        return
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = root / f".{COMPONENT}.lock"
    lock.mkdir(mode=0o700)  # Atomic claim among installers; a busy or abandoned claim is never stolen.
    try:
        if action == "install":
            install(source, component, host_pin)
            return
        marker = component / ENABLED
        if action == "disable":
            # Revocation must work even when a payload file fails its receipt check.
            if present(component) and (component.is_symlink() or not component.is_dir()):
                raise ValueError("Invalid component directory")
            marker.unlink(missing_ok=True)  # Remove only the marker entry; never follow a malformed link.
            return
        current = status(component)["state"]
        if current == "absent":
            if action == "uninstall":
                return
            raise ValueError("Install the component first")
        if current == "invalid":
            raise ValueError("Installed contents do not match the receipt")
        if action in ("enable", "reload"):
            if action == "enable" and current == "enabled":
                return
            if action == "reload" and current != "enabled":
                raise ValueError("Enable the component before reloading")
            with tempfile.TemporaryDirectory(prefix=".enable-", dir=root) as scratch:
                staged = Path(scratch) / ENABLED
                write_control_file(staged, uuid.uuid4().hex, "ascii")
                staged.replace(marker)
        elif action == "uninstall":
            known = {*FILES, RECEIPT, ENABLED, HOST_PIN}
            if any(path.name not in known for path in component.iterdir()):
                raise ValueError("Component directory contains files outside the installation receipt")
            with tempfile.TemporaryDirectory(prefix=".uninstall-", dir=root) as scratch:
                retired = Path(scratch) / COMPONENT
                component.rename(retired)  # Make discovery fail before touching installed bytes.
                for path in retired.iterdir():
                    path.unlink()
                retired.rmdir()
    finally:
        lock.rmdir()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True, help="trusted user-private component root")
    commands = parser.add_subparsers(dest="action", required=True)
    installation = commands.add_parser("install")
    installation.add_argument("source", type=Path)
    installation.add_argument("--host-sha256", help="explicitly trusted hash of the reviewed host build")
    for action in ("enable", "disable", "reload", "uninstall", "status"):
        commands.add_parser(action)
    args = parser.parse_args()
    try:
        change(args.root.absolute(), args.action, getattr(args, "source", None),
               getattr(args, "host_sha256", None))
    except (OSError, ValueError) as error:
        print(f"W7 component: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
